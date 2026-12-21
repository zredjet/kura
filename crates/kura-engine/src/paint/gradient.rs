//! グラデーションの道具（線形・円形・角度＋凍結 64×64 ブルーノイズ RPDF ディザ。M23 段 2。docs/editing.md §23.3）。
//!
//! - 線形（`Linear`）・円形（`Radial`）は純整数（`Numeric::Exact`、`target: "*"`）。
//! - 角度（`Angular`）のみ純 IEEE-754 `f64` 四則の凍結近似 `crate::math::atan2_approx`（`mul_add`・`libm` 不使用）を使い `Numeric::Float`。
//! - 多点ストップ（2〜32 個）は 16 ビット乗算済み線形補間し、$a_{16} = 0 \implies [0, 0, 0, 0]$ 正規化で黒フリンジを防ぐ。
//! - 8 ビット形式のディザは凍結 64×64 Void-and-Cluster 表 `BLUE_NOISE_64` の 1 回引き無偏 RPDF を全色チャンネルへ共通適用し、
//!   アルファチャンネルは非ディザとする（純黒・純白・全 8 ビットフラット色 0% 斑点、中間値 50.0% 無偏）。
//! - 合成は `imaging::blend_w3c` の純整数 15 モードを `layer.blend` v2・柔らかい筆と完全共有し、`Raster::update_tiles` でタイル並列実行する。

use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::geom::{IPoint, IRect, fixed_coord_ok};
use crate::imaging::blend_w3c::{
    SoftBlendMode, composite_over_gray_int, composite_over_int, round_div,
};
use crate::monitor::Monitor;
use crate::paint::blue_noise::BLUE_NOISE_64;
use crate::value::{PixelFormat, Raster};

/// グラデーションの色ストップの最小個数。
pub const MIN_GRADIENT_STOPS: usize = 2;

/// グラデーションの色ストップの最大個数。
pub const MAX_GRADIENT_STOPS: usize = 32;

/// グラデーションの種別（docs/editing.md §23.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GradientKind {
    /// 線形グラデーション（純整数・`Numeric::Exact`）。
    Linear,
    /// 円形グラデーション（純整数・`Numeric::Exact`）。
    Radial,
    /// 角度グラデーション（`math::atan2_approx`・`Numeric::Float`）。
    Angular,
}

/// グラデーションの色の停車点（ストップ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GradientStop {
    /// グラデーション上の位置（`0..=65535`、`0` = 始点、`65535` = 終点）。
    pub pos: u16,
    /// 停車点の色（RGBA8 ストレートアルファ）。
    pub color: [u8; 4],
}

/// 非負整数 `n / d`（`d > 0`）の最近偶数丸め除算（`u128` 版・中間乗算あふれなし）。
#[inline]
fn div_round_half_even_u128(n: u128, d: u128) -> u128 {
    let q = n / d;
    let r = n - q * d;
    let hi = d - r;
    if r > hi || (r == hi && (q & 1) != 0) {
        q + 1
    } else {
        q
    }
}

/// 固定除数 `d: u64`（`d >= 1`）に対する 1 ビット厳密な乗算逆数除算器（最近偶数丸め専用）。
///
/// 2 べきでない `d` では `s = 63 - d.leading_zeros()`（$2^s < d < 2^{s+1}$）・
/// $m = \lfloor 2^{64+s} / d \rfloor < 2^{64}$ を事前計算し、
/// $q_{\text{est}} = \lfloor n \cdot m / 2^{64+s} \rfloor \in \{q - 1, q\}$ から 1 回の補正で
/// 任意の `n: u64` に対し `div_round_half_even_u64(n, d)` と 1 ビット完全一致する。
#[derive(Clone, Copy)]
struct FastDivU64 {
    d: u64,
    /// `0` のときは `d` が 2 べき（`shift = d.trailing_zeros()`）。
    m: u64,
    shift: u32,
}

impl FastDivU64 {
    #[inline]
    fn new(d: u64) -> Self {
        if d <= 1 {
            return Self {
                d: 1,
                m: 0,
                shift: 0,
            };
        }
        if d.is_power_of_two() {
            return Self {
                d,
                m: 0,
                shift: d.trailing_zeros(),
            };
        }
        let s = 63 - d.leading_zeros();
        let m = ((1u128 << (64 + s)) / u128::from(d)) as u64;
        Self {
            d,
            m,
            shift: 64 + s,
        }
    }

    /// `n / self.d` の最近偶数丸め（`u64` 除算命令を使わず 1 ビット厳密一致）。
    #[inline]
    fn div_half_even(self, n: u64) -> u64 {
        let (mut q, r) = if self.m == 0 {
            (n >> self.shift, n & (self.d - 1))
        } else {
            let q_est = ((u128::from(n) * u128::from(self.m)) >> self.shift) as u64;
            let r0 = n - q_est * self.d;
            if r0 >= self.d {
                (q_est + 1, r0 - self.d)
            } else {
                (q_est, r0)
            }
        };
        let hi = self.d - r;
        if r > hi || (r == hi && (q & 1) != 0) {
            q += 1;
        }
        q
    }
}

/// 1 ビット厳密な 64 ビット床整数平方根（ハードウェア `fsqrt`＋整数厳密検証ガードで `u64::isqrt` と全値完全一致）。
#[inline]
fn fast_isqrt_u64(d2: u64) -> u64 {
    let mut d = ((d2 as f64).sqrt() as u64).min(u64::from(u32::MAX));
    while d * d > d2 {
        d -= 1;
    }
    while d < u64::from(u32::MAX) && (d + 1) * (d + 1) <= d2 {
        d += 1;
    }
    d
}

/// キャンバス整数座標 `(x, y)` の画素中心におけるグラデーション位置 $t \in [0, 65535]$ を返す（凍結基準式）。
pub fn gradient_t(kind: GradientKind, start: IPoint, end: IPoint, x: i64, y: i64) -> u16 {
    let cx = i128::from(x) * 256 + 128;
    let cy = i128::from(y) * 256 + 128;
    let dx = i128::from(end.x) - i128::from(start.x);
    let dy = i128::from(end.y) - i128::from(start.y);
    let px = cx - i128::from(start.x);
    let py = cy - i128::from(start.y);

    match kind {
        GradientKind::Linear => {
            let ux = dx.unsigned_abs();
            let uy = dy.unsigned_abs();
            let len_sq = ux * ux + uy * uy;
            if len_sq == 0 {
                return 0;
            }
            let dot = px * dx + py * dy;
            if dot <= 0 {
                return 0;
            }
            let dot_u = dot as u128;
            if dot_u >= len_sq {
                return 65_535;
            }
            div_round_half_even_u128(dot_u * 65_535, len_sq) as u16
        }
        GradientKind::Radial => {
            let ux = dx.unsigned_abs();
            let uy = dy.unsigned_abs();
            let r = (ux * ux + uy * uy).isqrt();
            if r == 0 {
                return 65_535;
            }
            let p_ux = px.unsigned_abs();
            let p_uy = py.unsigned_abs();
            let d = (p_ux * p_ux + p_uy * p_uy).isqrt();
            if d >= r {
                return 65_535;
            }
            div_round_half_even_u128(d * 65_535, r) as u16
        }
        GradientKind::Angular => {
            if (dx == 0 && dy == 0) || (px == 0 && py == 0) {
                return 0;
            }
            let a0 = crate::math::atan2_approx(dy as f64, dx as f64);
            angular_t_with_a0(px, py, a0)
        }
    }
}

/// 事前計算済み基準角 `a0` から角度グラデーション位置 $t \in [0, 65535]$ を返す（純 IEEE-754 四則 `atan2_approx`）。
#[inline]
fn angular_t_with_a0(px: i128, py: i128, a0: f64) -> u16 {
    if px == 0 && py == 0 {
        return 0;
    }
    angular_t_nonzero_f64(py as f64, px as f64, a0)
}

/// ラジアン `[0, 2π)` から `0..=65535` への凍結換算定数（`65_535 / 2π`、TS `src/lib/paint.ts` と 1 ビット共通）。
const RAD_TO_U16: f64 = 65_535.0 / std::f64::consts::TAU;

/// 非ゼロ `(px, py)` と事前計算済み基準角 `a0` から角度グラデーション位置 $t \in [0, 65535]$ を返す。
#[inline(always)]
fn angular_t_nonzero_f64(py: f64, px: f64, a0: f64) -> u16 {
    let a = crate::math::atan2_approx_finite(py, px);
    let d0 = a - a0;
    let d1 = if d0 < 0.0 {
        d0 + std::f64::consts::TAU
    } else {
        d0
    };
    let delta = if d1 >= std::f64::consts::TAU { 0.0 } else { d1 };
    (delta * RAD_TO_U16).round_ties_even() as u16
}

/// 角度グラデーション 1 行ぶん（非ゼロ `py`）の `t` 配列を純 IEEE-754 四則 SIMD で算出する。
///
/// 巨大な `render_tile` から独立させることで LLVM の 4 倍展開 NEON ベクトル化を確実に引き出す。
#[inline(never)]
fn compute_angular_row_nonzero(ts: &mut [u16], py_f: f64, px_start_f: f64, a0: f64) {
    for (rx, slot) in ts.iter_mut().enumerate() {
        let px_f = px_start_f + (rx as f64) * 256.0;
        *slot = angular_t_nonzero_f64(py_f, px_f, a0);
    }
}

/// 8 ビット RGBA ストップ色を 16 ビット（`0..=65535`）へ展開し、`a == 0` なら `[0, 0, 0, 0]` へ正規化する。
#[inline]
fn expand_stop_color(c: [u8; 4]) -> [u16; 4] {
    if c[3] == 0 {
        return [0, 0, 0, 0];
    }
    [
        u16::from(c[0]) * 257,
        u16::from(c[1]) * 257,
        u16::from(c[2]) * 257,
        u16::from(c[3]) * 257,
    ]
}

/// 多点ストップを位置 $t \in [0, 65535]$ で 16 ビット乗算済み線形補間し、ストレート RGBA16（`a16 == 0 => [0, 0, 0, 0]`）を返す。
pub fn sample_stops_16(stops: &[GradientStop], t: u16) -> [u16; 4] {
    if stops.is_empty() {
        return [0, 0, 0, 0];
    }
    if t <= stops[0].pos {
        return expand_stop_color(stops[0].color);
    }
    let last = stops.len() - 1;
    if t >= stops[last].pos {
        return expand_stop_color(stops[last].color);
    }
    // upper_bound：stops[i].pos > t となる最初の添字 i（1 <= i <= last、必ず span > 0）
    let i = stops.partition_point(|s| s.pos <= t);
    let s0 = stops[i - 1];
    let s1 = stops[i];
    let span = u64::from(s1.pos) - u64::from(s0.pos);
    let w1 = u64::from(t) - u64::from(s0.pos);
    if w1 == 0 {
        return expand_stop_color(s0.color);
    }
    let w0 = span - w1;
    let a0 = u64::from(s0.color[3]) * 257;
    let a1 = u64::from(s1.color[3]) * 257;
    let a_sum = a0 * w0 + a1 * w1;
    let a16 = round_div(a_sum, span);
    if a16 == 0 {
        return [0, 0, 0, 0];
    }
    let r0 = u64::from(s0.color[0]) * 257;
    let g0 = u64::from(s0.color[1]) * 257;
    let b0 = u64::from(s0.color[2]) * 257;
    let r1 = u64::from(s1.color[0]) * 257;
    let g1 = u64::from(s1.color[1]) * 257;
    let b1 = u64::from(s1.color[2]) * 257;
    let r16 = round_div(r0 * a0 * w0 + r1 * a1 * w1, a_sum);
    let g16 = round_div(g0 * a0 * w0 + g1 * a1 * w1, a_sum);
    let b16 = round_div(b0 * a0 * w0 + b1 * a1 * w1, a_sum);
    [r16 as u16, g16 as u16, b16 as u16, a16 as u16]
}

/// 16 ビット値 `v16` を 8 ビット値へ量子化する（`dither == true` 時は凍結 64×64 ブルーノイズ無偏 RPDF）。
#[inline]
pub fn dither_16_to_8(v16: u16, x: i64, y: i64, dither: bool) -> u8 {
    if dither {
        let b = u64::from(BLUE_NOISE_64[(y as usize) & 63][(x as usize) & 63]);
        ((u64::from(v16) + b + 1) / 257) as u8
    } else {
        ((u64::from(v16) + 128) / 257) as u8
    }
}

/// グラデーションの引数・画素形式の検証（推論時に呼ぶ）。
pub fn check_gradient(
    fmt: PixelFormat,
    start: IPoint,
    end: IPoint,
    stops: &[GradientStop],
    opacity: u8,
) -> Result<(), String> {
    if fmt == PixelFormat::Indexed8 {
        return Err("パレットの画像（Indexed8）ではグラデーションを使えません".into());
    }
    if !fixed_coord_ok(start.x) || !fixed_coord_ok(start.y) {
        return Err("グラデーションの始点座標が範囲外です".into());
    }
    if !fixed_coord_ok(end.x) || !fixed_coord_ok(end.y) {
        return Err("グラデーションの終点座標が範囲外です".into());
    }
    if !(MIN_GRADIENT_STOPS..=MAX_GRADIENT_STOPS).contains(&stops.len()) {
        return Err(format!(
            "グラデーションの色ストップは {MIN_GRADIENT_STOPS}〜{MAX_GRADIENT_STOPS} 個で指定してください"
        ));
    }
    if stops.windows(2).any(|w| w[0].pos > w[1].pos) {
        return Err("グラデーションの色ストップは位置の昇順（非減少）で並べてください".into());
    }
    if opacity == 0 || opacity > 100 {
        return Err("不透明度は 1〜100 の範囲で指定してください".into());
    }
    if matches!(
        fmt,
        PixelFormat::Gray8 | PixelFormat::Gray16 | PixelFormat::GrayA8 | PixelFormat::GrayA16
    ) {
        for (i, s) in stops.iter().enumerate() {
            if s.color[0] != s.color[1] || s.color[1] != s.color[2] {
                return Err(format!(
                    "グレーの画像ではストップ {i} の R・G・B を同じ値にしてください"
                ));
            }
        }
    }
    Ok(())
}

/// グラデーション 1 回の手間見積もり（フレーム全体の画素数、`MAX_PAINT_WORK` で検査）。
pub fn gradient_work(w: u64, h: u64) -> u64 {
    w.saturating_mul(h).max(1)
}

/// ストップ LUT（65,536 × `[u16; 4]` = 512 KiB）を構築する最小画素数しきい値（`512 × 512`）。
const LUT_MIN_PIXELS: u64 = 262_144;
/// ストップ LUT の確保バイト数（`65,536 × 8` = 512 KiB）。
const LUT_BYTES: u64 = 65_536 * 8;

/// グラデーション 1 回の作業領域見積もり（`update_tiles` のタイル管理配列＋大画像時の 512 KiB ストップ LUT）。
pub fn gradient_work_bytes(w: u64, h: u64) -> u64 {
    let tile_meta = w
        .div_ceil(256)
        .saturating_mul(h.div_ceil(256))
        .saturating_mul(64);
    let lut = if w.saturating_mul(h) >= LUT_MIN_PIXELS {
        LUT_BYTES
    } else {
        0
    };
    tile_meta.saturating_add(lut)
}

/// スタック常駐の事前展開ストップ配列（最大 32 ストップ、ヒープ確保なし）。
#[derive(Clone, Copy)]
struct PreparedStops {
    len: usize,
    pos: [u16; MAX_GRADIENT_STOPS],
    rgba16: [[u64; 4]; MAX_GRADIENT_STOPS],
    premul: [[u64; 3]; MAX_GRADIENT_STOPS],
    end_norm: [[u16; 4]; MAX_GRADIENT_STOPS],
    all_transparent: bool,
    all_opaque: bool,
}

impl PreparedStops {
    fn new(stops: &[GradientStop]) -> Self {
        let len = stops.len().min(MAX_GRADIENT_STOPS);
        let mut pos = [0u16; MAX_GRADIENT_STOPS];
        let mut rgba16 = [[0u64; 4]; MAX_GRADIENT_STOPS];
        let mut premul = [[0u64; 3]; MAX_GRADIENT_STOPS];
        let mut end_norm = [[0u16; 4]; MAX_GRADIENT_STOPS];
        let mut all_transparent = true;
        let mut all_opaque = len > 0;
        for (i, s) in stops.iter().take(len).enumerate() {
            pos[i] = s.pos;
            let r = u64::from(s.color[0]) * 257;
            let g = u64::from(s.color[1]) * 257;
            let b = u64::from(s.color[2]) * 257;
            let a = u64::from(s.color[3]) * 257;
            if a != 0 {
                all_transparent = false;
            }
            if s.color[3] != 255 {
                all_opaque = false;
            }
            rgba16[i] = [r, g, b, a];
            premul[i] = [r * a, g * a, b * a];
            end_norm[i] = expand_stop_color(s.color);
        }
        Self {
            len,
            pos,
            rgba16,
            premul,
            end_norm,
            all_transparent,
            all_opaque,
        }
    }

    /// 65,536 要素の 16 ビット RGBA LUT を 1 度だけ構築する（大画像用・失敗可能な確保）。
    fn build_lut(&self) -> Result<Vec<[u16; 4]>, EngineError> {
        let mut lut = Vec::new();
        lut.try_reserve_exact(65_536)
            .map_err(|_| EngineError::Limit("グラデーションの作業領域を確保できません".into()))?;
        for t in 0..=65_535u16 {
            lut.push(self.eval(t));
        }
        Ok(lut)
    }

    /// `sample_stops_16` と 1 ビット完全一致の高速評価。
    #[inline]
    fn eval(&self, t: u16) -> [u16; 4] {
        if self.len == 0 {
            return [0, 0, 0, 0];
        }
        if t <= self.pos[0] {
            return self.end_norm[0];
        }
        let last = self.len - 1;
        if t >= self.pos[last] {
            return self.end_norm[last];
        }
        let i = if self.len == 2 {
            1
        } else {
            self.pos[..self.len].partition_point(|&p| p <= t)
        };
        let p0 = u64::from(self.pos[i - 1]);
        let p1 = u64::from(self.pos[i]);
        let span = p1 - p0;
        let w1 = u64::from(t) - p0;
        if w1 == 0 {
            return self.end_norm[i - 1];
        }
        let w0 = span - w1;
        let c0 = self.rgba16[i - 1];
        let c1 = self.rgba16[i];
        let a0 = c0[3];
        let a1 = c1[3];
        if a0 == a1 {
            if a0 == 0 {
                return [0, 0, 0, 0];
            }
            return [
                round_div(c0[0] * w0 + c1[0] * w1, span) as u16,
                round_div(c0[1] * w0 + c1[1] * w1, span) as u16,
                round_div(c0[2] * w0 + c1[2] * w1, span) as u16,
                a0 as u16,
            ];
        }
        let a_sum = a0 * w0 + a1 * w1;
        let a16 = round_div(a_sum, span);
        if a16 == 0 {
            return [0, 0, 0, 0];
        }
        let pm0 = self.premul[i - 1];
        let pm1 = self.premul[i];
        [
            round_div(pm0[0] * w0 + pm1[0] * w1, a_sum) as u16,
            round_div(pm0[1] * w0 + pm1[1] * w1, a_sum) as u16,
            round_div(pm0[2] * w0 + pm1[2] * w1, a_sum) as u16,
            a16 as u16,
        ]
    }
}

/// 事前計算済みグラデーション幾何パラメータ。
#[derive(Clone, Copy)]
struct PreparedGeom {
    kind: GradientKind,
    start_x: i128,
    start_y: i128,
    dx: i128,
    dy: i128,
    len_sq: u128,
    radius: u128,
    a0: f64,
    degenerate: bool,
}

/// `u64` 高速線形除算が安全に使える最大 `len_sq`（`dot * 65535 <= u64::MAX` を保証）。
const MAX_FAST_U64_DEN: u128 = (u64::MAX as u128) / 65_535;
/// `u64` 高速円形距離 `px^2 + py^2 <= u64::MAX` が安全に使える `|px|, |py|` 上限（`2 * (2^31)^2 = 2^63 < u64::MAX`）。
const MAX_FAST_RADIAL_COORD: i128 = 1i128 << 31;
/// `f64` ベクトル化円形パスで `px^2 + py^2 <= 2^51 < 2^52` が全画素無誤差・無補正 `fsqrt` で成立する `|px|, |py|` 上限（`2^25` = 131,072 px）。
const MAX_SIMD_RADIAL_COORD: i128 = 1i128 << 25;
/// `d2 < r^2 <= 2^52` のとき `(d2 as f64).sqrt() as u64 == d2.isqrt()` が補正ループ 0 回で 1 ビット厳密一致する半径上限（`2^26` = 262,144 px）。
const MAX_EXACT_FSQRT_RADIUS: u64 = 1u64 << 26;
/// `f64` ベクトル化角度パスで `px_start_f + rx * 256.0` が `i128 as f64` と 1 ビット厳密一致し `|px|, |py| <= 1e150` を保証する上限。
const MAX_FAST_ANGULAR_COORD: i128 = 1i128 << 44;

impl PreparedGeom {
    fn new(kind: GradientKind, start: IPoint, end: IPoint) -> Self {
        let start_x = i128::from(start.x);
        let start_y = i128::from(start.y);
        let dx = i128::from(end.x) - start_x;
        let dy = i128::from(end.y) - start_y;
        let ux = dx.unsigned_abs();
        let uy = dy.unsigned_abs();
        let len_sq = ux * ux + uy * uy;
        let radius = if kind == GradientKind::Radial {
            len_sq.isqrt()
        } else {
            0
        };
        let degenerate = match kind {
            GradientKind::Linear => len_sq == 0,
            GradientKind::Radial => radius == 0,
            GradientKind::Angular => dx == 0 && dy == 0,
        };
        let a0 = if kind == GradientKind::Angular && !degenerate {
            crate::math::atan2_approx(dy as f64, dx as f64)
        } else {
            0.0
        };
        Self {
            kind,
            start_x,
            start_y,
            dx,
            dy,
            len_sq,
            radius,
            a0,
            degenerate,
        }
    }

    /// タイル全体が単一の固定 $t$ に縮退していれば `Some(t)` を返す（退化ケース・線形 4 隅凸性・円形の外周定数タイル）。
    fn constant_tile_t(&self, x0: i64, y0: i64, w: u32, h: u32) -> Option<u16> {
        if self.degenerate {
            return Some(match self.kind {
                GradientKind::Linear | GradientKind::Angular => 0,
                GradientKind::Radial => 65_535,
            });
        }
        if w == 0 || h == 0 {
            return None;
        }
        let x1 = x0 + i64::from(w - 1);
        let y1 = y0 + i64::from(h - 1);
        match self.kind {
            GradientKind::Linear => {
                let dot_at = |x: i64, y: i64| -> i128 {
                    let px = i128::from(x) * 256 + 128 - self.start_x;
                    let py = i128::from(y) * 256 + 128 - self.start_y;
                    px * self.dx + py * self.dy
                };
                let d00 = dot_at(x0, y0);
                let d10 = dot_at(x1, y0);
                let d01 = dot_at(x0, y1);
                let d11 = dot_at(x1, y1);
                let d_min = d00.min(d10).min(d01).min(d11);
                let d_max = d00.max(d10).max(d01).max(d11);
                if d_max <= 0 {
                    Some(0)
                } else if d_min >= 0 && (d_min as u128) >= self.len_sq {
                    Some(65_535)
                } else {
                    None
                }
            }
            GradientKind::Radial => {
                let cx0 = i128::from(x0) * 256 + 128;
                let cx1 = i128::from(x1) * 256 + 128;
                let cy0 = i128::from(y0) * 256 + 128;
                let cy1 = i128::from(y1) * 256 + 128;
                let near_dx = if self.start_x < cx0 {
                    (cx0 - self.start_x) as u128
                } else if self.start_x > cx1 {
                    (self.start_x - cx1) as u128
                } else {
                    0
                };
                let near_dy = if self.start_y < cy0 {
                    (cy0 - self.start_y) as u128
                } else if self.start_y > cy1 {
                    (self.start_y - cy1) as u128
                } else {
                    0
                };
                if near_dx * near_dx + near_dy * near_dy >= self.radius * self.radius {
                    Some(65_535)
                } else {
                    None
                }
            }
            GradientKind::Angular => None,
        }
    }

    /// タイル内で `i64`/`u64` 高速線形パスが 1 ビット完全一致で成立するか判定する。
    fn linear_tile_fits_i64(&self, x0: i64, y0: i64, w: u32, h: u32) -> bool {
        if self.kind != GradientKind::Linear
            || self.degenerate
            || self.len_sq > MAX_FAST_U64_DEN
            || w == 0
            || h == 0
        {
            return false;
        }
        if i64::try_from(self.dx * 256).is_err() {
            return false;
        }
        let x1 = x0 + i64::from(w - 1);
        let y1 = y0 + i64::from(h - 1);
        let fits = |x: i64, y: i64| -> bool {
            let px = i128::from(x) * 256 + 128 - self.start_x;
            let py = i128::from(y) * 256 + 128 - self.start_y;
            let dot = px * self.dx + py * self.dy;
            // ループ末尾の最後の `dot += step_x` まで含めて `i64` に収まること
            i64::try_from(dot).is_ok() && i64::try_from(dot + self.dx * 256).is_ok()
        };
        fits(x0, y0) && fits(x1, y0) && fits(x0, y1) && fits(x1, y1)
    }

    /// タイル内で `u64` 高速円形パスが 1 ビット完全一致で成立するか判定する。
    fn radial_tile_fits_u64(&self, x0: i64, y0: i64, w: u32, h: u32) -> bool {
        if self.kind != GradientKind::Radial
            || self.degenerate
            || self.radius > MAX_FAST_U64_DEN
            || w == 0
            || h == 0
        {
            return false;
        }
        let x1 = x0 + i64::from(w - 1);
        let y1 = y0 + i64::from(h - 1);
        let px0 = i128::from(x0) * 256 + 128 - self.start_x;
        let px1 = i128::from(x1) * 256 + 128 - self.start_x;
        let py0 = i128::from(y0) * 256 + 128 - self.start_y;
        let py1 = i128::from(y1) * 256 + 128 - self.start_y;
        px0.abs() <= MAX_FAST_RADIAL_COORD
            && px1.abs() <= MAX_FAST_RADIAL_COORD
            && py0.abs() <= MAX_FAST_RADIAL_COORD
            && py1.abs() <= MAX_FAST_RADIAL_COORD
    }

    /// タイル全画素で `px^2 + py^2 <= 2^51 < 2^52`（純 `f64` NEON `fsqrt` が 1 ビット完全一致）か判定する。
    fn radial_tile_fits_simd_f64(&self, x0: i64, y0: i64, w: u32, h: u32) -> bool {
        let x1 = x0 + i64::from(w - 1);
        let y1 = y0 + i64::from(h - 1);
        let px0 = i128::from(x0) * 256 + 128 - self.start_x;
        let px1 = i128::from(x1) * 256 + 128 - self.start_x;
        let py0 = i128::from(y0) * 256 + 128 - self.start_y;
        let py1 = i128::from(y1) * 256 + 128 - self.start_y;
        self.radius <= u128::from(MAX_EXACT_FSQRT_RADIUS)
            && px0.abs() <= MAX_SIMD_RADIAL_COORD
            && px1.abs() <= MAX_SIMD_RADIAL_COORD
            && py0.abs() <= MAX_SIMD_RADIAL_COORD
            && py1.abs() <= MAX_SIMD_RADIAL_COORD
    }

    /// タイル全画素で `px_start_f + rx * 256.0` が `i128 as f64` と 1 ビット一致するか判定する。
    fn angular_tile_fits_fast_f64(&self, x0: i64, y0: i64, w: u32, h: u32) -> bool {
        if self.kind != GradientKind::Angular || self.degenerate || w == 0 || h == 0 {
            return false;
        }
        let x1 = x0 + i64::from(w - 1);
        let y1 = y0 + i64::from(h - 1);
        let px0 = i128::from(x0) * 256 + 128 - self.start_x;
        let px1 = i128::from(x1) * 256 + 128 - self.start_x;
        let py0 = i128::from(y0) * 256 + 128 - self.start_y;
        let py1 = i128::from(y1) * 256 + 128 - self.start_y;
        px0.abs() <= MAX_FAST_ANGULAR_COORD
            && px1.abs() <= MAX_FAST_ANGULAR_COORD
            && py0.abs() <= MAX_FAST_ANGULAR_COORD
            && py1.abs() <= MAX_FAST_ANGULAR_COORD
    }
}

/// 1 画素の RGBA16 ストップ評価値を対象形式へディザ・不透明度・15 合成モードで書き込む。
#[inline]
#[allow(clippy::too_many_arguments)]
fn write_pixel(
    fmt: PixelFormat,
    dst: &mut [u8],
    rgba16: [u16; 4],
    o16: u64,
    opacity: u8,
    blend: SoftBlendMode,
    dither: bool,
    bn: u8,
) {
    let a_eff_16 = if opacity == 100 {
        u64::from(rgba16[3])
    } else {
        (u64::from(rgba16[3]) * o16 + 32_767) / 65_535
    };
    if a_eff_16 == 0 {
        return;
    }

    match fmt {
        PixelFormat::Rgba8 => {
            let a8 = (a_eff_16 + 128) / 257;
            if a8 == 0 {
                return;
            }
            let (r8, g8, b8) = quantize_rgb8(rgba16, dither, bn);
            if blend == SoftBlendMode::Normal && a8 == 255 {
                dst[0] = r8 as u8;
                dst[1] = g8 as u8;
                dst[2] = b8 as u8;
                dst[3] = 255;
            } else {
                let out = composite_over_int(
                    blend,
                    [
                        u32::from(dst[0]),
                        u32::from(dst[1]),
                        u32::from(dst[2]),
                        u32::from(dst[3]),
                    ],
                    [r8, g8, b8],
                    a8,
                    255,
                );
                dst[0] = out[0] as u8;
                dst[1] = out[1] as u8;
                dst[2] = out[2] as u8;
                dst[3] = out[3] as u8;
            }
        }
        PixelFormat::Rgb8 => {
            let a8 = (a_eff_16 + 128) / 257;
            if a8 == 0 {
                return;
            }
            let (r8, g8, b8) = quantize_rgb8(rgba16, dither, bn);
            if blend == SoftBlendMode::Normal && a8 == 255 {
                dst[0] = r8 as u8;
                dst[1] = g8 as u8;
                dst[2] = b8 as u8;
            } else {
                let out = composite_over_int(
                    blend,
                    [u32::from(dst[0]), u32::from(dst[1]), u32::from(dst[2]), 255],
                    [r8, g8, b8],
                    a8,
                    255,
                );
                dst[0] = out[0] as u8;
                dst[1] = out[1] as u8;
                dst[2] = out[2] as u8;
            }
        }
        PixelFormat::GrayA8 => {
            let a8 = (a_eff_16 + 128) / 257;
            if a8 == 0 {
                return;
            }
            let g8 = quantize_gray8(rgba16[0], dither, bn);
            if blend == SoftBlendMode::Normal && a8 == 255 {
                dst[0] = g8 as u8;
                dst[1] = 255;
            } else {
                let out = composite_over_gray_int(
                    blend,
                    u32::from(dst[0]),
                    u32::from(dst[1]),
                    g8,
                    a8,
                    255,
                );
                dst[0] = out[0] as u8;
                dst[1] = out[1] as u8;
            }
        }
        PixelFormat::Gray8 => {
            let a8 = (a_eff_16 + 128) / 257;
            if a8 == 0 {
                return;
            }
            let g8 = quantize_gray8(rgba16[0], dither, bn);
            if blend == SoftBlendMode::Normal && a8 == 255 {
                dst[0] = g8 as u8;
            } else {
                let out = composite_over_gray_int(blend, u32::from(dst[0]), 255, g8, a8, 255);
                dst[0] = out[0] as u8;
            }
        }
        PixelFormat::Rgba16 => {
            let s = [
                u32::from(rgba16[0]),
                u32::from(rgba16[1]),
                u32::from(rgba16[2]),
            ];
            let out = if blend == SoftBlendMode::Normal && a_eff_16 == 65_535 {
                [s[0], s[1], s[2], 65_535]
            } else {
                let b = [
                    u32::from(u16::from_le_bytes([dst[0], dst[1]])),
                    u32::from(u16::from_le_bytes([dst[2], dst[3]])),
                    u32::from(u16::from_le_bytes([dst[4], dst[5]])),
                    u32::from(u16::from_le_bytes([dst[6], dst[7]])),
                ];
                composite_over_int(blend, b, s, a_eff_16, 65_535)
            };
            dst[0..2].copy_from_slice(&(out[0] as u16).to_le_bytes());
            dst[2..4].copy_from_slice(&(out[1] as u16).to_le_bytes());
            dst[4..6].copy_from_slice(&(out[2] as u16).to_le_bytes());
            dst[6..8].copy_from_slice(&(out[3] as u16).to_le_bytes());
        }
        PixelFormat::Rgb16 => {
            let s = [
                u32::from(rgba16[0]),
                u32::from(rgba16[1]),
                u32::from(rgba16[2]),
            ];
            let out = if blend == SoftBlendMode::Normal && a_eff_16 == 65_535 {
                [s[0], s[1], s[2], 65_535]
            } else {
                let b = [
                    u32::from(u16::from_le_bytes([dst[0], dst[1]])),
                    u32::from(u16::from_le_bytes([dst[2], dst[3]])),
                    u32::from(u16::from_le_bytes([dst[4], dst[5]])),
                    65_535,
                ];
                composite_over_int(blend, b, s, a_eff_16, 65_535)
            };
            dst[0..2].copy_from_slice(&(out[0] as u16).to_le_bytes());
            dst[2..4].copy_from_slice(&(out[1] as u16).to_le_bytes());
            dst[4..6].copy_from_slice(&(out[2] as u16).to_le_bytes());
        }
        PixelFormat::GrayA16 => {
            let s = u32::from(rgba16[0]);
            let out = if blend == SoftBlendMode::Normal && a_eff_16 == 65_535 {
                [s, 65_535]
            } else {
                let bg = u32::from(u16::from_le_bytes([dst[0], dst[1]]));
                let ba = u32::from(u16::from_le_bytes([dst[2], dst[3]]));
                composite_over_gray_int(blend, bg, ba, s, a_eff_16, 65_535)
            };
            dst[0..2].copy_from_slice(&(out[0] as u16).to_le_bytes());
            dst[2..4].copy_from_slice(&(out[1] as u16).to_le_bytes());
        }
        PixelFormat::Gray16 => {
            let s = u32::from(rgba16[0]);
            let out = if blend == SoftBlendMode::Normal && a_eff_16 == 65_535 {
                s
            } else {
                let bg = u32::from(u16::from_le_bytes([dst[0], dst[1]]));
                composite_over_gray_int(blend, bg, 65_535, s, a_eff_16, 65_535)[0]
            };
            dst[0..2].copy_from_slice(&(out as u16).to_le_bytes());
        }
        PixelFormat::Indexed8 => {}
    }
}

#[inline]
fn quantize_rgb8(rgba16: [u16; 4], dither: bool, bn: u8) -> (u32, u32, u32) {
    let bias = if dither { u64::from(bn) + 1 } else { 128 };
    (
        ((u64::from(rgba16[0]) + bias) / 257) as u32,
        ((u64::from(rgba16[1]) + bias) / 257) as u32,
        ((u64::from(rgba16[2]) + bias) / 257) as u32,
    )
}

#[inline]
fn quantize_gray8(v16: u16, dither: bool, bn: u8) -> u32 {
    let bias = if dither { u64::from(bn) + 1 } else { 128 };
    ((u64::from(v16) + bias) / 257) as u32
}

/// ストップ色評価の参照口（小画像は直接評価、大画像は境界検査なしの 512 KiB 固定長 LUT）。
#[derive(Clone, Copy)]
enum StopLookup<'a> {
    Direct(&'a PreparedStops),
    Lut(&'a [[u16; 4]; 65_536]),
}

impl StopLookup<'_> {
    #[inline]
    fn get(self, t: u16) -> [u16; 4] {
        match self {
            Self::Direct(prep) => prep.eval(t),
            Self::Lut(lut) => lut[usize::from(t)],
        }
    }
}

/// 算出済み `t` 行（最大 256 画素）を不透明・通常・RGBA8 へ一括書き出しする（境界検査なし LUT 経路）。
#[inline]
fn write_opaque_rgba8_row(
    row: &mut [u8],
    ts: &[u16],
    stops: StopLookup<'_>,
    bn_row: &[u8; 64],
    x0_u: usize,
    dither: bool,
) {
    match stops {
        StopLookup::Lut(lut) => {
            if dither {
                for (rx, (&t, dst)) in ts
                    .iter()
                    .zip(row.as_chunks_mut::<4>().0.iter_mut())
                    .enumerate()
                {
                    let c = lut[usize::from(t)];
                    let bias = u32::from(bn_row[x0_u.wrapping_add(rx) & 63]) + 1;
                    dst[0] = ((u32::from(c[0]) + bias) / 257) as u8;
                    dst[1] = ((u32::from(c[1]) + bias) / 257) as u8;
                    dst[2] = ((u32::from(c[2]) + bias) / 257) as u8;
                    dst[3] = 255;
                }
            } else {
                for (&t, dst) in ts.iter().zip(row.as_chunks_mut::<4>().0.iter_mut()) {
                    let c = lut[usize::from(t)];
                    dst[0] = ((u32::from(c[0]) + 128) / 257) as u8;
                    dst[1] = ((u32::from(c[1]) + 128) / 257) as u8;
                    dst[2] = ((u32::from(c[2]) + 128) / 257) as u8;
                    dst[3] = 255;
                }
            }
        }
        StopLookup::Direct(prep) => {
            if dither {
                for (rx, (&t, dst)) in ts
                    .iter()
                    .zip(row.as_chunks_mut::<4>().0.iter_mut())
                    .enumerate()
                {
                    let c = prep.eval(t);
                    let bias = u32::from(bn_row[x0_u.wrapping_add(rx) & 63]) + 1;
                    dst[0] = ((u32::from(c[0]) + bias) / 257) as u8;
                    dst[1] = ((u32::from(c[1]) + bias) / 257) as u8;
                    dst[2] = ((u32::from(c[2]) + bias) / 257) as u8;
                    dst[3] = 255;
                }
            } else {
                for (&t, dst) in ts.iter().zip(row.as_chunks_mut::<4>().0.iter_mut()) {
                    let c = prep.eval(t);
                    dst[0] = ((u32::from(c[0]) + 128) / 257) as u8;
                    dst[1] = ((u32::from(c[1]) + 128) / 257) as u8;
                    dst[2] = ((u32::from(c[2]) + 128) / 257) as u8;
                    dst[3] = 255;
                }
            }
        }
    }
}

/// 1 タイルへグラデーションを描画する（`Raster::update_tiles` からタイル並列で呼ばれる）。
#[allow(clippy::too_many_arguments)]
fn render_tile(
    fmt: PixelFormat,
    bpp: usize,
    offset: IPoint,
    rect: IRect,
    buf: &mut [u8],
    geom: &PreparedGeom,
    stops: StopLookup<'_>,
    all_opaque: bool,
    o16: u64,
    opacity: u8,
    blend: SoftBlendMode,
    dither: bool,
) {
    let x0 = offset.x + rect.x;
    let y0 = offset.y + rect.y;
    let w = rect.w as usize;
    let h = rect.h as usize;

    let opaque_normal_rgba8 =
        fmt == PixelFormat::Rgba8 && all_opaque && opacity == 100 && blend == SoftBlendMode::Normal;

    // 1. タイル全体が定数 t（退化ケース・線形の範囲外クランプ・円形の外周定数タイル）
    if let Some(t) = geom.constant_tile_t(x0, y0, rect.w, rect.h) {
        let rgba16 = stops.get(t);
        if rgba16[3] == 0 {
            return;
        }
        if opaque_normal_rgba8
            && (!dither
                || (rgba16[0].is_multiple_of(257)
                    && rgba16[1].is_multiple_of(257)
                    && rgba16[2].is_multiple_of(257)))
        {
            // フラット 8bit 値（257 の倍数）または非ディザ時は全画素同一色（斑点 0%）
            let px4 = [
                ((u32::from(rgba16[0]) + 128) / 257) as u8,
                ((u32::from(rgba16[1]) + 128) / 257) as u8,
                ((u32::from(rgba16[2]) + 128) / 257) as u8,
                255,
            ];
            for dst in buf.as_chunks_mut::<4>().0 {
                *dst = px4;
            }
            return;
        }
        for ry in 0..h {
            let y = y0 + ry as i64;
            let bn_row = &BLUE_NOISE_64[(y as usize) & 63];
            let row = &mut buf[ry * w * bpp..(ry + 1) * w * bpp];
            for rx in 0..w {
                let x = x0 + rx as i64;
                let bn = bn_row[(x as usize) & 63];
                write_pixel(
                    fmt,
                    &mut row[rx * bpp..(rx + 1) * bpp],
                    rgba16,
                    o16,
                    opacity,
                    blend,
                    dither,
                    bn,
                );
            }
        }
        return;
    }

    // 2. 線形高速パス（i64 増分 + 1 ビット厳密逆数乗算 FastDivU64）
    if geom.linear_tile_fits_i64(x0, y0, rect.w, rect.h) {
        let len_sq_u64 = geom.len_sq as u64;
        let fdiv = FastDivU64::new(len_sq_u64);
        let step_x = (geom.dx * 256) as i64;
        if opaque_normal_rgba8 {
            let x0_u = x0 as usize;
            for ry in 0..h {
                let y = y0 + ry as i64;
                let bn_row = &BLUE_NOISE_64[(y as usize) & 63];
                let py = i128::from(y) * 256 + 128 - geom.start_y;
                let px0 = i128::from(x0) * 256 + 128 - geom.start_x;
                let mut dot = (px0 * geom.dx + py * geom.dy) as i64;
                let row = &mut buf[ry * w * 4..(ry + 1) * w * 4];
                if dither {
                    for (rx, dst) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let t = if dot <= 0 {
                            0
                        } else {
                            let dot_u = dot as u64;
                            if dot_u >= len_sq_u64 {
                                65_535
                            } else {
                                fdiv.div_half_even(dot_u * 65_535) as u16
                            }
                        };
                        let c = stops.get(t);
                        let bias = u32::from(bn_row[x0_u.wrapping_add(rx) & 63]) + 1;
                        dst[0] = ((u32::from(c[0]) + bias) / 257) as u8;
                        dst[1] = ((u32::from(c[1]) + bias) / 257) as u8;
                        dst[2] = ((u32::from(c[2]) + bias) / 257) as u8;
                        dst[3] = 255;
                        dot = dot.wrapping_add(step_x);
                    }
                } else {
                    for dst in row.as_chunks_mut::<4>().0 {
                        let t = if dot <= 0 {
                            0
                        } else {
                            let dot_u = dot as u64;
                            if dot_u >= len_sq_u64 {
                                65_535
                            } else {
                                fdiv.div_half_even(dot_u * 65_535) as u16
                            }
                        };
                        let c = stops.get(t);
                        dst[0] = ((u32::from(c[0]) + 128) / 257) as u8;
                        dst[1] = ((u32::from(c[1]) + 128) / 257) as u8;
                        dst[2] = ((u32::from(c[2]) + 128) / 257) as u8;
                        dst[3] = 255;
                        dot = dot.wrapping_add(step_x);
                    }
                }
            }
            return;
        }
        for ry in 0..h {
            let y = y0 + ry as i64;
            let bn_row = &BLUE_NOISE_64[(y as usize) & 63];
            let py = i128::from(y) * 256 + 128 - geom.start_y;
            let px0 = i128::from(x0) * 256 + 128 - geom.start_x;
            let mut dot = (px0 * geom.dx + py * geom.dy) as i64;
            let row = &mut buf[ry * w * bpp..(ry + 1) * w * bpp];
            for rx in 0..w {
                let t = if dot <= 0 {
                    0
                } else {
                    let dot_u = dot as u64;
                    if dot_u >= len_sq_u64 {
                        65_535
                    } else {
                        fdiv.div_half_even(dot_u * 65_535) as u16
                    }
                };
                let x = x0 + rx as i64;
                let bn = bn_row[(x as usize) & 63];
                let rgba16 = stops.get(t);
                write_pixel(
                    fmt,
                    &mut row[rx * bpp..(rx + 1) * bpp],
                    rgba16,
                    o16,
                    opacity,
                    blend,
                    dither,
                    bn,
                );
                dot = dot.wrapping_add(step_x);
            }
        }
        return;
    }

    // 3. 円形高速パス（純 f64 ベクトル化 fsqrt 厳密経路＋FastDivU64）
    if geom.radial_tile_fits_u64(x0, y0, rect.w, rect.h) {
        let r_u64 = geom.radius as u64;
        let r_sq_u64 = r_u64.saturating_mul(r_u64);
        let exact_fsqrt = r_u64 <= MAX_EXACT_FSQRT_RADIUS;
        let fdiv = FastDivU64::new(r_u64);
        let px_start = (i128::from(x0) * 256 + 128 - geom.start_x) as i64;
        if opaque_normal_rgba8 {
            let x0_u = x0 as usize;
            if w <= 256 && geom.radial_tile_fits_simd_f64(x0, y0, rect.w, rect.h) {
                // 2 段分離（Pass 1: ループ依存なしの純 f64 NEON fsqrt+floor+fdiv+frintn → t_row、Pass 2: LUT 書き出し）
                // 数学的証明：d2 <= 2^51 < 2^52 で sqrt().floor() == d2.isqrt() 厳密一致、かつ r <= 2^26 で
                // d*65535 < 2^42 < 2^53・非タイ距離 >= 1/(2r) >= 2^-27 >> 0.5 ULP (<= 2^-38) のため
                // ((d_clamped * 65535.0) / r_f).round_ties_even() == div_round_half_even_u128(d*65535, r) が全値 1 ビット厳密一致。
                let px0_f = px_start as f64;
                let r_f = r_u64 as f64;
                let mut t_row = [0u16; 256];
                for ry in 0..h {
                    let y = y0 + ry as i64;
                    let bn_row = &BLUE_NOISE_64[(y as usize) & 63];
                    let py_abs = (i128::from(y) * 256 + 128 - geom.start_y).unsigned_abs() as u64;
                    let py_sq_f = (py_abs * py_abs) as f64;
                    for (rx, slot) in t_row[..w].iter_mut().enumerate() {
                        let px_f = px0_f + (rx as f64) * 256.0;
                        let d_f = (px_f * px_f + py_sq_f).sqrt().floor();
                        let d_clamped = if d_f >= r_f { r_f } else { d_f };
                        *slot = ((d_clamped * 65_535.0) / r_f).round_ties_even() as u16;
                    }
                    let row = &mut buf[ry * w * 4..(ry + 1) * w * 4];
                    write_opaque_rgba8_row(row, &t_row[..w], stops, bn_row, x0_u, dither);
                }
                return;
            }
            for ry in 0..h {
                let y = y0 + ry as i64;
                let bn_row = &BLUE_NOISE_64[(y as usize) & 63];
                let py_abs = (i128::from(y) * 256 + 128 - geom.start_y).unsigned_abs() as u64;
                let py_sq = py_abs * py_abs;
                let mut px = px_start;
                let row = &mut buf[ry * w * 4..(ry + 1) * w * 4];
                if exact_fsqrt {
                    if dither {
                        for (rx, dst) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                            let px_abs = px.unsigned_abs();
                            let d2 = px_abs * px_abs + py_sq;
                            let t = if d2 >= r_sq_u64 {
                                65_535
                            } else {
                                let d = (d2 as f64).sqrt() as u64;
                                fdiv.div_half_even(d * 65_535) as u16
                            };
                            let c = stops.get(t);
                            let bias = u32::from(bn_row[x0_u.wrapping_add(rx) & 63]) + 1;
                            dst[0] = ((u32::from(c[0]) + bias) / 257) as u8;
                            dst[1] = ((u32::from(c[1]) + bias) / 257) as u8;
                            dst[2] = ((u32::from(c[2]) + bias) / 257) as u8;
                            dst[3] = 255;
                            px += 256;
                        }
                    } else {
                        for dst in row.as_chunks_mut::<4>().0 {
                            let px_abs = px.unsigned_abs();
                            let d2 = px_abs * px_abs + py_sq;
                            let t = if d2 >= r_sq_u64 {
                                65_535
                            } else {
                                let d = (d2 as f64).sqrt() as u64;
                                fdiv.div_half_even(d * 65_535) as u16
                            };
                            let c = stops.get(t);
                            dst[0] = ((u32::from(c[0]) + 128) / 257) as u8;
                            dst[1] = ((u32::from(c[1]) + 128) / 257) as u8;
                            dst[2] = ((u32::from(c[2]) + 128) / 257) as u8;
                            dst[3] = 255;
                            px += 256;
                        }
                    }
                } else if dither {
                    for (rx, dst) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let px_abs = px.unsigned_abs();
                        let d2 = px_abs * px_abs + py_sq;
                        let t = if d2 >= r_sq_u64 {
                            65_535
                        } else {
                            let d = fast_isqrt_u64(d2);
                            fdiv.div_half_even(d * 65_535) as u16
                        };
                        let c = stops.get(t);
                        let bias = u32::from(bn_row[x0_u.wrapping_add(rx) & 63]) + 1;
                        dst[0] = ((u32::from(c[0]) + bias) / 257) as u8;
                        dst[1] = ((u32::from(c[1]) + bias) / 257) as u8;
                        dst[2] = ((u32::from(c[2]) + bias) / 257) as u8;
                        dst[3] = 255;
                        px += 256;
                    }
                } else {
                    for dst in row.as_chunks_mut::<4>().0 {
                        let px_abs = px.unsigned_abs();
                        let d2 = px_abs * px_abs + py_sq;
                        let t = if d2 >= r_sq_u64 {
                            65_535
                        } else {
                            let d = fast_isqrt_u64(d2);
                            fdiv.div_half_even(d * 65_535) as u16
                        };
                        let c = stops.get(t);
                        dst[0] = ((u32::from(c[0]) + 128) / 257) as u8;
                        dst[1] = ((u32::from(c[1]) + 128) / 257) as u8;
                        dst[2] = ((u32::from(c[2]) + 128) / 257) as u8;
                        dst[3] = 255;
                        px += 256;
                    }
                }
            }
            return;
        }
        for ry in 0..h {
            let y = y0 + ry as i64;
            let bn_row = &BLUE_NOISE_64[(y as usize) & 63];
            let py_abs = (i128::from(y) * 256 + 128 - geom.start_y).unsigned_abs() as u64;
            let py_sq = py_abs * py_abs;
            let mut px = px_start;
            let row = &mut buf[ry * w * bpp..(ry + 1) * w * bpp];
            for rx in 0..w {
                let px_abs = px.unsigned_abs();
                let d2 = px_abs * px_abs + py_sq;
                let t = if d2 >= r_sq_u64 {
                    65_535
                } else {
                    let d = if exact_fsqrt {
                        (d2 as f64).sqrt() as u64
                    } else {
                        fast_isqrt_u64(d2)
                    };
                    fdiv.div_half_even(d * 65_535) as u16
                };
                let x = x0 + rx as i64;
                let bn = bn_row[(x as usize) & 63];
                let rgba16 = stops.get(t);
                write_pixel(
                    fmt,
                    &mut row[rx * bpp..(rx + 1) * bpp],
                    rgba16,
                    o16,
                    opacity,
                    blend,
                    dither,
                    bn,
                );
                px += 256;
            }
        }
        return;
    }

    // 4. 角度高速パス（純 IEEE-754 四則 atan2_approx_finite の 2 段分離ベクトル化＋opaque_normal_rgba8）
    if opaque_normal_rgba8 && w <= 256 && geom.angular_tile_fits_fast_f64(x0, y0, rect.w, rect.h) {
        let x0_u = x0 as usize;
        let px_start_f = (i128::from(x0) * 256 + 128 - geom.start_x) as f64;
        let a0 = geom.a0;
        let mut t_row = [0u16; 256];
        for ry in 0..h {
            let y = y0 + ry as i64;
            let bn_row = &BLUE_NOISE_64[(y as usize) & 63];
            let py = i128::from(y) * 256 + 128 - geom.start_y;
            let py_f = py as f64;
            if py != 0 {
                compute_angular_row_nonzero(&mut t_row[..w], py_f, px_start_f, a0);
            } else {
                let mut px = i128::from(x0) * 256 + 128 - geom.start_x;
                for slot in &mut t_row[..w] {
                    *slot = angular_t_with_a0(px, 0, a0);
                    px += 256;
                }
            }
            let row = &mut buf[ry * w * 4..(ry + 1) * w * 4];
            write_opaque_rgba8_row(row, &t_row[..w], stops, bn_row, x0_u, dither);
        }
        return;
    }

    // 5. 汎用パス（角度非不透明・極端遠方座標の線形／円形 `i128`/`u128`）
    for ry in 0..h {
        let y = y0 + ry as i64;
        let bn_row = &BLUE_NOISE_64[(y as usize) & 63];
        let py = i128::from(y) * 256 + 128 - geom.start_y;
        let mut px = i128::from(x0) * 256 + 128 - geom.start_x;
        let row = &mut buf[ry * w * bpp..(ry + 1) * w * bpp];
        for rx in 0..w {
            let t = match geom.kind {
                GradientKind::Linear => {
                    let dot = px * geom.dx + py * geom.dy;
                    if dot <= 0 {
                        0
                    } else {
                        let dot_u = dot as u128;
                        if dot_u >= geom.len_sq {
                            65_535
                        } else {
                            div_round_half_even_u128(dot_u * 65_535, geom.len_sq) as u16
                        }
                    }
                }
                GradientKind::Radial => {
                    let p_ux = px.unsigned_abs();
                    let p_uy = py.unsigned_abs();
                    let d = (p_ux * p_ux + p_uy * p_uy).isqrt();
                    if d >= geom.radius {
                        65_535
                    } else {
                        div_round_half_even_u128(d * 65_535, geom.radius) as u16
                    }
                }
                GradientKind::Angular => angular_t_with_a0(px, py, geom.a0),
            };
            let x = x0 + rx as i64;
            let bn = bn_row[(x as usize) & 63];
            let rgba16 = stops.get(t);
            write_pixel(
                fmt,
                &mut row[rx * bpp..(rx + 1) * bpp],
                rgba16,
                o16,
                opacity,
                blend,
                dither,
                bn,
            );
            px += 256;
        }
    }
}

/// グラデーション 1 回をラスタ `px` へ並列適用する（docs/editing.md §23.3）。
///
/// - `offset` はフレームのキャンバス座標オフセット（`Value::Image` は `(0, 0)`）。
/// - 全ストップが完全透明（`a == 0`）ならタイルに触れず即終了する。
/// - `Raster::update_tiles` により `par_blocks` 並列実行・キャンセル検査・全ゼロタイル `Tile::Zero` 再圧縮を行う。
#[allow(clippy::too_many_arguments)]
pub fn apply_gradient(
    px: &mut Raster,
    offset: IPoint,
    kind: GradientKind,
    start: IPoint,
    end: IPoint,
    stops: &[GradientStop],
    opacity: u8,
    blend: SoftBlendMode,
    dither: bool,
    mon: &dyn Monitor,
) -> Result<(), EngineError> {
    let fmt = px.format();
    if fmt == PixelFormat::Indexed8 {
        return Err(EngineError::Internal(
            "Indexed8 にグラデーションを適用できません".into(),
        ));
    }
    if !(MIN_GRADIENT_STOPS..=MAX_GRADIENT_STOPS).contains(&stops.len()) {
        return Err(EngineError::Invalid(crate::ops::util::bad_param(
            "actions",
            format!(
                "グラデーションの色ストップは {MIN_GRADIENT_STOPS}〜{MAX_GRADIENT_STOPS} 個で指定してください"
            ),
        )));
    }
    if stops.windows(2).any(|w| w[0].pos > w[1].pos) {
        return Err(EngineError::Invalid(crate::ops::util::bad_param(
            "actions",
            "グラデーションの色ストップは位置の昇順（非減少）で並べてください",
        )));
    }
    if opacity == 0 || opacity > 100 {
        return Err(EngineError::Invalid(crate::ops::util::bad_param(
            "actions",
            "不透明度は 1〜100 の範囲で指定してください",
        )));
    }
    if px.width() == 0 || px.height() == 0 {
        return Ok(());
    }
    let prep = PreparedStops::new(stops);
    if prep.all_transparent {
        return Ok(());
    }
    let geom = PreparedGeom::new(kind, start, end);
    let o16 = (u64::from(opacity) * 65_535 + 50) / 100;
    let bpp = px.bpp();
    let is_8bit = matches!(
        fmt,
        PixelFormat::Rgba8 | PixelFormat::Rgb8 | PixelFormat::Gray8 | PixelFormat::GrayA8
    );
    let total_pixels = u64::from(px.width()).saturating_mul(u64::from(px.height()));
    let lut_vec = if total_pixels >= LUT_MIN_PIXELS {
        Some(prep.build_lut()?)
    } else {
        None
    };
    let lookup = match lut_vec
        .as_deref()
        .and_then(|s| <&[[u16; 4]; 65_536]>::try_from(s).ok())
    {
        Some(lut) => StopLookup::Lut(lut),
        None => StopLookup::Direct(&prep),
    };

    px.update_tiles(
        mon,
        |rect| {
            let x0 = offset.x + rect.x;
            let y0 = offset.y + rect.y;
            if let Some(t) = geom.constant_tile_t(x0, y0, rect.w, rect.h) {
                let a16 = u64::from(lookup.get(t)[3]);
                let a_eff_16 = if opacity == 100 {
                    a16
                } else {
                    (a16 * o16 + 32_767) / 65_535
                };
                if a_eff_16 == 0 || (is_8bit && (a_eff_16 + 128) / 257 == 0) {
                    return false;
                }
            }
            true
        },
        |rect, buf| {
            render_tile(
                fmt,
                bpp,
                offset,
                rect,
                buf,
                &geom,
                lookup,
                prep.all_opaque,
                o16,
                opacity,
                blend,
                dither,
            );
            Ok(())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::NoMonitor;

    #[test]
    fn prepared_stops_matches_reference_everywhere() {
        let cases: Vec<Vec<GradientStop>> = vec![
            vec![
                GradientStop {
                    pos: 0,
                    color: [255, 0, 0, 255],
                },
                GradientStop {
                    pos: 65_535,
                    color: [0, 0, 255, 255],
                },
            ],
            vec![
                GradientStop {
                    pos: 10_000,
                    color: [255, 100, 40, 255],
                },
                GradientStop {
                    pos: 30_000,
                    color: [10, 200, 120, 0],
                },
                GradientStop {
                    pos: 30_000,
                    color: [40, 80, 250, 128],
                },
                GradientStop {
                    pos: 30_000,
                    color: [200, 220, 10, 255],
                },
                GradientStop {
                    pos: 55_000,
                    color: [0, 0, 0, 0],
                },
            ],
            // 同一アルファ（半透明同士）高速枝と一般式の 1 ビット一致
            vec![
                GradientStop {
                    pos: 0,
                    color: [17, 133, 241, 137],
                },
                GradientStop {
                    pos: 65_535,
                    color: [243, 29, 77, 137],
                },
            ],
        ];
        for stops in cases {
            let prep = PreparedStops::new(&stops);
            for t in (0..=65_535u32).step_by(17) {
                let t = t as u16;
                assert_eq!(prep.eval(t), sample_stops_16(&stops, t), "t={t}");
            }
            for &edge in &[0u16, 9_999, 10_000, 29_999, 30_000, 30_001, 55_000, 65_535] {
                assert_eq!(
                    prep.eval(edge),
                    sample_stops_16(&stops, edge),
                    "edge={edge}"
                );
            }
        }
    }

    #[test]
    fn fast_linear_and_radial_paths_match_reference_bit_for_bit() {
        let stops = vec![
            GradientStop {
                pos: 0,
                color: [255, 40, 10, 255],
            },
            GradientStop {
                pos: 32_768,
                color: [20, 220, 180, 140],
            },
            GradientStop {
                pos: 65_535,
                color: [10, 20, 255, 0],
            },
        ];
        let cases = [
            (
                GradientKind::Linear,
                IPoint {
                    x: 10 * 256,
                    y: 5 * 256,
                },
                IPoint {
                    x: 40 * 256,
                    y: 25 * 256,
                },
                IPoint { x: -7, y: 13 },
            ),
            (
                GradientKind::Radial,
                IPoint {
                    x: 20 * 256 + 64,
                    y: 15 * 256 + 192,
                },
                IPoint {
                    x: 35 * 256 + 128,
                    y: 27 * 256,
                },
                IPoint { x: 3, y: -5 },
            ),
            (
                GradientKind::Angular,
                IPoint {
                    x: 16 * 256 + 128,
                    y: 16 * 256 + 128,
                },
                IPoint {
                    x: 24 * 256 + 128,
                    y: 20 * 256 + 128,
                },
                IPoint { x: 0, y: 0 },
            ),
        ];
        for (kind, start, end, offset) in cases {
            let (w, h) = (48u32, 36u32);
            let mut base = vec![0u8; (w * h * 4) as usize];
            for (i, b) in base.iter_mut().enumerate() {
                *b = ((i * 53 + 17) % 256) as u8;
            }
            let mut fast = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &base).unwrap();
            apply_gradient(
                &mut fast,
                offset,
                kind,
                start,
                end,
                &stops,
                85,
                SoftBlendMode::Overlay,
                true,
                &NoMonitor,
            )
            .unwrap();
            let mut fast_bytes = vec![0u8; base.len()];
            fast.read_rect(IRect::new(0, 0, w, h), &mut fast_bytes)
                .unwrap();

            // 基準式で 1 画素ずつ直接計算
            let mut ref_bytes = base.clone();
            let o16 = (85u64 * 65_535 + 50) / 100;
            for ly in 0..h {
                for lx in 0..w {
                    let x = offset.x + i64::from(lx);
                    let y = offset.y + i64::from(ly);
                    let t = gradient_t(kind, start, end, x, y);
                    let rgba16 = sample_stops_16(&stops, t);
                    let bn = BLUE_NOISE_64[(y as usize) & 63][(x as usize) & 63];
                    let off = ((ly * w + lx) * 4) as usize;
                    write_pixel(
                        PixelFormat::Rgba8,
                        &mut ref_bytes[off..off + 4],
                        rgba16,
                        o16,
                        85,
                        SoftBlendMode::Overlay,
                        true,
                        bn,
                    );
                }
            }
            assert_eq!(fast_bytes, ref_bytes, "{kind:?}");
        }
    }

    #[test]
    fn blue_noise_dither_is_speckle_free_on_all_flat_colors_and_unbiased_at_midpoint() {
        // 全 256 段階の 8 ビットフラット色（v16 = 257 * k）で斑点 0%
        for k in 0..=255u16 {
            let v16 = k * 257;
            for y in 0..64i64 {
                for x in 0..64i64 {
                    assert_eq!(dither_16_to_8(v16, x, y, true), k as u8, "flat k={k}");
                }
            }
        }
        // 全 255 箇所の正中間（v16 = 257 * k + 128）で厳密 50.0%（2048 / 4096）無偏
        for k in 0..255u16 {
            let v16 = k * 257 + 128;
            let mut lo = 0u32;
            let mut hi = 0u32;
            for y in 0..64i64 {
                for x in 0..64i64 {
                    let v8 = dither_16_to_8(v16, x, y, true);
                    if v8 == k as u8 {
                        lo += 1;
                    } else if v8 == (k + 1) as u8 {
                        hi += 1;
                    } else {
                        panic!("予期しない量子化値: k={k}, v8={v8}");
                    }
                }
            }
            assert_eq!((lo, hi), (2048, 2048), "midpoint k={k}");
        }
    }

    #[test]
    fn fast_div_and_fast_isqrt_match_exact_integer_reference() {
        let divisors: &[u64] = &[
            1,
            2,
            3,
            4,
            5,
            7,
            16,
            255,
            256,
            257,
            1024,
            65_535,
            65_536,
            65_537,
            1_000_000_007,
            (1u64 << 32) - 1,
            1u64 << 32,
            (1u64 << 32) + 1,
            (u64::MAX / 65_535) - 1,
            u64::MAX / 65_535,
        ];
        for &d in divisors {
            let fdiv = FastDivU64::new(d);
            let max_n = d.saturating_mul(65_535);
            let probes = [
                0,
                1,
                d / 2,
                d.saturating_sub(1),
                d,
                d.saturating_add(1),
                d.saturating_mul(3) / 2,
                d.saturating_mul(5) / 2,
                max_n / 2,
                max_n.saturating_sub(d / 2),
                max_n.saturating_sub(1),
                max_n,
            ];
            for &n in &probes {
                let got = fdiv.div_half_even(n);
                let want = div_round_half_even_u128(u128::from(n), u128::from(d)) as u64;
                assert_eq!(got, want, "n={n} d={d}");
            }
        }

        for n in 0..10_000u64 {
            assert_eq!(fast_isqrt_u64(n), n.isqrt(), "n={n}");
        }
        let roots = [
            1u64 << 20,
            (1u64 << 26) - 1,
            1u64 << 26,
            (1u64 << 26) + 1,
            1u64 << 31,
            u64::from(u32::MAX) - 1,
            u64::from(u32::MAX),
        ];
        for &k in &roots {
            let sq = k * k;
            for delta in [-2i64, -1, 0, 1, 2] {
                let v = if delta < 0 {
                    sq.saturating_sub(delta.unsigned_abs())
                } else {
                    sq.saturating_add(delta as u64)
                };
                assert_eq!(fast_isqrt_u64(v), v.isqrt(), "k={k} delta={delta}");
            }
        }
        assert_eq!(fast_isqrt_u64(u64::MAX), u64::MAX.isqrt());
    }

    #[test]
    fn lut_and_opaque_normal_rgba8_fast_path_matches_reference() {
        // 512x512 = LUT_MIN_PIXELS で LUT + opaque_normal_rgba8 高速経路の両方を通す
        let (w, h) = (512u32, 512u32);
        let stops = vec![
            GradientStop {
                pos: 0,
                color: [20, 40, 220, 255],
            },
            GradientStop {
                pos: 32_768,
                color: [240, 180, 30, 255],
            },
            GradientStop {
                pos: 65_535,
                color: [10, 200, 110, 255],
            },
        ];
        for (kind, dither, start, end) in [
            (
                GradientKind::Linear,
                true,
                IPoint {
                    x: 32 * 256 + 128,
                    y: 48 * 256 + 128,
                },
                IPoint {
                    x: 480 * 256 + 128,
                    y: 464 * 256 + 128,
                },
            ),
            (
                GradientKind::Linear,
                false,
                IPoint {
                    x: 32 * 256 + 128,
                    y: 48 * 256 + 128,
                },
                IPoint {
                    x: 480 * 256 + 128,
                    y: 464 * 256 + 128,
                },
            ),
            // 円形：中央寄りの小半径で内部 NEON パスと外周 constant_tile_t 短絡の両方を踏む
            (
                GradientKind::Radial,
                true,
                IPoint {
                    x: 120 * 256 + 128,
                    y: 130 * 256 + 128,
                },
                IPoint {
                    x: 240 * 256 + 128,
                    y: 130 * 256 + 128,
                },
            ),
            (
                GradientKind::Radial,
                false,
                IPoint {
                    x: 120 * 256 + 128,
                    y: 130 * 256 + 128,
                },
                IPoint {
                    x: 240 * 256 + 128,
                    y: 130 * 256 + 128,
                },
            ),
            // 角度：中心画素 (128, 128) を含む行 (py == 0) と非中心行 (py != 0) の両方を通す
            (
                GradientKind::Angular,
                true,
                IPoint {
                    x: 128 * 256 + 128,
                    y: 128 * 256 + 128,
                },
                IPoint {
                    x: 300 * 256 + 128,
                    y: 210 * 256 + 128,
                },
            ),
            (
                GradientKind::Angular,
                false,
                IPoint {
                    x: 128 * 256 + 128,
                    y: 128 * 256 + 128,
                },
                IPoint {
                    x: 300 * 256 + 128,
                    y: 210 * 256 + 128,
                },
            ),
        ] {
            let mut r = Raster::zeroed(w, h, PixelFormat::Rgba8, None).unwrap();
            apply_gradient(
                &mut r,
                IPoint { x: 0, y: 0 },
                kind,
                start,
                end,
                &stops,
                100,
                SoftBlendMode::Normal,
                dither,
                &NoMonitor,
            )
            .unwrap();
            // 格子サンプル（+ 角度中心画素 (128, 128) を含む）で基準式と 1 ビット完全一致を検証
            for y in (0..h as i64).step_by(8) {
                for x in (0..w as i64).step_by(8) {
                    let t = gradient_t(kind, start, end, x, y);
                    let c16 = sample_stops_16(&stops, t);
                    let want = [
                        dither_16_to_8(c16[0], x, y, dither),
                        dither_16_to_8(c16[1], x, y, dither),
                        dither_16_to_8(c16[2], x, y, dither),
                        255,
                    ];
                    let got = r.pixel(x as u32, y as u32).unwrap();
                    assert_eq!(got, &want, "{kind:?} dither={dither} ({x},{y})");
                }
            }
        }
    }

    #[test]
    fn exact_fsqrt_and_fdiv_radial_match_u128_reference() {
        // 1. d2 < 2^52 の全境界と 50,000 点の決定論プローブで (d2 as f64).sqrt().floor() == d2.isqrt()
        let boundary_roots = [
            0u64,
            1,
            2,
            3,
            255,
            256,
            65_535,
            65_536,
            1_482_910,
            1 << 20,
            (1 << 25) - 1,
            1 << 25,
            (1 << 26) - 2,
            (1 << 26) - 1,
        ];
        for &k in &boundary_roots {
            let sq = k * k;
            for delta in [-2i64, -1, 0, 1, 2] {
                let d2 = if delta < 0 {
                    sq.saturating_sub(delta.unsigned_abs())
                } else {
                    sq.saturating_add(delta as u64)
                };
                if d2 < (1u64 << 52) {
                    assert_eq!(
                        (d2 as f64).sqrt().floor() as u64,
                        d2.isqrt(),
                        "k={k} delta={delta} d2={d2}"
                    );
                }
            }
        }
        assert_eq!(
            (((1u64 << 52) - 1) as f64).sqrt().floor() as u64,
            ((1u64 << 52) - 1).isqrt()
        );
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..50_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let d2 = x & ((1u64 << 52) - 1);
            assert_eq!((d2 as f64).sqrt().floor() as u64, d2.isqrt(), "d2={d2}");
        }

        // 2. r <= 2^26 の全境界・厳密タイ・近タイで ((d * 65535.0) / r).round_ties_even() == u128 最近偶数丸め
        let radii = [
            1u64,
            2,
            3,
            4,
            7,
            256,
            257,
            65_535,
            65_536,
            1_482_910,
            (1 << 25) - 1,
            1 << 25,
            (1 << 26) - 1,
            1 << 26,
        ];
        for &r in &radii {
            let r_f = r as f64;
            let mut ds = vec![0, 1, r / 2, r.saturating_sub(1), r];
            // 厳密タイ候補 (2k+1)*r / (2*65535) 付近を重点検査
            for k in [0u64, 1, 2, 100, 32_767, 32_768, 65_534] {
                let d_est = ((2 * k + 1) * r) / (2 * 65_535);
                for off in [-2i64, -1, 0, 1, 2] {
                    let d = if off < 0 {
                        d_est.saturating_sub(off.unsigned_abs())
                    } else {
                        d_est.saturating_add(off as u64)
                    };
                    if d <= r {
                        ds.push(d);
                    }
                }
            }
            for d in ds {
                let got = (((d as f64) * 65_535.0) / r_f).round_ties_even() as u16;
                let want = if d >= r {
                    65_535
                } else {
                    div_round_half_even_u128(u128::from(d) * 65_535, u128::from(r)) as u16
                };
                assert_eq!(got, want, "d={d} r={r}");
            }
        }
    }

    #[test]
    fn apply_gradient_rejects_invalid_direct_calls() {
        let mut r = Raster::zeroed(8, 8, PixelFormat::Rgba8, None).unwrap();
        let ok_stops = [
            GradientStop {
                pos: 0,
                color: [0, 0, 0, 255],
            },
            GradientStop {
                pos: 65_535,
                color: [255, 255, 255, 255],
            },
        ];
        let start = IPoint { x: 0, y: 0 };
        let end = IPoint { x: 8 * 256, y: 0 };
        // ストップ 1 個
        assert!(matches!(
            apply_gradient(
                &mut r,
                IPoint { x: 0, y: 0 },
                GradientKind::Linear,
                start,
                end,
                &ok_stops[..1],
                100,
                SoftBlendMode::Normal,
                true,
                &NoMonitor,
            ),
            Err(EngineError::Invalid(_))
        ));
        // ストップ 33 個
        let too_many: Vec<_> = (0..=MAX_GRADIENT_STOPS)
            .map(|i| GradientStop {
                pos: (i as u16) * 1000,
                color: [0, 0, 0, 255],
            })
            .collect();
        assert!(matches!(
            apply_gradient(
                &mut r,
                IPoint { x: 0, y: 0 },
                GradientKind::Linear,
                start,
                end,
                &too_many,
                100,
                SoftBlendMode::Normal,
                true,
                &NoMonitor,
            ),
            Err(EngineError::Invalid(_))
        ));
        // 非昇順
        let unsorted = [
            GradientStop {
                pos: 40_000,
                color: [0, 0, 0, 255],
            },
            GradientStop {
                pos: 20_000,
                color: [255, 255, 255, 255],
            },
        ];
        assert!(matches!(
            apply_gradient(
                &mut r,
                IPoint { x: 0, y: 0 },
                GradientKind::Linear,
                start,
                end,
                &unsorted,
                100,
                SoftBlendMode::Normal,
                true,
                &NoMonitor,
            ),
            Err(EngineError::Invalid(_))
        ));
        // opacity 0 / 101
        for bad_op in [0u8, 101] {
            assert!(matches!(
                apply_gradient(
                    &mut r,
                    IPoint { x: 0, y: 0 },
                    GradientKind::Linear,
                    start,
                    end,
                    &ok_stops,
                    bad_op,
                    SoftBlendMode::Normal,
                    true,
                    &NoMonitor,
                ),
                Err(EngineError::Invalid(_))
            ));
        }
    }
}
