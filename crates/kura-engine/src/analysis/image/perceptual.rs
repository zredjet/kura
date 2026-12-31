//! 知覚ハッシュ（dHash / pHash / alpha_hash64 / luma_var）。M30（ADR-285）。
//!
//! 完全に OS 非依存かつ決定的な計算で、ARM64 macOS と x86_64 Linux でビット一致する結果を返す：
//! - 輝度（Rec.709 整数式）：`Y = (2126 * R + 7152 * G + 722 * B) / 10000`（`0..=255` の整数）。
//! - エリア（ボックス）縮小：厳密な `u128` 整数重み付きの分離可能 2 段ボックス平均（横 → 縦）。
//!   `mul_add` や OS libm に依存しないため、プラットフォーム間で丸め差が起きない。
//! - `dhash64`：`9×8` に縮小した輝度の横勾配（`luma[y*9 + x] > luma[y*9 + x + 1]` をビット `y*8 + x`）。
//!   ただし `FLAG_LOW_VAR`（輝度・アルファとも低分散）のときは、平均 RGB `(r, g, b)` をハミング距離保存の
//!   温度計符号（各チャンネル 21 ビット＝計 63 ビット）として格納し、単色赤と単色青等の誤統合を防ぐ。
//! - `phash64`：`32×32` に縮小した輝度に決定的な 2D DCT-II（`crate::math::cos` で固定生成した係数表）を
//!   適用し、左上 `8×8` のうち DC `(0, 0)` を除く 63 個の AC 係数について、昇順中央値（添字 31）より
//!   厳密に大きい（`>`）係数をビット `0..63` に立てる（ビット 63 は常に 0。単色画像は `0u64`）。
//! - `alpha_hash64`：`8×8` にボックス縮小したアルファ格子の 2D 占有ビットマップ（`alpha_var >= LOW_VAR_THRESHOLD` 時は
//!   除算・丸めゼロの厳密整数比較 `acc > sum_a` で半透明・細線アイコンも分離、一様時は `acc >= 128 * w * h` で全透明/全不透明を区別）。
//!   上下・左右半白や全面透過／不透明、RGB が単色 `#FFFFFF` の透過 UI アイコンでもシルエットを確実に区別する。
//! - `luma_var`：`32×32` に縮小した `[0.0, 1.0]` 正規化輝度の分散（`f32`、単色は `0.0`）。
//! - `flags`：`FLAG_LOW_VAR`（`luma_var < LOW_VAR_THRESHOLD && alpha_var < LOW_VAR_THRESHOLD`）・
//!   `FLAG_HAS_ALPHA`（いずれかの画素で `alpha < 255`）・
//!   `FLAG_TINY`（`source_w <= 16 || source_h <= 16`）・`FLAG_ANIMATED`（呼び出し元指定のマルチフレームフラグ）。

use std::sync::OnceLock;

use crate::error::EngineError;
use crate::imaging::pixels::read_rgba;
use crate::math::cos;
use crate::value::{PixelFormat, Raster};

/// 知覚ハッシュ計算アルゴリズムのバージョン。出力仕様を変えたら上げる。
pub const PERCEPTUAL_HASH_ALGO_VER: u32 = 1;

/// 低分散（単色・ほぼ単色）画像フラグ。
pub const FLAG_LOW_VAR: u32 = 1 << 0;
/// 透過画素（`alpha < 255`）を 1 つ以上含むフラグ。
pub const FLAG_HAS_ALPHA: u32 = 1 << 1;
/// 元画像が極小（幅または高さが 16 px 以下）フラグ。
pub const FLAG_TINY: u32 = 1 << 2;
/// アニメーション／マルチフレーム画像フラグ（呼び出し元が付与）。
pub const FLAG_ANIMATED: u32 = 1 << 3;

/// `luma_var` の低分散判定しきい値（標準偏差 ≈ `3.1 / 255` 以下）。
pub const LOW_VAR_THRESHOLD: f32 = 0.00015;

const DHASH_W: usize = 9;
const DHASH_H: usize = 8;
const ALPHA_OCC_SIZE: usize = 8;
const PHASH_SIZE: usize = 32;
const DCT_LOW: usize = 8;
const BAND_ROWS: usize = 64;

/// 0..=255 の平均チャンネル値を 21 ビット温度計符号（ハミング距離が色差に比例）へ変換する。
#[inline]
fn thermometer21(value: u128) -> u64 {
    let level = ((value.min(255) * 21) + 127) / 255;
    if level == 0 {
        0
    } else {
        (1u64 << (level as u32)) - 1
    }
}

/// 平均 RGB を 63 ビットの温度計符号（R:0..21, G:21..42, B:42..63）へパックする。
#[inline]
fn solid_rgb_dhash(mean_r: u128, mean_g: u128, mean_b: u128) -> u64 {
    thermometer21(mean_r) | (thermometer21(mean_g) << 21) | (thermometer21(mean_b) << 42)
}

/// 計算済みの知覚ハッシュ一式。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerceptualHash {
    pub dhash64: u64,
    pub phash64: u64,
    pub alpha_hash64: u64,
    pub luma_var: f32,
    pub flags: u32,
}

/// 64 ビットハッシュ間のハミング距離。
#[inline]
pub fn hamming(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// `32×32` DCT-II の上位 `8` 周波数分の固定余弦表（`crate::math::cos` ＝ 固定版 `libm`）。
fn dct_cos_table() -> &'static [[f64; PHASH_SIZE]; DCT_LOW] {
    static TABLE: OnceLock<[[f64; PHASH_SIZE]; DCT_LOW]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [[0.0f64; PHASH_SIZE]; DCT_LOW];
        let denom = (2 * PHASH_SIZE) as f64;
        for (k, row) in table.iter_mut().enumerate() {
            for (n, cell) in row.iter_mut().enumerate() {
                let angle = std::f64::consts::PI * ((2 * n + 1) * k) as f64 / denom;
                *cell = cos(angle);
            }
        }
        table
    })
}

/// 厳密整数重み付きの横方向ボックス縮小累積器（長さ `sw → tw`）。
fn add_horizontal_weighted(src: &[u64], sw: usize, tw: usize, dst: &mut [u128], row_weight: u128) {
    debug_assert_eq!(src.len(), sw);
    debug_assert_eq!(dst.len(), tw);
    let sw128 = sw as u128;
    let tw128 = tw as u128;
    let mut sx = 0usize;
    let mut s_end = tw128;
    let mut tx = 0usize;
    let mut t_end = sw128;
    let mut pos = 0u128;

    while sx < sw && tx < tw {
        let next = if s_end < t_end { s_end } else { t_end };
        let overlap = next - pos;
        dst[tx] += (src[sx] as u128) * overlap * row_weight;
        pos = next;
        if s_end == pos {
            sx += 1;
            s_end += tw128;
        }
        if t_end == pos {
            tx += 1;
            t_end += sw128;
        }
    }
}

/// 1 画素の `[r, g, b, a]`（`0..=255`）を読み取る（16 ビット形式も上位 8 ビットへ丸めず均等縮小）。
#[inline]
fn pixel_rgba8(
    fmt: PixelFormat,
    palette: Option<&[[u8; 4]]>,
    raw: &[u8],
) -> Result<[u8; 4], EngineError> {
    let [r, g, b, a] = read_rgba(fmt, palette, raw)?;
    if matches!(
        fmt,
        PixelFormat::Gray16 | PixelFormat::GrayA16 | PixelFormat::Rgb16 | PixelFormat::Rgba16
    ) {
        // 65535 -> 255 の決定的な丸め（(v + 128) / 257）
        Ok([
            ((r + 128) / 257) as u8,
            ((g + 128) / 257) as u8,
            ((b + 128) / 257) as u8,
            ((a + 128) / 257) as u8,
        ])
    } else {
        Ok([r as u8, g as u8, b as u8, a as u8])
    }
}

/// `Raster` から決定的な知覚ハッシュ一式を計算する。
///
/// `source_w`・`source_h` はサムネイル縮小前の元画像サイズ（`FLAG_TINY` 判定用）。
pub fn compute_perceptual_hash(
    raster: &Raster,
    source_w: u32,
    source_h: u32,
    animated: bool,
) -> Result<PerceptualHash, EngineError> {
    let w = raster.width() as usize;
    let h = raster.height() as usize;
    if w == 0 || h == 0 {
        return Err(EngineError::Internal("画像の大きさが 0 です".into()));
    }
    let fmt = raster.format();
    let bpp = fmt.bytes_per_pixel();
    let palette = raster.palette().map(|p| p.colors.as_slice());

    let mut d_luma_acc = [0u128; DHASH_W * DHASH_H];
    let mut a_occ_acc = [0u128; ALPHA_OCC_SIZE * ALPHA_OCC_SIZE];
    let mut p_luma_acc = [0u128; PHASH_SIZE * PHASH_SIZE];
    let mut p_alpha_acc = [0u128; PHASH_SIZE * PHASH_SIZE];
    let mut sum_r = 0u128;
    let mut sum_g = 0u128;
    let mut sum_b = 0u128;
    let mut has_alpha = false;
    let mut sum_a = 0u128;

    let mut band_buf = vec![
        0u8;
        w.checked_mul(BAND_ROWS.min(h))
            .and_then(|n| n.checked_mul(bpp))
            .ok_or_else(|| {
                EngineError::Limit("知覚ハッシュの作業領域が大きすぎます".into())
            })?
    ];
    let mut row_luma = vec![0u64; w];
    let mut row_alpha = vec![0u64; w];

    let sh_d = h as u128;
    let th_d = DHASH_H as u128;
    let th_a = ALPHA_OCC_SIZE as u128;
    let sh_p = h as u128;
    let th_p = PHASH_SIZE as u128;

    let mut y0 = 0usize;
    while y0 < h {
        let rows = BAND_ROWS.min(h - y0);
        let byte_len = w * rows * bpp;
        let band = &mut band_buf[..byte_len];
        raster.read_rect(
            crate::geom::IRect {
                x: 0,
                y: y0 as i64,
                w: w as u32,
                h: rows as u32,
            },
            band,
        )?;
        let row_bytes = w * bpp;
        for dy in 0..rows {
            let y = y0 + dy;
            let row = &band[dy * row_bytes..(dy + 1) * row_bytes];
            for (x, px) in row.chunks_exact(bpp).enumerate() {
                let [r, g, b, a] = pixel_rgba8(fmt, palette, px)?;
                if a < 255 {
                    has_alpha = true;
                }
                sum_r += u128::from(r);
                sum_g += u128::from(g);
                sum_b += u128::from(b);
                sum_a += u128::from(a);
                // Rec.709 整数輝度（0..=2550000 のまま保ち、除算は最後に 1 回だけ行って精度を保つ）
                let y_scaled =
                    2126u64 * u64::from(r) + 7152u64 * u64::from(g) + 722u64 * u64::from(b);
                row_luma[x] = y_scaled;
                row_alpha[x] = u64::from(a);
            }

            // 縦方向のボックス重みを各行に対して厳密に割り振る（輝度 9×8）
            let mut pos = (y as u128) * th_d;
            let row_end = ((y + 1) as u128) * th_d;
            let mut ty = (pos / sh_d) as usize;
            while pos < row_end && ty < DHASH_H {
                let t_end = ((ty + 1) as u128) * sh_d;
                let next = if row_end < t_end { row_end } else { t_end };
                let ry = next - pos;
                let base = ty * DHASH_W;
                add_horizontal_weighted(
                    &row_luma,
                    w,
                    DHASH_W,
                    &mut d_luma_acc[base..base + DHASH_W],
                    ry,
                );
                pos = next;
                if pos == t_end {
                    ty += 1;
                }
            }

            // 縦方向のボックス重み（アルファ 2D 占有 8×8）
            let mut pos_a = (y as u128) * th_a;
            let row_end_a = ((y + 1) as u128) * th_a;
            let mut ty_a = (pos_a / sh_d) as usize;
            while pos_a < row_end_a && ty_a < ALPHA_OCC_SIZE {
                let t_end = ((ty_a + 1) as u128) * sh_d;
                let next = if row_end_a < t_end { row_end_a } else { t_end };
                let ry = next - pos_a;
                let base = ty_a * ALPHA_OCC_SIZE;
                add_horizontal_weighted(
                    &row_alpha,
                    w,
                    ALPHA_OCC_SIZE,
                    &mut a_occ_acc[base..base + ALPHA_OCC_SIZE],
                    ry,
                );
                pos_a = next;
                if pos_a == t_end {
                    ty_a += 1;
                }
            }

            // 縦方向のボックス重み（32×32：輝度 DCT ＆ アルファ分散）
            let mut pos_p = (y as u128) * th_p;
            let row_end_p = ((y + 1) as u128) * th_p;
            let mut ty_p = (pos_p / sh_p) as usize;
            while pos_p < row_end_p && ty_p < PHASH_SIZE {
                let t_end = ((ty_p + 1) as u128) * sh_p;
                let next = if row_end_p < t_end { row_end_p } else { t_end };
                let ry = next - pos_p;
                let base = ty_p * PHASH_SIZE;
                add_horizontal_weighted(
                    &row_luma,
                    w,
                    PHASH_SIZE,
                    &mut p_luma_acc[base..base + PHASH_SIZE],
                    ry,
                );
                add_horizontal_weighted(
                    &row_alpha,
                    w,
                    PHASH_SIZE,
                    &mut p_alpha_acc[base..base + PHASH_SIZE],
                    ry,
                );
                pos_p = next;
                if pos_p == t_end {
                    ty_p += 1;
                }
            }
        }
        y0 += rows;
    }

    // 9×8 輝度 dHash（整数比較のみ）
    let mut dhash64 = 0u64;
    for y in 0..DHASH_H {
        let base = y * DHASH_W;
        for x in 0..8 {
            let bit = (y * 8 + x) as u32;
            if d_luma_acc[base + x] > d_luma_acc[base + x + 1] {
                dhash64 |= 1u64 << bit;
            }
        }
    }

    // 32×32 の輝度・アルファを [0.0, 1.0] の f64 へ正規化（1 回の除算）
    let area_p = (w as u128) * (h as u128);
    let denom_p = (area_p * 2_550_000u128) as f64;
    let denom_a = (area_p * 255u128) as f64;
    let mut grid = [0.0f64; PHASH_SIZE * PHASH_SIZE];
    let mut alpha_grid = [0.0f64; PHASH_SIZE * PHASH_SIZE];
    let mut sum = 0.0f64;
    let mut alpha_sum = 0.0f64;
    for (i, (&la, &aa)) in p_luma_acc.iter().zip(p_alpha_acc.iter()).enumerate() {
        let lv = (la as f64) / denom_p;
        grid[i] = lv;
        sum += lv;
        let av = (aa as f64) / denom_a;
        alpha_grid[i] = av;
        alpha_sum += av;
    }
    let all_flat = p_luma_acc.iter().all(|&v| v == p_luma_acc[0]);
    let mean = sum / ((PHASH_SIZE * PHASH_SIZE) as f64);
    let luma_var = if all_flat {
        0.0f32
    } else {
        let mut var_sum = 0.0f64;
        for &v in &grid {
            let d = v - mean;
            var_sum += d * d;
        }
        (var_sum / ((PHASH_SIZE * PHASH_SIZE) as f64)) as f32
    };
    let all_alpha_flat = p_alpha_acc.iter().all(|&v| v == p_alpha_acc[0]);
    let alpha_mean = alpha_sum / ((PHASH_SIZE * PHASH_SIZE) as f64);
    let alpha_var = if all_alpha_flat {
        0.0f32
    } else {
        let mut var_sum = 0.0f64;
        for &v in &alpha_grid {
            let d = v - alpha_mean;
            var_sum += d * d;
        }
        (var_sum / ((PHASH_SIZE * PHASH_SIZE) as f64)) as f32
    };

    // 8×8 アルファ 2D 占有ビットマップ（各セル重み総和は厳密に w * h）。
    // 分散がある透過図形は厳密整数比較 `acc > sum_a`（セル平均 > 画像平均、除算・丸めゼロ）で
    // 半透明（alpha < 128）や細線（2px）アイコンも分離し、一様なアルファは `acc >= 128 * w * h` で
    // 全透明（0）と全不透明（u64::MAX）を区別する。
    let mut alpha_hash64 = 0u64;
    if alpha_var >= LOW_VAR_THRESHOLD {
        for (bit, &acc) in a_occ_acc.iter().enumerate() {
            if acc > sum_a {
                alpha_hash64 |= 1u64 << (bit as u32);
            }
        }
    } else {
        let alpha_occ_threshold = 128u128 * area_p;
        for (bit, &acc) in a_occ_acc.iter().enumerate() {
            if acc >= alpha_occ_threshold {
                alpha_hash64 |= 1u64 << (bit as u32);
            }
        }
    }

    // 直流成分（mean）を先に引くことで桁落ち誤差を抑える。
    // 整数累積値で全セル一致する場合は厳密に 0.0 とし、単色画像で常に phash64 == 0 を保証する。
    if all_flat {
        grid.fill(0.0);
    } else {
        for v in &mut grid {
            *v -= mean;
        }
    }

    // 分離可能 2D DCT-II（32×32 → 左上 8×8）。DC (0,0) を除く 63 個の AC 係数。
    let table = dct_cos_table();
    let mut row_dct = [0.0f64; PHASH_SIZE * DCT_LOW];
    for y in 0..PHASH_SIZE {
        let src_row = &grid[y * PHASH_SIZE..(y + 1) * PHASH_SIZE];
        let dst_row = &mut row_dct[y * DCT_LOW..(y + 1) * DCT_LOW];
        for u in 0..DCT_LOW {
            let cos_u = &table[u];
            let mut acc = 0.0f64;
            for x in 0..PHASH_SIZE {
                acc += src_row[x] * cos_u[x];
            }
            dst_row[u] = acc;
        }
    }

    let mut ac = [0.0f64; DCT_LOW * DCT_LOW - 1];
    let mut idx = 0usize;
    for (v, cos_v) in table.iter().enumerate() {
        for u in 0..DCT_LOW {
            if u == 0 && v == 0 {
                continue;
            }
            let mut acc = 0.0f64;
            for y in 0..PHASH_SIZE {
                acc += row_dct[y * DCT_LOW + u] * cos_v[y];
            }
            ac[idx] = acc;
            idx += 1;
        }
    }

    // 63 個（奇数）の厳密な中央値：添字 31。total_cmp で NaN/±0 の順序も決定的。
    let mut sorted = ac;
    sorted.sort_by(f64::total_cmp);
    let median = sorted[ac.len() / 2];

    let mut phash64 = 0u64;
    for (bit, &coeff) in ac.iter().enumerate() {
        if coeff > median {
            phash64 |= 1u64 << (bit as u32);
        }
    }

    let mut flags = 0u32;
    let low_var = luma_var < LOW_VAR_THRESHOLD && alpha_var < LOW_VAR_THRESHOLD;
    if low_var {
        flags |= FLAG_LOW_VAR;
        // 輝度・アルファとも一様な単色画像は平均 RGB の 63 ビット温度計符号を dhash64 に入れて色差を保存する
        let mean_r = (sum_r + area_p / 2) / area_p;
        let mean_g = (sum_g + area_p / 2) / area_p;
        let mean_b = (sum_b + area_p / 2) / area_p;
        dhash64 = solid_rgb_dhash(mean_r, mean_g, mean_b);
    }
    if has_alpha {
        flags |= FLAG_HAS_ALPHA;
    }
    if source_w <= 16 || source_h <= 16 {
        flags |= FLAG_TINY;
    }
    if animated {
        flags |= FLAG_ANIMATED;
    }

    Ok(PerceptualHash {
        dhash64,
        phash64,
        alpha_hash64,
        luma_var,
        flags,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imaging::resample::{Filter, resize_smooth};
    use crate::monitor::NoMonitor;
    use crate::value::Raster;

    fn make_rgba8(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Raster {
        let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) as usize) * 4;
                buf[idx..idx + 4].copy_from_slice(&f(x, y));
            }
        }
        Raster::from_rows(w, h, PixelFormat::Rgba8, None, &buf).unwrap()
    }

    fn pattern_a(x: u32, y: u32, w: u32, h: u32) -> [u8; 4] {
        let fx = x as f64 / w as f64;
        let fy = y as f64 / h as f64;
        let dx = fx - 0.3;
        let dy = fy - 0.4;
        let r = if dx * dx + dy * dy < 0.08 {
            240
        } else {
            (fx * 180.0) as u8
        };
        let g = if fy > 0.65 { 210 } else { (fy * 120.0) as u8 };
        let b = (255.0 * (1.0 - fx * 0.7)) as u8;
        [r, g, b, 255]
    }

    fn pattern_b(x: u32, y: u32, w: u32, h: u32) -> [u8; 4] {
        let fx = x as f64 / w as f64;
        let fy = y as f64 / h as f64;
        let stripe = if ((fx * 6.0) as u32 + (fy * 6.0) as u32).is_multiple_of(2) {
            235
        } else {
            20
        };
        let g = if fx > 0.5 { 255 - stripe } else { stripe };
        [stripe, g, (fy * 255.0) as u8, 255]
    }

    #[test]
    fn identical_and_resized_images_have_small_distance() {
        let big = make_rgba8(128, 96, |x, y| pattern_a(x, y, 128, 96));
        let h1 = compute_perceptual_hash(&big, 128, 96, false).unwrap();
        let h2 = compute_perceptual_hash(&big, 128, 96, false).unwrap();
        assert_eq!(h1, h2, "同一入力はビット完全一致");
        assert_eq!(
            h1.flags & (FLAG_LOW_VAR | FLAG_HAS_ALPHA | FLAG_TINY | FLAG_ANIMATED),
            0
        );

        let small = resize_smooth(&big, 64, 48, Filter::Bilinear, &NoMonitor).unwrap();
        let h_small = compute_perceptual_hash(&small, 128, 96, false).unwrap();
        assert!(
            hamming(h1.phash64, h_small.phash64) <= 4,
            "縮小後の pHash 距離が大きすぎる: {}",
            hamming(h1.phash64, h_small.phash64)
        );
        assert!(
            hamming(h1.dhash64, h_small.dhash64) <= 4,
            "縮小後の dHash 距離が大きすぎる: {}",
            hamming(h1.dhash64, h_small.dhash64)
        );
    }

    #[test]
    fn slight_reencode_noise_stays_close_while_distinct_images_diverge() {
        let a = make_rgba8(128, 128, |x, y| pattern_a(x, y, 128, 128));
        let a_noisy = make_rgba8(128, 128, |x, y| {
            let [r, g, b, al] = pattern_a(x, y, 128, 128);
            let delta = ((x.wrapping_mul(17).wrapping_add(y.wrapping_mul(31))) % 9) as i32 - 4;
            let clamp = |v: u8| (i32::from(v) + delta).clamp(0, 255) as u8;
            [clamp(r), clamp(g), clamp(b), al]
        });
        let b = make_rgba8(128, 128, |x, y| pattern_b(x, y, 128, 128));

        let ha = compute_perceptual_hash(&a, 128, 128, false).unwrap();
        let hn = compute_perceptual_hash(&a_noisy, 128, 128, false).unwrap();
        let hb = compute_perceptual_hash(&b, 128, 128, false).unwrap();

        assert!(hamming(ha.phash64, hn.phash64) <= 2);
        assert!(hamming(ha.dhash64, hn.dhash64) <= 2);
        assert!(
            hamming(ha.phash64, hb.phash64) >= 16,
            "別画像の pHash 距離が近すぎる: {}",
            hamming(ha.phash64, hb.phash64)
        );
        assert!(
            hamming(ha.dhash64, hb.dhash64) >= 16,
            "別画像の dHash 距離が近すぎる: {}",
            hamming(ha.dhash64, hb.dhash64)
        );
    }

    #[test]
    fn transparent_white_icons_are_separated_by_alpha_hash() {
        // RGB は全面 #FFFFFF、上半分不透明 vs 下半分不透明 → 2D 8×8 占有ビットマップが 64 ビット差（全面不透明とは 32 ビット差）
        // かつアルファ分散が高いため FLAG_LOW_VAR は立たない（既定検索から漏れない）
        let top_half = make_rgba8(64, 64, |_, y| [255, 255, 255, if y < 32 { 255 } else { 0 }]);
        let bottom_half = make_rgba8(64, 64, |_, y| {
            [255, 255, 255, if y >= 32 { 255 } else { 0 }]
        });

        let ht = compute_perceptual_hash(&top_half, 64, 64, false).unwrap();
        let hb = compute_perceptual_hash(&bottom_half, 64, 64, false).unwrap();
        assert_ne!(ht.flags & FLAG_HAS_ALPHA, 0);
        assert_ne!(hb.flags & FLAG_HAS_ALPHA, 0);
        assert_eq!(
            ht.flags & FLAG_LOW_VAR,
            0,
            "形のある白透過アイコンは低分散にしない"
        );
        assert_eq!(
            hb.flags & FLAG_LOW_VAR,
            0,
            "形のある白透過アイコンは低分散にしない"
        );
        assert_eq!(ht.phash64, 0);
        assert_eq!(hb.phash64, 0);
        assert_eq!(hamming(ht.alpha_hash64, hb.alpha_hash64), 64);
        let full_opaque = make_rgba8(64, 64, |_, _| [255, 255, 255, 255]);
        let hf = compute_perceptual_hash(&full_opaque, 64, 64, false).unwrap();
        assert_eq!(hamming(ht.alpha_hash64, hf.alpha_hash64), 32);

        let left_half = make_rgba8(64, 64, |x, _| [255, 255, 255, if x < 32 { 255 } else { 0 }]);
        let right_half = make_rgba8(64, 64, |x, _| {
            [255, 255, 255, if x >= 32 { 255 } else { 0 }]
        });
        let hl = compute_perceptual_hash(&left_half, 64, 64, false).unwrap();
        let hr = compute_perceptual_hash(&right_half, 64, 64, false).unwrap();
        assert_eq!(hamming(hl.alpha_hash64, hr.alpha_hash64), 64);
        assert_eq!(hamming(hl.alpha_hash64, hf.alpha_hash64), 32);

        // 半透明（alpha < 128）でもセル平均 > 画像平均の厳密整数比較により 64 ビット差で分離
        let semi_top = make_rgba8(64, 64, |_, y| [255, 255, 255, if y < 32 { 100 } else { 0 }]);
        let semi_bot = make_rgba8(64, 64, |_, y| {
            [255, 255, 255, if y >= 32 { 100 } else { 0 }]
        });
        let hst = compute_perceptual_hash(&semi_top, 64, 64, false).unwrap();
        let hsb = compute_perceptual_hash(&semi_bot, 64, 64, false).unwrap();
        assert_eq!(hst.flags & FLAG_LOW_VAR, 0);
        assert_eq!(hsb.flags & FLAG_LOW_VAR, 0);
        assert_eq!(hamming(hst.alpha_hash64, hsb.alpha_hash64), 64);

        // 2px 細線白アイコン（y=16..18 vs y=48..50）も 0 衝突せず >= 16 ビット差で分離
        let line_top = make_rgba8(64, 64, |_, y| {
            [255, 255, 255, if (16..18).contains(&y) { 255 } else { 0 }]
        });
        let line_bot = make_rgba8(64, 64, |_, y| {
            [255, 255, 255, if (48..50).contains(&y) { 255 } else { 0 }]
        });
        let hlt = compute_perceptual_hash(&line_top, 64, 64, false).unwrap();
        let hlb = compute_perceptual_hash(&line_bot, 64, 64, false).unwrap();
        assert_eq!(hlt.flags & FLAG_LOW_VAR, 0);
        assert_eq!(hlb.flags & FLAG_LOW_VAR, 0);
        assert!(
            hamming(hlt.alpha_hash64, hlb.alpha_hash64) >= 16,
            "thin line alpha_hash distance was {}",
            hamming(hlt.alpha_hash64, hlb.alpha_hash64)
        );
    }

    #[test]
    fn flat_image_sets_low_var_and_distinguishes_solid_colors() {
        let gray = make_rgba8(16, 16, |_, _| [120, 120, 120, 255]);
        let hg = compute_perceptual_hash(&gray, 16, 16, true).unwrap();
        assert_eq!(hg.phash64, 0);
        assert_eq!(hg.alpha_hash64, u64::MAX);
        assert_eq!(hg.luma_var, 0.0);
        assert_eq!(hg.flags & FLAG_LOW_VAR, FLAG_LOW_VAR);
        assert_eq!(hg.flags & FLAG_TINY, FLAG_TINY);
        assert_eq!(hg.flags & FLAG_ANIMATED, FLAG_ANIMATED);
        assert_eq!(hg.flags & FLAG_HAS_ALPHA, 0);

        let red = make_rgba8(32, 32, |_, _| [255, 0, 0, 255]);
        let near_red = make_rgba8(32, 32, |_, _| [250, 0, 0, 255]);
        let blue = make_rgba8(32, 32, |_, _| [0, 0, 255, 255]);
        let h_red = compute_perceptual_hash(&red, 32, 32, false).unwrap();
        let h_near_red = compute_perceptual_hash(&near_red, 32, 32, false).unwrap();
        let h_blue = compute_perceptual_hash(&blue, 32, 32, false).unwrap();
        assert_eq!(hamming(h_red.dhash64, h_blue.dhash64), 42);
        assert!(hamming(h_red.dhash64, h_near_red.dhash64) <= 1);
        assert_eq!(h_red.alpha_hash64, u64::MAX);
        let transparent = make_rgba8(32, 32, |_, _| [255, 0, 0, 0]);
        let h_tr = compute_perceptual_hash(&transparent, 32, 32, false).unwrap();
        assert_eq!(h_tr.alpha_hash64, 0);
        assert_eq!(hamming(h_red.alpha_hash64, h_tr.alpha_hash64), 64);
    }

    #[test]
    fn supports_non_rgba8_formats_deterministically() {
        let rgb = Raster::from_rows(
            32,
            32,
            PixelFormat::Rgb8,
            None,
            &(0..(32 * 32))
                .flat_map(|i| {
                    let x = (i % 32) as u8;
                    let y = (i / 32) as u8;
                    [x.wrapping_mul(7), y.wrapping_mul(8), x ^ y]
                })
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let gray = Raster::from_rows(
            32,
            32,
            PixelFormat::Gray8,
            None,
            &(0..(32 * 32))
                .map(|i| 255u8.saturating_sub(((i % 32) * 8) as u8))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let hr = compute_perceptual_hash(&rgb, 32, 32, false).unwrap();
        let hg = compute_perceptual_hash(&gray, 32, 32, false).unwrap();
        assert_eq!(hr.flags & FLAG_HAS_ALPHA, 0);
        assert_eq!(hg.flags & FLAG_HAS_ALPHA, 0);
        assert_ne!(hr.phash64, 0);
        assert_ne!(hg.dhash64, 0);
    }
}
