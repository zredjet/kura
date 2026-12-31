//! 修復ブラシ（動的深さ V-cycle 純 `f64` 四則 Poisson Seamless Cloning。M23 段 3。docs/editing.md §23.4）。
//!
//! - 方程式：$\Delta u = \Delta g$ in $\Omega_{\text{active}}$、不透明外部隣接画素で Dirichlet $u = f$、
//!   画像端および透明隣接画素（$a = 0$）で Neumann $\partial u / \partial n = 0$（切り抜き端での黒フリンジ完全防止）。
//! - $\Omega \cap \{a > 0\}$ の連結成分に Dirichlet 境界が 1 つもない孤立島（純 Neumann 特異系）は、
//!   ガイダンス $g$ の直接コピー（$g$ も透明または Laplace のときは無変更）へフォールバックする。
//! - V-cycle 配列（`u`・`rhs`・`res`・`flags`）は 1 チャンネルずつ直列再利用し、すべて `try_reserve_exact` で
//!   失敗可能確保する。ピーク作業領域は `bbox_area * 64`（上限 `1024²` で最大 64 MiB）内に収まる。
//! - 計算は純 IEEE-754 `f64` 四則（`+ - * /`）のみ（`libm`・`mul_add`・`HashMap` 不使用）。

use crate::error::EngineError;
use crate::geom::{IPoint, IRect, div_round_half_even};
use crate::imaging::pixels;
use crate::monitor::Monitor;
use crate::paint::retouch::HealMode;
use crate::paint::soft_brush::{
    SoftBrush, dab_coverage, dab_step, for_each_dab, soft_stroke_bounds,
};
use crate::value::{PixelFormat, Raster, TILE};

/// 修復ブラシのストローク外接矩形の面積上限（`1024 × 1024 = 1,048,576` 画素。docs/editing.md §23.4）。
pub const MAX_HEAL_BBOX_AREA: u64 = 1_048_576;

/// V-cycle の最大段数（最粗格子 `max(w, h) <= 8` まで動的に降りる）。
const MAX_VCYCLE_LEVELS: usize = 7;

/// V-cycle の反復回数（1 チャンネルあたり）。
const VCYCLE_COUNT: usize = 2;

/// 各段の前処理・後処理 Red-Black Gauss-Seidel SOR 反復回数。
const PRE_POST_SWEEPS: usize = 4;

/// 最粗格子の Red-Black Gauss-Seidel 反復回数。
const COARSE_SWEEPS: usize = 32;

/// Red-Black Gauss-Seidel SOR の緩和係数（$1.1 \in (0, 2)$：全 M-行列で収束保証、純 `f64` 四則のみ）。
const SOR_OMEGA: f64 = 1.1;

/// 境界・連結状態フラグ（細格子・粗格子共通）。
const FLAG_ACTIVE: u8 = 1 << 0;
const FLAG_DIRICHLET: u8 = 1 << 1;
const FLAG_NEUMANN: u8 = 1 << 2;
const FLAG_HAS_L: u8 = 1 << 3;
const FLAG_HAS_R: u8 = 1 << 4;
const FLAG_HAS_U: u8 = 1 << 5;
const FLAG_HAS_D: u8 = 1 << 6;

/// 修復ブラシのキャンバス内クリップ済み外接面積を返す（`infer` 上限検査・`work_bytes` 共通）。
pub fn heal_bbox_area(points: &[IPoint], brush: SoftBrush, w: u64, h: u64) -> u64 {
    let clip = IRect::new(
        0,
        0,
        u32::try_from(w).unwrap_or(u32::MAX),
        u32::try_from(h).unwrap_or(u32::MAX),
    );
    soft_stroke_bounds(points, brush, clip)
        .map_or(0, |r| u64::from(r.w).saturating_mul(u64::from(r.h)))
}

/// 修復ブラシ 1 回の作業領域見積もり（`bbox_area * 64`、上限 `1024²` で最大 64 MiB。docs/editing.md §23.4）。
pub fn heal_work_bytes(points: &[IPoint], brush: SoftBrush, w: u64, h: u64) -> u64 {
    heal_bbox_area(points, brush, w, h).saturating_mul(64)
}

/// 修復ブラシ 1 回の計算コスト見積もり（`MAX_PAINT_WORK` で検査）。
pub fn heal_work(points: &[IPoint], brush: SoftBrush, w: u64, h: u64) -> u64 {
    let base = crate::paint::soft_brush::soft_stroke_work(points, brush, w, h);
    let area = heal_bbox_area(points, brush, w, h);
    // V-cycle 2 回 × 最大 3 チャンネル × 16 演算相当を保守計上
    base.saturating_add(area.saturating_mul(64))
}

fn try_vec_zeroed<T: Copy>(len: usize, zero: T) -> Result<Vec<T>, EngineError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len)
        .map_err(|_| EngineError::Limit("修復ブラシの作業領域を確保できません".into()))?;
    v.resize(len, zero);
    Ok(v)
}

/// ラスタの 1 画素をネイティブ深度 `[0..=M]`（`M = 255` または `65_535`）の `[r, g, b, a]` で読む。
#[inline]
fn read_native_pixel(px: &Raster, fmt: PixelFormat, x: u32, y: u32) -> [u16; 4] {
    let Some(raw) = px.pixel(x, y) else {
        return [0, 0, 0, 0];
    };
    match fmt {
        PixelFormat::Rgba8 => [
            u16::from(raw[0]),
            u16::from(raw[1]),
            u16::from(raw[2]),
            u16::from(raw[3]),
        ],
        PixelFormat::Rgb8 => [u16::from(raw[0]), u16::from(raw[1]), u16::from(raw[2]), 255],
        PixelFormat::GrayA8 => {
            let g = u16::from(raw[0]);
            [g, g, g, u16::from(raw[1])]
        }
        PixelFormat::Gray8 => {
            let g = u16::from(raw[0]);
            [g, g, g, 255]
        }
        PixelFormat::Rgba16 => [
            u16::from_le_bytes([raw[0], raw[1]]),
            u16::from_le_bytes([raw[2], raw[3]]),
            u16::from_le_bytes([raw[4], raw[5]]),
            u16::from_le_bytes([raw[6], raw[7]]),
        ],
        PixelFormat::Rgb16 => [
            u16::from_le_bytes([raw[0], raw[1]]),
            u16::from_le_bytes([raw[2], raw[3]]),
            u16::from_le_bytes([raw[4], raw[5]]),
            65_535,
        ],
        PixelFormat::GrayA16 => {
            let g = u16::from_le_bytes([raw[0], raw[1]]);
            let a = u16::from_le_bytes([raw[2], raw[3]]);
            [g, g, g, a]
        }
        PixelFormat::Gray16 => {
            let g = u16::from_le_bytes([raw[0], raw[1]]);
            [g, g, g, 65_535]
        }
        PixelFormat::Indexed8 => [0, 0, 0, 0],
    }
}

/// 1 画素のアルファ値のみ高速判定する（`0` か非ゼロか）。
#[inline]
fn is_pixel_opaque(px: &Raster, fmt: PixelFormat, x: u32, y: u32) -> bool {
    if !fmt.has_alpha() {
        return true;
    }
    let Some(raw) = px.pixel(x, y) else {
        return false;
    };
    match fmt {
        PixelFormat::Rgba8 => raw[3] != 0,
        PixelFormat::GrayA8 => raw[1] != 0,
        PixelFormat::Rgba16 => (raw[6] | raw[7]) != 0,
        PixelFormat::GrayA16 => (raw[2] | raw[3]) != 0,
        _ => true,
    }
}

/// 選択されたガイダンス場 $g$。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Guidance {
    /// 画像内の `(x + dx, y + dy)`（端クランプ）からガイダンス $g$ を取得する。
    Shift(i64, i64),
    /// 純 Laplace 調和補間（$\Delta g = 0$）。
    Laplace,
}

/// `HealMode::Spot` の 8 方位非重複最小近傍探索（透明画素を含む候補を除外し、境界帯幅 4 px の SSD 最小を選ぶ）。
fn choose_spot_guidance(
    px: &Raster,
    fmt: PixelFormat,
    rect: IRect,
    mon: &dyn Monitor,
) -> Result<Guidance, EngineError> {
    let w = i64::from(px.width());
    let h = i64::from(px.height());
    let bw = i64::from(rect.w);
    let bh = i64::from(rect.h);
    let sx = bw + 4;
    let sy = bh + 4;
    let dirs: [(i64, i64); 8] = [
        (0, -sy),
        (0, sy),
        (-sx, 0),
        (sx, 0),
        (-sx, -sy),
        (sx, -sy),
        (-sx, sy),
        (sx, sy),
    ];

    let band_x0 = (rect.x - 4).max(0);
    let band_y0 = (rect.y - 4).max(0);
    let band_x1 = (rect.x + bw + 4).min(w);
    let band_y1 = (rect.y + bh + 4).min(h);
    let is_gray = matches!(
        fmt,
        PixelFormat::Gray8 | PixelFormat::Gray16 | PixelFormat::GrayA8 | PixelFormat::GrayA16
    );

    let mut best: Option<(u128, u128, (i64, i64))> = None;

    'cand: for (dx, dy) in dirs {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let cx0 = rect.x + dx;
        let cy0 = rect.y + dy;
        let cx1 = cx0 + bw;
        let cy1 = cy0 + bh;
        // 候補パッチ全体が画像内に収まること
        if cx0 < 0 || cy0 < 0 || cx1 > w || cy1 > h {
            continue;
        }
        // 透明画素（a == 0）を 1 画素でも含む候補を除外する
        if fmt.has_alpha() {
            for y in cy0..cy1 {
                if ((y - cy0) & 31) == 0 && mon.canceled() {
                    return Err(EngineError::Canceled);
                }
                for x in cx0..cx1 {
                    if !is_pixel_opaque(px, fmt, x as u32, y as u32) {
                        continue 'cand;
                    }
                }
            }
        }
        // 境界帯幅 4 px（rect 外周の不透明画素）の平均 SSD を厳密有理数比較で算出
        let mut ssd: u128 = 0;
        let mut count: u128 = 0;
        for by in band_y0..band_y1 {
            if ((by - band_y0) & 31) == 0 && mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let in_rect_y = by >= rect.y && by < rect.y + bh;
            for bx in band_x0..band_x1 {
                if in_rect_y && bx >= rect.x && bx < rect.x + bw {
                    continue;
                }
                let p = read_native_pixel(px, fmt, bx as u32, by as u32);
                if p[3] == 0 {
                    continue;
                }
                let gx = (bx + dx).clamp(0, w - 1) as u32;
                let gy = (by + dy).clamp(0, h - 1) as u32;
                let q = read_native_pixel(px, fmt, gx, gy);
                if q[3] == 0 {
                    continue;
                }
                count += 1;
                if is_gray {
                    let d = i64::from(p[0]) - i64::from(q[0]);
                    ssd = ssd.saturating_add((d * d) as u128);
                } else {
                    let dr = i64::from(p[0]) - i64::from(q[0]);
                    let dg = i64::from(p[1]) - i64::from(q[1]);
                    let db = i64::from(p[2]) - i64::from(q[2]);
                    ssd = ssd.saturating_add((dr * dr + dg * dg + db * db) as u128);
                }
            }
        }
        let is_better = match best {
            None => true,
            Some((b_ssd, b_cnt, _)) => match (count, b_cnt) {
                (0, 0) => false,
                (_, 0) => true,
                (0, _) => false,
                (c, bc) => ssd.saturating_mul(bc) < b_ssd.saturating_mul(c),
            },
        };
        if is_better {
            best = Some((ssd, count, (dx, dy)));
        }
    }

    Ok(match best {
        Some((_, _, (dx, dy))) => Guidance::Shift(dx, dy),
        None => Guidance::Laplace,
    })
}

/// マルチグリッドの 1 階層（物理座標系 $-\Delta u = f$ 準拠・非一様ノード間引き）。
///
/// 各軸の間引きは `0, 2, 4, ..., 2*(cw-2), fw-1` を選び、最外周境界（Dirichlet/Neumann）を
/// 常に粗格子の終端ノードへ一致させる。これにより `i < w - 1` は `i * s`、`i == w - 1` は
/// `max_coord` の閉形式で座標が一意に決まり、補助配列ゼロバイトで任意の非 2 べき寸法・
/// 異方性間引きを 2 次精度で収束させる。
struct MgLevel {
    w: usize,
    h: usize,
    sx: usize,
    sy: usize,
    max_x: usize,
    max_y: usize,
    coarsened_x: bool,
    coarsened_y: bool,
    flags: Vec<u8>,
    u: Vec<f64>,
    rhs: Vec<f64>,
    res: Vec<f64>,
}

impl MgLevel {
    #[inline]
    fn coord_x(&self, x: usize) -> f64 {
        if x + 1 == self.w {
            self.max_x as f64
        } else {
            (x * self.sx) as f64
        }
    }

    #[inline]
    fn coord_y(&self, y: usize) -> f64 {
        if y + 1 == self.h {
            self.max_y as f64
        } else {
            (y * self.sy) as f64
        }
    }

    /// X 方向の物理 2 階差分重み `(w_l, w_r)`（単位格子 `sx == 1` 時は `(1, 1)`）。
    #[inline]
    fn weights_x(&self, x: usize, has_l: bool, has_r: bool) -> (f64, f64) {
        if self.sx == 1 {
            return (if has_l { 1.0 } else { 0.0 }, if has_r { 1.0 } else { 0.0 });
        }
        let cx = self.coord_x(x);
        let hl = if has_l {
            if x > 0 { cx - self.coord_x(x - 1) } else { 1.0 }
        } else {
            0.0
        };
        let hr = if has_r {
            if x + 1 < self.w {
                self.coord_x(x + 1) - cx
            } else {
                1.0
            }
        } else {
            0.0
        };
        match (has_l, has_r) {
            (true, true) => {
                let inv = 2.0 / (hl + hr);
                (inv / hl, inv / hr)
            }
            (true, false) => (1.0 / (hl * hl), 0.0),
            (false, true) => (0.0, 1.0 / (hr * hr)),
            (false, false) => (0.0, 0.0),
        }
    }

    /// Y 方向の物理 2 階差分重み `(w_u, w_d)`（単位格子 `sy == 1` 時は `(1, 1)`）。
    #[inline]
    fn weights_y(&self, y: usize, has_u: bool, has_d: bool) -> (f64, f64) {
        if self.sy == 1 {
            return (if has_u { 1.0 } else { 0.0 }, if has_d { 1.0 } else { 0.0 });
        }
        let cy = self.coord_y(y);
        let hu = if has_u {
            if y > 0 { cy - self.coord_y(y - 1) } else { 1.0 }
        } else {
            0.0
        };
        let hd = if has_d {
            if y + 1 < self.h {
                self.coord_y(y + 1) - cy
            } else {
                1.0
            }
        } else {
            0.0
        };
        match (has_u, has_d) {
            (true, true) => {
                let inv = 2.0 / (hu + hd);
                (inv / hu, inv / hd)
            }
            (true, false) => (1.0 / (hu * hu), 0.0),
            (false, true) => (0.0, 1.0 / (hd * hd)),
            (false, false) => (0.0, 0.0),
        }
    }
}

/// 細格子 `flags`（`FLAG_ACTIVE` / `FLAG_DIRICHLET` / `FLAG_NEUMANN` 設定済み）に 4 隣接ビットを焼き込む。
fn fill_neighbor_bits(w: usize, h: usize, flags: &mut [u8]) {
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let idx = row + x;
            if (flags[idx] & FLAG_ACTIVE) == 0 {
                continue;
            }
            let mut bits = flags[idx];
            if x > 0 && (flags[idx - 1] & FLAG_NEUMANN) == 0 {
                bits |= FLAG_HAS_L;
            }
            if x + 1 < w && (flags[idx + 1] & FLAG_NEUMANN) == 0 {
                bits |= FLAG_HAS_R;
            }
            if y > 0 && (flags[idx - w] & FLAG_NEUMANN) == 0 {
                bits |= FLAG_HAS_U;
            }
            if y + 1 < h && (flags[idx + w] & FLAG_NEUMANN) == 0 {
                bits |= FLAG_HAS_D;
            }
            flags[idx] = bits;
        }
    }
}

/// レベル 0 の境界フラグを構築する（`dim > 8` の軸のみ外周 1 画素の明示 Dirichlet/Neumann 枠を付与）。
///
/// 1 画素枠を `dim > 8` の軸に限定することで、極端な細長領域（例：`1 × 1,048,576`）でも
/// ピークメモリが常に `work_bytes = bbox_area * 64` 未満に収まりつつ、間引く軸では外周の
/// Dirichlet/Neumann 境界が粗格子の終端ノードへ正確に写像される。
fn build_level0_flags(
    px: &Raster,
    fmt: PixelFormat,
    rect: IRect,
    island_flags: &[u8],
    pad_x: usize,
    pad_y: usize,
) -> Result<Vec<u8>, EngineError> {
    let bw = rect.w as usize;
    let bh = rect.h as usize;
    let gw = bw + 2 * pad_x;
    let gh = bh + 2 * pad_y;
    let img_w = i64::from(px.width());
    let img_h = i64::from(px.height());

    let mut flags = try_vec_zeroed::<u8>(gw * gh, 0)?;
    for gy_l in 0..gh {
        let img_y = rect.y + gy_l as i64 - pad_y as i64;
        let in_y = gy_l >= pad_y && gy_l < pad_y + bh;
        let row = gy_l * gw;
        for gx_l in 0..gw {
            let img_x = rect.x + gx_l as i64 - pad_x as i64;
            let in_x = gx_l >= pad_x && gx_l < pad_x + bw;
            let idx = row + gx_l;
            if in_x && in_y {
                let ridx = (gy_l - pad_y) * bw + (gx_l - pad_x);
                flags[idx] = match island_flags[ridx] {
                    2 => FLAG_ACTIVE,
                    3 => FLAG_NEUMANN,
                    _ => {
                        if is_pixel_opaque(px, fmt, img_x as u32, img_y as u32) {
                            FLAG_DIRICHLET
                        } else {
                            FLAG_NEUMANN
                        }
                    }
                };
            } else if img_x >= 0
                && img_x < img_w
                && img_y >= 0
                && img_y < img_h
                && is_pixel_opaque(px, fmt, img_x as u32, img_y as u32)
            {
                flags[idx] = FLAG_DIRICHLET;
            } else {
                flags[idx] = FLAG_NEUMANN;
            }
        }
    }

    fill_neighbor_bits(gw, gh, &mut flags);

    // パディングを持たない軸（dim <= 8）のみ、格子外 1 画素の Dirichlet 隣接ビットを補う
    if pad_x == 0 {
        for gy_l in 0..gh {
            let img_y = rect.y + gy_l as i64 - pad_y as i64;
            if img_y < 0 || img_y >= img_h {
                continue;
            }
            let left_idx = gy_l * gw;
            if (flags[left_idx] & FLAG_ACTIVE) != 0
                && rect.x > 0
                && is_pixel_opaque(px, fmt, (rect.x - 1) as u32, img_y as u32)
            {
                flags[left_idx] |= FLAG_HAS_L;
            }
            let right_idx = gy_l * gw + (gw - 1);
            let rx = rect.x + bw as i64;
            if (flags[right_idx] & FLAG_ACTIVE) != 0
                && rx < img_w
                && is_pixel_opaque(px, fmt, rx as u32, img_y as u32)
            {
                flags[right_idx] |= FLAG_HAS_R;
            }
        }
    }
    if pad_y == 0 {
        for gx_l in 0..gw {
            let img_x = rect.x + gx_l as i64 - pad_x as i64;
            if img_x < 0 || img_x >= img_w {
                continue;
            }
            if (flags[gx_l] & FLAG_ACTIVE) != 0
                && rect.y > 0
                && is_pixel_opaque(px, fmt, img_x as u32, (rect.y - 1) as u32)
            {
                flags[gx_l] |= FLAG_HAS_U;
            }
            let bot_idx = (gh - 1) * gw + gx_l;
            let by = rect.y + bh as i64;
            if (flags[bot_idx] & FLAG_ACTIVE) != 0
                && by < img_h
                && is_pixel_opaque(px, fmt, img_x as u32, by as u32)
            {
                flags[bot_idx] |= FLAG_HAS_D;
            }
        }
    }

    Ok(flags)
}

/// 粗格子添字 `c` に対応する細格子添字を返す（`coarsened` 時は `0, 2, ..., fw-1`）。
#[inline]
fn fine_index(c: usize, cw: usize, fw: usize, coarsened: bool) -> usize {
    if !coarsened {
        c
    } else if c + 1 == cw {
        fw - 1
    } else {
        c * 2
    }
}

/// 粗格子 `cflags` の 4 隣接ビット（細格子間の Dirichlet 補完・非パディング外周継承を含む）を焼き込む。
#[allow(clippy::too_many_arguments)]
fn populate_coarse_neighbor_bits(
    prev: &MgLevel,
    cflags: &mut [u8],
    cw: usize,
    ch: usize,
    coarsened_x: bool,
    coarsened_y: bool,
    pad_x: usize,
    pad_y: usize,
) {
    let fw = prev.w;
    let fh = prev.h;

    fill_neighbor_bits(cw, ch, cflags);

    // 細格子上で粗ノード間に挟まれた Dirichlet 画素を見落とさないよう補う
    if coarsened_x {
        for cy in 0..ch {
            let fy = fine_index(cy, ch, fh, coarsened_y);
            let crow = cy * cw;
            let frow = fy * fw;
            for cx in 0..cw {
                let ci = crow + cx;
                if (cflags[ci] & FLAG_ACTIVE) == 0 {
                    continue;
                }
                let fx = fine_index(cx, cw, fw, true);
                if cx > 0
                    && (cflags[ci - 1] & FLAG_NEUMANN) != 0
                    && fx > 0
                    && (prev.flags[frow + fx - 1] & FLAG_DIRICHLET) != 0
                {
                    cflags[ci] |= FLAG_HAS_L;
                }
                if cx + 1 < cw
                    && (cflags[ci + 1] & FLAG_NEUMANN) != 0
                    && fx + 1 < fw
                    && (prev.flags[frow + fx + 1] & FLAG_DIRICHLET) != 0
                {
                    cflags[ci] |= FLAG_HAS_R;
                }
            }
        }
    }
    if coarsened_y {
        for cy in 0..ch {
            let fy = fine_index(cy, ch, fh, true);
            let crow = cy * cw;
            for cx in 0..cw {
                let ci = crow + cx;
                if (cflags[ci] & FLAG_ACTIVE) == 0 {
                    continue;
                }
                let fx = fine_index(cx, cw, fw, coarsened_x);
                if cy > 0
                    && (cflags[ci - cw] & FLAG_NEUMANN) != 0
                    && fy > 0
                    && (prev.flags[(fy - 1) * fw + fx] & FLAG_DIRICHLET) != 0
                {
                    cflags[ci] |= FLAG_HAS_U;
                }
                if cy + 1 < ch
                    && (cflags[ci + cw] & FLAG_NEUMANN) != 0
                    && fy + 1 < fh
                    && (prev.flags[(fy + 1) * fw + fx] & FLAG_DIRICHLET) != 0
                {
                    cflags[ci] |= FLAG_HAS_D;
                }
            }
        }
    }

    // パディング無し軸（dim <= 8）の外周格子外 Dirichlet ビットをそのまま継承する
    if pad_x == 0 {
        for cy in 0..ch {
            let fy = fine_index(cy, ch, fh, coarsened_y);
            let li = cy * cw;
            if (cflags[li] & FLAG_ACTIVE) != 0 && (prev.flags[fy * fw] & FLAG_HAS_L) != 0 {
                cflags[li] |= FLAG_HAS_L;
            }
            let ri = cy * cw + (cw - 1);
            if (cflags[ri] & FLAG_ACTIVE) != 0 && (prev.flags[fy * fw + (fw - 1)] & FLAG_HAS_R) != 0
            {
                cflags[ri] |= FLAG_HAS_R;
            }
        }
    }
    if pad_y == 0 {
        for cx in 0..cw {
            let fx = fine_index(cx, cw, fw, coarsened_x);
            if (cflags[cx] & FLAG_ACTIVE) != 0 && (prev.flags[fx] & FLAG_HAS_U) != 0 {
                cflags[cx] |= FLAG_HAS_U;
            }
            let bi = (ch - 1) * cw + cx;
            if (cflags[bi] & FLAG_ACTIVE) != 0 && (prev.flags[(fh - 1) * fw + fx] & FLAG_HAS_D) != 0
            {
                cflags[bi] |= FLAG_HAS_D;
            }
        }
    }
}

/// 細格子 `prev` から 1 段階粗い `MgLevel` を非一様ノード間引きで構築する。
///
/// 粗格子での純 Neumann 特異系（$A_c \mathbf{1} = 0$ による発散）を完全に防ぐため、
/// 1. 細格子ノードが `FLAG_NEUMANN` のとき間引き軸 `±1` 近傍（最大 3×3）に `FLAG_DIRICHLET`
///    があれば `FLAG_DIRICHLET` へ昇格させ、細い不透明ネックや奇数座標境界が粗化で消えないようにする。
/// 2. 隣接ビット構築後に固定順 `Vec<u32>` BFS で Dirichlet アンカー（非 Active 側への `FLAG_HAS_*`）
///    へ到達できない粗アクティブ連結成分を `FLAG_NEUMANN` へ剪定する（全滅時は粗化打ち切り）。
///    BFS 作業領域は `u`/`rhs`/`res` 確保前に解放するためピークメモリ増分は 0 バイト。
fn coarsen_level(
    prev: &MgLevel,
    pad_x: usize,
    pad_y: usize,
) -> Result<Option<MgLevel>, EngineError> {
    if prev.w.max(prev.h) <= 8 {
        return Ok(None);
    }
    let coarsened_x = prev.w >= 3;
    let coarsened_y = prev.h >= 3;
    if !coarsened_x && !coarsened_y {
        return Ok(None);
    }
    let cw = if coarsened_x { prev.w / 2 + 1 } else { prev.w };
    let ch = if coarsened_y { prev.h / 2 + 1 } else { prev.h };
    let fw = prev.w;
    let fh = prev.h;
    let cn = cw * ch;

    let mut cflags = try_vec_zeroed::<u8>(cn, 0)?;
    let mut any_active = false;
    for cy in 0..ch {
        let fy = fine_index(cy, ch, fh, coarsened_y);
        let fy_lo = if coarsened_y {
            fy.saturating_sub(1)
        } else {
            fy
        };
        let fy_hi = if coarsened_y {
            (fy + 1).min(fh - 1)
        } else {
            fy
        };
        for cx in 0..cw {
            let fx = fine_index(cx, cw, fw, coarsened_x);
            let mut st = prev.flags[fy * fw + fx] & (FLAG_ACTIVE | FLAG_DIRICHLET | FLAG_NEUMANN);
            if (st & FLAG_NEUMANN) != 0 {
                let fx_lo = if coarsened_x {
                    fx.saturating_sub(1)
                } else {
                    fx
                };
                let fx_hi = if coarsened_x {
                    (fx + 1).min(fw - 1)
                } else {
                    fx
                };
                'nb: for ny in fy_lo..=fy_hi {
                    let frow = ny * fw;
                    for nx in fx_lo..=fx_hi {
                        if (prev.flags[frow + nx] & FLAG_DIRICHLET) != 0 {
                            st = FLAG_DIRICHLET;
                            break 'nb;
                        }
                    }
                }
            }
            if (st & FLAG_ACTIVE) != 0 {
                any_active = true;
            }
            cflags[cy * cw + cx] = st;
        }
    }
    if !any_active {
        return Ok(None);
    }

    populate_coarse_neighbor_bits(
        prev,
        &mut cflags,
        cw,
        ch,
        coarsened_x,
        coarsened_y,
        pad_x,
        pad_y,
    );

    // 粗格子上で Dirichlet アンカー（非 Active 側への `FLAG_HAS_*`）へ到達できない
    // 純 Neumann アクティブ連結成分を剪定し、全成分が厳密非特異 M-行列であることを保証する。
    let (remaining_active, pruned) = {
        let mut visited = try_vec_zeroed::<u8>(cn, 0)?;
        let mut queue: Vec<u32> = Vec::new();
        queue.try_reserve_exact(cn).map_err(|_| {
            EngineError::Limit("修復ブラシの粗格子連結検査領域を確保できません".into())
        })?;

        for cy in 0..ch {
            let row = cy * cw;
            for cx in 0..cw {
                let ci = row + cx;
                let f = cflags[ci];
                if (f & FLAG_ACTIVE) == 0 {
                    continue;
                }
                let anchored = ((f & FLAG_HAS_L) != 0
                    && (cx == 0 || (cflags[ci - 1] & FLAG_ACTIVE) == 0))
                    || ((f & FLAG_HAS_R) != 0
                        && (cx + 1 == cw || (cflags[ci + 1] & FLAG_ACTIVE) == 0))
                    || ((f & FLAG_HAS_U) != 0 && (cy == 0 || (cflags[ci - cw] & FLAG_ACTIVE) == 0))
                    || ((f & FLAG_HAS_D) != 0
                        && (cy + 1 == ch || (cflags[ci + cw] & FLAG_ACTIVE) == 0));
                if anchored {
                    visited[ci] = 1;
                    queue.push(ci as u32);
                }
            }
        }

        let mut head = 0usize;
        while head < queue.len() {
            let cur = queue[head] as usize;
            head += 1;
            let cx = cur % cw;
            let cy = cur / cw;
            let nbs = [
                cx.checked_sub(1).map(|nx| cy * cw + nx),
                (cx + 1 < cw).then_some(cy * cw + cx + 1),
                cy.checked_sub(1).map(|ny| ny * cw + cx),
                (cy + 1 < ch).then_some((cy + 1) * cw + cx),
            ];
            for nb in nbs.into_iter().flatten() {
                if (cflags[nb] & FLAG_ACTIVE) != 0 && visited[nb] == 0 {
                    visited[nb] = 1;
                    queue.push(nb as u32);
                }
            }
        }

        let mut remaining = 0usize;
        let mut any_pruned = false;
        for ci in 0..cn {
            if (cflags[ci] & FLAG_ACTIVE) != 0 {
                if visited[ci] == 0 {
                    cflags[ci] = FLAG_NEUMANN;
                    any_pruned = true;
                } else {
                    remaining += 1;
                }
            }
        }
        (remaining, any_pruned)
    };

    if remaining_active == 0 {
        return Ok(None);
    }
    if pruned {
        for flag in &mut cflags {
            *flag &= FLAG_ACTIVE | FLAG_DIRICHLET | FLAG_NEUMANN;
        }
        populate_coarse_neighbor_bits(
            prev,
            &mut cflags,
            cw,
            ch,
            coarsened_x,
            coarsened_y,
            pad_x,
            pad_y,
        );
    }

    Ok(Some(MgLevel {
        w: cw,
        h: ch,
        sx: if coarsened_x { prev.sx * 2 } else { prev.sx },
        sy: if coarsened_y { prev.sy * 2 } else { prev.sy },
        max_x: prev.max_x,
        max_y: prev.max_y,
        coarsened_x,
        coarsened_y,
        flags: cflags,
        u: try_vec_zeroed::<f64>(cn, 0.0)?,
        rhs: try_vec_zeroed::<f64>(cn, 0.0)?,
        res: try_vec_zeroed::<f64>(cn, 0.0)?,
    }))
}

/// Red-Black Gauss-Seidel SOR 反復（純 IEEE-754 `f64` 四則のみ・`mul_add` 不使用）。
///
/// `level == 0` では単位格子（`sx == 1 && sy == 1`）の高速経路を通り、粗格子では
/// 非一様間隔の物理 2 階差分重み `(w_l, w_r, w_u, w_d)` を用いる。
fn rbgs_sweep(level: &mut MgLevel, sweeps: usize, mon: &dyn Monitor) -> Result<(), EngineError> {
    let w = level.w;
    let h = level.h;
    let is_unit = level.sx == 1 && level.sy == 1;

    for sweep in 0..sweeps {
        if (sweep & 3) == 0 && mon.canceled() {
            return Err(EngineError::Canceled);
        }
        for color in 0..2usize {
            for y in 0..h {
                let row = y * w;
                let mut x = (y + color) & 1;
                while x < w {
                    let idx = row + x;
                    let f = level.flags[idx];
                    if (f & FLAG_ACTIVE) != 0 {
                        let has_l = (f & FLAG_HAS_L) != 0;
                        let has_r = (f & FLAG_HAS_R) != 0;
                        let has_u = (f & FLAG_HAS_U) != 0;
                        let has_d = (f & FLAG_HAS_D) != 0;
                        let (wl, wr, wu, wd) = if is_unit {
                            (
                                if has_l { 1.0 } else { 0.0 },
                                if has_r { 1.0 } else { 0.0 },
                                if has_u { 1.0 } else { 0.0 },
                                if has_d { 1.0 } else { 0.0 },
                            )
                        } else {
                            let (wl, wr) = level.weights_x(x, has_l, has_r);
                            let (wu, wd) = level.weights_y(y, has_u, has_d);
                            (wl, wr, wu, wd)
                        };
                        let deg = wl + wr + wu + wd;
                        if deg > 0.0 {
                            let mut sum = 0.0f64;
                            if has_l && x > 0 && (level.flags[idx - 1] & FLAG_ACTIVE) != 0 {
                                sum += wl * level.u[idx - 1];
                            }
                            if has_r && x + 1 < w && (level.flags[idx + 1] & FLAG_ACTIVE) != 0 {
                                sum += wr * level.u[idx + 1];
                            }
                            if has_u && y > 0 && (level.flags[idx - w] & FLAG_ACTIVE) != 0 {
                                sum += wu * level.u[idx - w];
                            }
                            if has_d && y + 1 < h && (level.flags[idx + w] & FLAG_ACTIVE) != 0 {
                                sum += wd * level.u[idx + w];
                            }
                            let target = (level.rhs[idx] + sum) / deg;
                            let cur = level.u[idx];
                            level.u[idx] = cur + SOR_OMEGA * (target - cur);
                        }
                    }
                    x += 2;
                }
            }
        }
    }
    Ok(())
}

/// 残差 $r = b - A u$ を算出する（純 IEEE-754 `f64` 四則のみ）。
fn compute_residual(level: &mut MgLevel) {
    let w = level.w;
    let h = level.h;
    let is_unit = level.sx == 1 && level.sy == 1;

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let idx = row + x;
            let f = level.flags[idx];
            if (f & FLAG_ACTIVE) == 0 {
                level.res[idx] = 0.0;
                continue;
            }
            let has_l = (f & FLAG_HAS_L) != 0;
            let has_r = (f & FLAG_HAS_R) != 0;
            let has_u = (f & FLAG_HAS_U) != 0;
            let has_d = (f & FLAG_HAS_D) != 0;
            let (wl, wr, wu, wd) = if is_unit {
                (
                    if has_l { 1.0 } else { 0.0 },
                    if has_r { 1.0 } else { 0.0 },
                    if has_u { 1.0 } else { 0.0 },
                    if has_d { 1.0 } else { 0.0 },
                )
            } else {
                let (wl, wr) = level.weights_x(x, has_l, has_r);
                let (wu, wd) = level.weights_y(y, has_u, has_d);
                (wl, wr, wu, wd)
            };
            let deg = wl + wr + wu + wd;
            let mut sum = 0.0f64;
            if has_l && x > 0 && (level.flags[idx - 1] & FLAG_ACTIVE) != 0 {
                sum += wl * level.u[idx - 1];
            }
            if has_r && x + 1 < w && (level.flags[idx + 1] & FLAG_ACTIVE) != 0 {
                sum += wr * level.u[idx + 1];
            }
            if has_u && y > 0 && (level.flags[idx - w] & FLAG_ACTIVE) != 0 {
                sum += wu * level.u[idx - w];
            }
            if has_d && y + 1 < h && (level.flags[idx + w] & FLAG_ACTIVE) != 0 {
                sum += wd * level.u[idx + w];
            }
            level.res[idx] = level.rhs[idx] - (deg * level.u[idx] - sum);
        }
    }
}

/// 細格子の残差を粗格子の右辺へフル重み付け `[1, 2, 1] / 4` で制限する（物理 $-\Delta$ スケールのまま平均）。
fn restrict_residual(fine: &MgLevel, coarse: &mut MgLevel) {
    let fw = fine.w;
    let fh = fine.h;
    let cw = coarse.w;
    let ch = coarse.h;
    let cx_do = coarse.coarsened_x;
    let cy_do = coarse.coarsened_y;

    let taps_x: &[(isize, f64)] = if cx_do {
        &[(-1, 1.0), (0, 2.0), (1, 1.0)]
    } else {
        &[(0, 1.0)]
    };
    let taps_y: &[(isize, f64)] = if cy_do {
        &[(-1, 1.0), (0, 2.0), (1, 1.0)]
    } else {
        &[(0, 1.0)]
    };

    for cy in 0..ch {
        let fy = fine_index(cy, ch, fh, cy_do);
        let crow = cy * cw;
        for cx in 0..cw {
            let cidx = crow + cx;
            coarse.u[cidx] = 0.0;
            if (coarse.flags[cidx] & FLAG_ACTIVE) == 0 {
                coarse.rhs[cidx] = 0.0;
                continue;
            }
            let fx = fine_index(cx, cw, fw, cx_do);
            let mut sum = 0.0f64;
            let mut wsum = 0.0f64;
            for &(dy, wy) in taps_y {
                let ny = fy as isize + dy;
                if ny < 0 || ny >= fh as isize {
                    continue;
                }
                let nyu = ny as usize;
                let frow = nyu * fw;
                for &(dx, wx) in taps_x {
                    let nx = fx as isize + dx;
                    if nx < 0 || nx >= fw as isize {
                        continue;
                    }
                    let nf = fine.flags[frow + nx as usize];
                    if (nf & FLAG_NEUMANN) != 0 {
                        continue;
                    }
                    let wt = wx * wy;
                    wsum += wt;
                    if (nf & FLAG_ACTIVE) != 0 {
                        sum += wt * fine.res[frow + nx as usize];
                    }
                }
            }
            coarse.rhs[cidx] = if wsum > 0.0 { sum / wsum } else { 0.0 };
        }
    }
}

/// 1 次元細格子添字 `f_idx` を挟む粗格子ノード `(c0, c1)` と線形補間係数 `t` を閉形式で返す。
#[inline]
fn bracket_1d(
    f_idx: usize,
    fw: usize,
    fs: usize,
    cw: usize,
    cs: usize,
    max_c: usize,
    coarsened: bool,
) -> (usize, usize, f64) {
    if !coarsened {
        return (f_idx, f_idx, 0.0);
    }
    if f_idx + 1 == fw {
        return (cw - 1, cw - 1, 0.0);
    }
    if (f_idx & 1) == 0 {
        let c = f_idx / 2;
        return (c, c, 0.0);
    }
    let c0 = f_idx / 2;
    let c1 = c0 + 1;
    let t = if c1 + 1 < cw {
        0.5
    } else {
        let xf = (f_idx * fs) as f64;
        let x0 = (c0 * cs) as f64;
        let x1 = max_c as f64;
        (xf - x0) / (x1 - x0)
    };
    (c0, c1, t)
}

/// 粗格子の誤差補正を細格子へ非一様双線形補間して加算する（Neumann セルは除外し黒引き込みを防止）。
fn prolongate_add(coarse: &MgLevel, fine: &mut MgLevel) {
    let fw = fine.w;
    let fh = fine.h;
    let cw = coarse.w;
    let ch = coarse.h;
    let cx_do = coarse.coarsened_x;
    let cy_do = coarse.coarsened_y;

    for fy in 0..fh {
        let (cy0, cy1, ty) = bracket_1d(fy, fh, fine.sy, ch, coarse.sy, coarse.max_y, cy_do);
        let wy0 = 1.0 - ty;
        let wy1 = ty;
        let frow = fy * fw;
        for fx in 0..fw {
            let fidx = frow + fx;
            if (fine.flags[fidx] & FLAG_ACTIVE) == 0 {
                continue;
            }
            let (cx0, cx1, tx) = bracket_1d(fx, fw, fine.sx, cw, coarse.sx, coarse.max_x, cx_do);
            let wx0 = 1.0 - tx;
            let wx1 = tx;
            let taps = [
                (cx0, cy0, wx0 * wy0),
                (cx1, cy0, wx1 * wy0),
                (cx0, cy1, wx0 * wy1),
                (cx1, cy1, wx1 * wy1),
            ];
            let mut num = 0.0f64;
            let mut den = 0.0f64;
            for (cx, cy, wt) in taps {
                if wt == 0.0 {
                    continue;
                }
                let cidx = cy * cw + cx;
                let cf = coarse.flags[cidx];
                if (cf & FLAG_NEUMANN) != 0 {
                    continue;
                }
                den += wt;
                if (cf & FLAG_ACTIVE) != 0 {
                    num += wt * coarse.u[cidx];
                }
            }
            if den > 0.0 {
                fine.u[fidx] += num / den;
            }
        }
    }
}

/// 動的深さ V-cycle を 1 回実行する（非再帰・配列スライス上の往復）。
fn vcycle_once(levels: &mut [MgLevel], mon: &dyn Monitor) -> Result<(), EngineError> {
    let last = levels.len() - 1;
    // 下り（前平滑化 → 残差 → 制限）
    for l in 0..last {
        rbgs_sweep(&mut levels[l], PRE_POST_SWEEPS, mon)?;
        compute_residual(&mut levels[l]);
        let (left, right) = levels.split_at_mut(l + 1);
        restrict_residual(&left[l], &mut right[0]);
    }
    // 最粗格子
    rbgs_sweep(&mut levels[last], COARSE_SWEEPS, mon)?;
    // 上り（補間加算 → 後平滑化）
    for l in (0..last).rev() {
        let (left, right) = levels.split_at_mut(l + 1);
        prolongate_add(&right[0], &mut left[l]);
        rbgs_sweep(&mut levels[l], PRE_POST_SWEEPS, mon)?;
    }
    Ok(())
}

/// 1 チャンネルぶんの初期値 `u`（元画素 `f`）と右辺 `rhs`（Dirichlet 項＋ガイダンス発散 $\Delta g$）を構築する。
#[allow(clippy::too_many_arguments)]
fn setup_channel_rhs(
    px: &Raster,
    fmt: PixelFormat,
    rect: IRect,
    pad_x: usize,
    pad_y: usize,
    ch: usize,
    guidance: Guidance,
    level0: &mut MgLevel,
) {
    let gw = level0.w;
    let gh = level0.h;
    let img_w = i64::from(px.width());
    let img_h = i64::from(px.height());

    let read_ch = |x: i64, y: i64| -> (f64, bool) {
        let p = read_native_pixel(px, fmt, x as u32, y as u32);
        (f64::from(p[ch]), p[3] != 0)
    };
    let read_g = |x: i64, y: i64| -> (f64, bool) {
        match guidance {
            Guidance::Laplace => (0.0, false),
            Guidance::Shift(dx, dy) => {
                let gx = (x + dx).clamp(0, img_w - 1) as u32;
                let gy = (y + dy).clamp(0, img_h - 1) as u32;
                let p = read_native_pixel(px, fmt, gx, gy);
                (f64::from(p[ch]), p[3] != 0)
            }
        }
    };

    for gy_l in 0..gh {
        let gy = rect.y + gy_l as i64 - pad_y as i64;
        let row = gy_l * gw;
        for gx_l in 0..gw {
            let idx = row + gx_l;
            let f_flag = level0.flags[idx];
            if (f_flag & FLAG_ACTIVE) == 0 {
                level0.u[idx] = 0.0;
                level0.rhs[idx] = 0.0;
                continue;
            }
            let gx = rect.x + gx_l as i64 - pad_x as i64;
            let (fp, _) = read_ch(gx, gy);
            level0.u[idx] = fp;

            let (gp, gp_ok) = read_g(gx, gy);
            let mut b = 0.0f64;

            let neighbors: [(u8, i64, i64, Option<usize>); 4] = [
                (
                    FLAG_HAS_L,
                    gx - 1,
                    gy,
                    gx_l.checked_sub(1).map(|nx| row + nx),
                ),
                (
                    FLAG_HAS_R,
                    gx + 1,
                    gy,
                    (gx_l + 1 < gw).then_some(row + gx_l + 1),
                ),
                (
                    FLAG_HAS_U,
                    gx,
                    gy - 1,
                    gy_l.checked_sub(1).map(|ny| ny * gw + gx_l),
                ),
                (
                    FLAG_HAS_D,
                    gx,
                    gy + 1,
                    (gy_l + 1 < gh).then_some((gy_l + 1) * gw + gx_l),
                ),
            ];
            for (bit, nx, ny, nidx) in neighbors {
                if (f_flag & bit) == 0 {
                    continue;
                }
                let is_nb_active = nidx.is_some_and(|ni| (level0.flags[ni] & FLAG_ACTIVE) != 0);
                if !is_nb_active {
                    let (fq, _) = read_ch(nx, ny);
                    b += fq;
                }
                if gp_ok {
                    let (gq, gq_ok) = read_g(nx, ny);
                    if gq_ok {
                        b += gp - gq;
                    }
                }
            }
            level0.rhs[idx] = b;
        }
    }
}

/// 修復ブラシ 1 動作を `Raster` へ適用する（docs/editing.md §23.4）。
pub fn apply_heal(
    px: &mut Raster,
    offset: IPoint,
    mode: HealMode,
    brush: SoftBrush,
    points: &[IPoint],
    mon: &dyn Monitor,
) -> Result<(), EngineError> {
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    let fmt = px.format();
    if fmt == PixelFormat::Indexed8 {
        return Err(EngineError::Unsupported(
            "パレットの画像では修復ブラシを使えません".into(),
        ));
    }
    let width = px.width();
    let height = px.height();
    if width == 0 || height == 0 || points.is_empty() {
        return Ok(());
    }

    // キャンバス座標のままクリップ外接矩形を求め、点列のヒープ複製を行わずフレームローカルへ写像する（E25 厳密遵守）
    let canvas_clip = IRect::new(offset.x, offset.y, width, height);
    let Some(canvas_rect) = soft_stroke_bounds(points, brush, canvas_clip) else {
        return Ok(());
    };
    let rect = IRect::new(
        canvas_rect.x - offset.x,
        canvas_rect.y - offset.y,
        canvas_rect.w,
        canvas_rect.h,
    );
    let bw = rect.w as usize;
    let bh = rect.h as usize;
    let n = bw
        .checked_mul(bh)
        .ok_or_else(|| EngineError::Limit("修復領域が大きすぎます".into()))?;
    if (n as u64) > MAX_HEAL_BBOX_AREA {
        return Err(EngineError::Limit(format!(
            "修復領域の面積（{n} 画素）が上限（{MAX_HEAL_BBOX_AREA} 画素）を超えています"
        )));
    }

    // 1. ブラシ硬さカバレッジマスク（Ω）を構築（2 * N バイト）
    let mut cov_mask = try_vec_zeroed::<u16>(n, 0)?;
    let (r_in, r_out, span) = brush.radii();
    let r_out_i128 = i128::from(r_out);
    let step = dab_step(brush);
    let off_fx = i128::from(offset.x) * 256;
    let off_fy = i128::from(offset.y) * 256;
    let rx0 = i128::from(rect.x);
    let ry0 = i128::from(rect.y);
    let rx1 = rx0 + bw as i128;
    let ry1 = ry0 + bh as i128;
    let mut any_cov = false;

    for_each_dab(points, step, 0, false, mon, |center| {
        let lcx = i128::from(center.x) - off_fx;
        let lcy = i128::from(center.y) - off_fy;
        let px_min = (lcx - r_out_i128 - 128).div_euclid(256) + 1;
        let px_max = (lcx + r_out_i128 - 129).div_euclid(256);
        let py_min = (lcy - r_out_i128 - 128).div_euclid(256) + 1;
        let py_max = (lcy + r_out_i128 - 129).div_euclid(256);
        let x0 = px_min.max(rx0);
        let x1 = (px_max + 1).min(rx1);
        let y0 = py_min.max(ry0);
        let y1 = (py_max + 1).min(ry1);
        if x0 >= x1 || y0 >= y1 {
            return Ok(());
        }
        for py in y0..y1 {
            let dy = (py * 256 + 128).abs_diff(lcy) as u64;
            let row = (py - ry0) as usize * bw;
            for pxx in x0..x1 {
                let dx = (pxx * 256 + 128).abs_diff(lcx) as u64;
                let cov = dab_coverage(brush.shape, dx, dy, r_in, r_out, span);
                if cov > 0 {
                    any_cov = true;
                    let idx = row + (pxx - rx0) as usize;
                    if cov > cov_mask[idx] {
                        cov_mask[idx] = cov;
                    }
                }
            }
        }
        Ok(())
    })?;

    if !any_cov {
        return Ok(());
    }

    // 2. Ω 画素の分類と孤立島（純 Neumann 連結成分）の検出（固定順 Vec BFS）
    //    state: 0 = Ω 外または透明, 1 = Ω 内不透明（未到達）, 2 = Dirichlet 接続済み, 3 = 孤立島
    let mut level0_flags = try_vec_zeroed::<u8>(n, 0)?;
    let mut island_flags = try_vec_zeroed::<u8>(n, 0)?;
    let mut any_opaque_omega = false;
    let img_w = i64::from(width);
    let img_h = i64::from(height);

    for ly in 0..bh {
        let gy = rect.y + ly as i64;
        let row = ly * bw;
        for lx in 0..bw {
            let gx = rect.x + lx as i64;
            let idx = row + lx;
            let opaque = is_pixel_opaque(px, fmt, gx as u32, gy as u32);
            if !opaque {
                level0_flags[idx] = FLAG_NEUMANN;
            } else if cov_mask[idx] > 0 {
                any_opaque_omega = true;
                island_flags[idx] = 1;
            } else {
                level0_flags[idx] = FLAG_DIRICHLET;
            }
        }
    }
    if !any_opaque_omega {
        return Ok(());
    }

    // Dirichlet 境界に隣接する Ω 画素を起点に BFS（孤立島以外は FLAG_ACTIVE に確定）
    {
        let mut queue: Vec<u32> = Vec::new();
        queue
            .try_reserve_exact(n)
            .map_err(|_| EngineError::Limit("修復ブラシの連結検査領域を確保できません".into()))?;
        for ly in 0..bh {
            let gy = rect.y + ly as i64;
            let row = ly * bw;
            for lx in 0..bw {
                let idx = row + lx;
                if island_flags[idx] != 1 {
                    continue;
                }
                let gx = rect.x + lx as i64;
                let touches_dirichlet = (lx > 0 && (level0_flags[idx - 1] & FLAG_DIRICHLET) != 0)
                    || (lx == 0 && gx > 0 && is_pixel_opaque(px, fmt, (gx - 1) as u32, gy as u32))
                    || (lx + 1 < bw && (level0_flags[idx + 1] & FLAG_DIRICHLET) != 0)
                    || (lx + 1 == bw
                        && gx + 1 < img_w
                        && is_pixel_opaque(px, fmt, (gx + 1) as u32, gy as u32))
                    || (ly > 0 && (level0_flags[idx - bw] & FLAG_DIRICHLET) != 0)
                    || (ly == 0 && gy > 0 && is_pixel_opaque(px, fmt, gx as u32, (gy - 1) as u32))
                    || (ly + 1 < bh && (level0_flags[idx + bw] & FLAG_DIRICHLET) != 0)
                    || (ly + 1 == bh
                        && gy + 1 < img_h
                        && is_pixel_opaque(px, fmt, gx as u32, (gy + 1) as u32));
                if touches_dirichlet {
                    island_flags[idx] = 2;
                    queue.push(idx as u32);
                }
            }
        }
        let mut head = 0usize;
        while head < queue.len() {
            let cur = queue[head] as usize;
            head += 1;
            let cx = cur % bw;
            let cy = cur / bw;
            let nbs = [
                cx.checked_sub(1).map(|nx| cy * bw + nx),
                (cx + 1 < bw).then_some(cy * bw + cx + 1),
                cy.checked_sub(1).map(|ny| ny * bw + cx),
                (cy + 1 < bh).then_some((cy + 1) * bw + cx),
            ];
            for nb in nbs.into_iter().flatten() {
                if island_flags[nb] == 1 {
                    island_flags[nb] = 2;
                    queue.push(nb as u32);
                }
            }
        }
    }

    let mut any_solve = false;
    let mut any_island = false;
    for flag in &mut island_flags {
        match *flag {
            2 => {
                any_solve = true;
            }
            1 => {
                // 孤立島：Poisson ソルバ側からは Neumann 扱いとし、後段で g 直接コピーする
                *flag = 3;
                any_island = true;
            }
            _ => {}
        }
    }
    drop(level0_flags);

    // 3. ガイダンス場 g の決定
    let guidance = match mode {
        HealMode::Spot => choose_spot_guidance(px, fmt, rect, mon)?,
        HealMode::Source { delta } => {
            let dx = div_round_half_even(i128::from(delta.x), 256).unwrap_or(0);
            let dy = div_round_half_even(i128::from(delta.y), 256).unwrap_or(0);
            Guidance::Shift(dx, dy)
        }
    };

    let is_gray = matches!(
        fmt,
        PixelFormat::Gray8 | PixelFormat::Gray16 | PixelFormat::GrayA8 | PixelFormat::GrayA16
    );
    let ch_count = if is_gray { 1usize } else { 3usize };
    let ch_max = pixels::channel_max(fmt) as f64;
    let ch_max_u16 = pixels::channel_max(fmt) as u16;

    // 4. 解決対象があるときのみ動的深さ V-cycle 階層を構築し、1 チャンネルずつ直列再利用で解く
    let mut solved = try_vec_zeroed::<[u16; 3]>(n, [0; 3])?;

    if any_solve {
        let pad_x = usize::from(bw > 8);
        let pad_y = usize::from(bh > 8);
        let gw = bw + 2 * pad_x;
        let gh = bh + 2 * pad_y;
        let gn = gw * gh;
        let padded_flags = build_level0_flags(px, fmt, rect, &island_flags, pad_x, pad_y)?;
        let mut levels: Vec<MgLevel> = Vec::with_capacity(MAX_VCYCLE_LEVELS);
        levels.push(MgLevel {
            w: gw,
            h: gh,
            sx: 1,
            sy: 1,
            max_x: gw - 1,
            max_y: gh - 1,
            coarsened_x: false,
            coarsened_y: false,
            flags: padded_flags,
            u: try_vec_zeroed::<f64>(gn, 0.0)?,
            rhs: try_vec_zeroed::<f64>(gn, 0.0)?,
            res: try_vec_zeroed::<f64>(gn, 0.0)?,
        });
        while levels.len() < MAX_VCYCLE_LEVELS {
            let Some(next) = coarsen_level(&levels[levels.len() - 1], pad_x, pad_y)? else {
                break;
            };
            levels.push(next);
        }

        for ch in [0usize, 1, 2].into_iter().take(ch_count) {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            setup_channel_rhs(px, fmt, rect, pad_x, pad_y, ch, guidance, &mut levels[0]);
            for _ in 0..VCYCLE_COUNT {
                vcycle_once(&mut levels, mon)?;
            }
            let u0 = &levels[0].u;
            let f0 = &levels[0].flags;
            for ly in 0..bh {
                let grow = (ly + pad_y) * gw + pad_x;
                let rrow = ly * bw;
                for lx in 0..bw {
                    let gidx = grow + lx;
                    if (f0[gidx] & FLAG_ACTIVE) != 0 {
                        let v = u0[gidx];
                        let clamped = if v <= 0.0 {
                            0.0
                        } else if v >= ch_max {
                            ch_max
                        } else {
                            v
                        };
                        solved[rrow + lx][ch] = (clamped.round_ties_even() as u16).min(ch_max_u16);
                    }
                }
            }
        }
    }

    // 5. 孤立島（island_flags == 3）は g の直接コピー（g が透明または Laplace なら無変更）
    if any_island {
        match guidance {
            Guidance::Shift(dx, dy) => {
                for ly in 0..bh {
                    let gy = rect.y + ly as i64;
                    let row = ly * bw;
                    for lx in 0..bw {
                        let idx = row + lx;
                        if island_flags[idx] != 3 {
                            continue;
                        }
                        let gx = rect.x + lx as i64;
                        let sx = (gx + dx).clamp(0, img_w - 1) as u32;
                        let sy = (gy + dy).clamp(0, img_h - 1) as u32;
                        let gpx = read_native_pixel(px, fmt, sx, sy);
                        if gpx[3] > 0 {
                            solved[idx] = [gpx[0], gpx[1], gpx[2]];
                        } else {
                            // g も透明なら無変更
                            island_flags[idx] = 0;
                        }
                    }
                }
            }
            Guidance::Laplace => {
                for flag in &mut island_flags {
                    if *flag == 3 {
                        *flag = 0;
                    }
                }
            }
        }
    }

    // 6. ブラシ硬さマスク cov でブレンドしてラスタへ反映（アルファ保存・タイル単位 CoW）
    let tx0 = rect.x as u32 / TILE;
    let tx1 = (rect.x as u32 + rect.w - 1) / TILE;
    let ty0 = rect.y as u32 / TILE;
    let ty1 = (rect.y as u32 + rect.h - 1) / TILE;
    let bpp = px.bpp();

    for ty in ty0..=ty1 {
        let tr = px.tile_rect(0, ty);
        let y0 = (rect.y as u32).max(tr.y as u32);
        let y1 = (rect.y as u32 + rect.h - 1).min(tr.y as u32 + tr.h - 1);
        for tx in tx0..=tx1 {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let tr = px.tile_rect(tx, ty);
            let x0 = (rect.x as u32).max(tr.x as u32);
            let x1 = (rect.x as u32 + rect.w - 1).min(tr.x as u32 + tr.w - 1);

            // このタイル内に書き換え対象が 1 画素でもあるか確認してから CoW 取得
            let mut dirty = false;
            'scan: for py in y0..=y1 {
                let row = (py - rect.y as u32) as usize * bw;
                for pxx in x0..=x1 {
                    let idx = row + (pxx - rect.x as u32) as usize;
                    if island_flags[idx] == 2 || island_flags[idx] == 3 {
                        dirty = true;
                        break 'scan;
                    }
                }
            }
            if !dirty {
                continue;
            }

            let tile = px.try_tile_mut(tx, ty)?;
            let tw = tr.w as usize;
            for py in y0..=y1 {
                let row = (py - rect.y as u32) as usize * bw;
                let trow = (py - tr.y as u32) as usize * tw;
                for pxx in x0..=x1 {
                    let idx = row + (pxx - rect.x as u32) as usize;
                    if island_flags[idx] != 2 && island_flags[idx] != 3 {
                        continue;
                    }
                    let cov = u64::from(cov_mask[idx]);
                    if cov == 0 {
                        continue;
                    }
                    let inv = 65_535 - cov;
                    let off = (trow + (pxx - tr.x as u32) as usize) * bpp;
                    let s = solved[idx];
                    match fmt {
                        PixelFormat::Rgba8 | PixelFormat::Rgb8 => {
                            for (ch, &sc) in s.iter().enumerate() {
                                let d = u64::from(tile[off + ch]);
                                tile[off + ch] =
                                    ((d * inv + u64::from(sc) * cov + 32_767) / 65_535) as u8;
                            }
                        }
                        PixelFormat::GrayA8 | PixelFormat::Gray8 => {
                            let d = u64::from(tile[off]);
                            tile[off] = ((d * inv + u64::from(s[0]) * cov + 32_767) / 65_535) as u8;
                        }
                        PixelFormat::Rgba16 | PixelFormat::Rgb16 => {
                            for (ch, &sc) in s.iter().enumerate() {
                                let b0 = off + ch * 2;
                                let d = u64::from(u16::from_le_bytes([tile[b0], tile[b0 + 1]]));
                                let v = ((d * inv + u64::from(sc) * cov + 32_767) / 65_535) as u16;
                                tile[b0..b0 + 2].copy_from_slice(&v.to_le_bytes());
                            }
                        }
                        PixelFormat::GrayA16 | PixelFormat::Gray16 => {
                            let d = u64::from(u16::from_le_bytes([tile[off], tile[off + 1]]));
                            let v = ((d * inv + u64::from(s[0]) * cov + 32_767) / 65_535) as u16;
                            tile[off..off + 2].copy_from_slice(&v.to_le_bytes());
                        }
                        PixelFormat::Indexed8 => {}
                    }
                }
            }
            px.compact_tile(tx, ty);
        }
    }

    Ok(())
}
