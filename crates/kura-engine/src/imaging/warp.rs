//! 共有ホモグラフィ・線形光畳み込みカーネル（M24 段 1。docs/editing.md §5.2・§24.1・§24.2・§19.5）。
//!
//! - `image.rotate`・`image.transform`・`image.perspective`・`image.warp`・`image.liquify` で
//!   線形光乗算済み `f32` 畳み込み（`bilinear`・`lanczos3`）と最近傍（`nearest`）、および
//!   マスク専用線形カバレッジ補間（`OutsideFill::Mask`：`Gray8` / `Gray16` 維持）を共有する。
//! - 既存の `image.rotate` ゴールデン出力を 1 ビットも変えないよう、`lanczos3_weights`・
//!   `bilinear_weights`・`decode_to_linear`・`write_linear_pixel`・`bilinear_inner_*`・
//!   `lanczos3_inner_*` の式と演算順を凍結のまま移している。
//! - 射影変換（ホモグラフィ）は OS の `libm` も `mul_add` も使わず、純 IEEE-754 `f64` の
//!   四則演算（`+ - * /`）だけで閉形式算出する。重心符号正規化（$w_c > 0$）後の消失線裏側
//!   （$w \le 10^{-6} \cdot w_c$）は `OutsideFill::Clamp` を含めて一律 `[0, ..., 0]` に凍結する。

use serde::{Deserialize, Serialize};

use crate::error::{EngineError, IssueCode, Issues};
use crate::geom::{IRect, Size};
use crate::imaging::convert::convert_pixel;
use crate::imaging::linear;
use crate::imaging::pixels::{channel_max, is_16, is_gray};
use crate::math;
use crate::monitor::Monitor;
use crate::ops::util::{bad_param, param_issue};
use crate::render::region::{Tiles, transform_backward_rect};
use crate::value::{PixelFormat, Raster};

/// 単位正方形の正規化 4 隅（左上・右上・右下・左下）。
pub const UNIT_QUAD: [[f64; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];

/// 重心符号正規化後の消失線裏側カットオフ係数（$w \le 10^{-6} \cdot w_c$ は一律入力外 `[0, ..., 0]`）。
pub const VANISHING_EPS: f64 = 1e-6;

/// タイル 1 枚あたりの線形光展開窓の上限画素数（`512 × 512` ≒ 262,144 画素、約 6 MiB / タスク上限）。
///
/// 強い縮小変形や消失線跨ぎタイルで切り出し窓がこの上限を超える場合は、巨大バッファを確保せず
/// 入力 [`Raster`] から直接タイル参照する 0 バイト確保経路へ自動切替する（出力は 1 ビット完全一致）。
pub const MAX_WINDOW_PIXELS: usize = 512 * 512;

/// 変形の補間フィルタ（docs/editing.md §24.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WarpFilter {
    /// 最近傍（半径 0）。
    Nearest,
    /// 双線形（線形光乗算済み `f32`、半径 1）。
    Bilinear,
    /// Lanczos3（線形光乗算済み `f32`、半径 3。既定）。
    #[default]
    Lanczos3,
}

impl WarpFilter {
    /// フィルタカーネルの半径（`Reach`・タイル切り出し用）。
    pub fn radius(self) -> u32 {
        match self {
            Self::Nearest => 0,
            Self::Bilinear => 1,
            Self::Lanczos3 => 3,
        }
    }
}

/// 変形の外側領域の扱い（docs/editing.md §24.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutsideFill {
    /// 入力外を透明 `(0, 0, 0, 0)` として扱い、出力形式をアルファ付きへ昇格する（既定）。
    #[default]
    Transparent,
    /// 入力外を端の画素で延長（clamp-to-edge）し、不透明形式を維持する（消失線裏側のみ `[0, ..., 0]`）。
    Clamp,
    /// マスク専用（`Gray8` / `Gray16` 限定）：形式を保ったまま入力外を 0、画素値を直接線形カバレッジとして補間する。
    Mask,
}

impl OutsideFill {
    /// 端の画素を延長するか（`Clamp` のみ真）。
    pub fn clamp_edge(self) -> bool {
        matches!(self, Self::Clamp)
    }

    /// マスク専用線形カバレッジ経路か（`Mask` のみ真）。
    pub fn is_mask(self) -> bool {
        matches!(self, Self::Mask)
    }
}

/// 自由変形・ワープのキャンバス寸法の決め方（docs/editing.md §24.1・§24.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TransformCanvas {
    /// 変形後の外接矩形へ広げる（自由変形の既定）。
    #[default]
    Expand,
    /// 入力と同じキャンバス寸法 `[0, W) × [0, H)` を保つ。
    Keep,
}

/// マスク専用補間（`OutsideFill::Mask`）が受理する画素形式か（`Gray8` / `Gray16` のみ）。
pub fn is_mask_format(fmt: PixelFormat) -> bool {
    matches!(fmt, PixelFormat::Gray8 | PixelFormat::Gray16)
}

/// 共有 `ParamKind::Quad` の大枠範囲検査（`ParamSchema::check_ranges` 用：`[-4.0, 5.0]`・有限値）。
///
/// 読める配列形 `[[x, y]; 4]` のときだけ値の範囲を調べ、型・長さ違いは serde の読みに任せる。
pub(crate) fn quad_out_of_range(v: &serde_json::Value) -> bool {
    let Some(arr) = v.as_array() else {
        return false;
    };
    if arr.len() != 4 {
        return false;
    }
    for pt in arr {
        let Some(pair) = pt.as_array() else {
            return false;
        };
        if pair.len() != 2 {
            return false;
        }
        for c in pair {
            if let Some(n) = c.as_f64()
                && (!n.is_finite() || !(-4.0..=5.0).contains(&n))
            {
                return true;
            }
        }
    }
    false
}

/// 正規化 4 隅（`TL, TR, BR, BL`）の厳密凸性・辺長・範囲を検証する（docs/editing.md §24.1・§24.2）。
///
/// - 全 8 値が有限かつ `[min_coord, max_coord]` 以内（範囲外は [`IssueCode::OutOfRange`]）。
/// - 4 辺すべてのユークリッド長が `≥ 1e-4`（二乗長 `≥ 1e-8`）。
/// - 4 頂点の連続 2 次元外積がすべて `> 1e-7` またはすべて `< -1e-7`（鏡像反転を含む厳密凸四角形のみ受理。
///   凹四角形・自己交差・3 点共線・極小面積は [`IssueCode::OutOfRange`] で拒否）。
pub fn validate_quad(
    corners: &[[f64; 2]; 4],
    min_coord: f64,
    max_coord: f64,
    param_key: &'static str,
) -> Result<(), Issues> {
    for &[x, y] in corners {
        if !x.is_finite()
            || !y.is_finite()
            || x < min_coord
            || x > max_coord
            || y < min_coord
            || y > max_coord
        {
            return Err(param_issue(
                param_key,
                IssueCode::OutOfRange,
                format!("{param_key} が範囲の外です"),
            ));
        }
    }

    const MIN_EDGE_LEN_SQ: f64 = 1e-8; // (1e-4)^2
    const MIN_CROSS: f64 = 1e-7;

    let mut edges = [[0.0f64; 2]; 4];
    for k in 0..4 {
        let p = corners[k];
        let q = corners[(k + 1) % 4];
        let dx = q[0] - p[0];
        let dy = q[1] - p[1];
        let len_sq = dx * dx + dy * dy;
        if !len_sq.is_finite() || len_sq < MIN_EDGE_LEN_SQ {
            return Err(bad_param(param_key, "四角形の辺が短すぎます"));
        }
        edges[k] = [dx, dy];
    }

    let mut all_pos = true;
    let mut all_neg = true;
    for k in 0..4 {
        let e0 = edges[k];
        let e1 = edges[(k + 1) % 4];
        let cross = e0[0] * e1[1] - e0[1] * e1[0];
        if !cross.is_finite() {
            return Err(bad_param(param_key, "四角形の頂点が不正です"));
        }
        if cross <= MIN_CROSS {
            all_pos = false;
        }
        if cross >= -MIN_CROSS {
            all_neg = false;
        }
    }
    if !all_pos && !all_neg {
        return Err(bad_param(
            param_key,
            "四角形は凸である必要があります（凹・自己交差・3 点共線は使えません）",
        ));
    }
    Ok(())
}

/// 閉形式ホモグラフィ（単位正方形 `(0,0),(1,0),(1,1),(0,1)` → 任意凸四角形 `q[0..4]`）。
///
/// 純 IEEE-754 `f64` の `+ - * /` のみで算出する（`libm`・`mul_add` 不使用）。
/// 行列式 `D` が `1e-12 * max(1.0, (ref_w + ref_h)^2)` 以下、または非有限なら `None`。
pub(crate) fn solve_unit_to_quad(
    q: &[[f64; 2]; 4],
    ref_w: f64,
    ref_h: f64,
) -> Option<[[f64; 3]; 3]> {
    let dx1 = q[1][0] - q[2][0];
    let dx2 = q[3][0] - q[2][0];
    let sx = q[0][0] - q[1][0] + q[2][0] - q[3][0];

    let dy1 = q[1][1] - q[2][1];
    let dy2 = q[3][1] - q[2][1];
    let sy = q[0][1] - q[1][1] + q[2][1] - q[3][1];

    let det = dx1 * dy2 - dx2 * dy1;
    let wh = ref_w + ref_h;
    let scale = math::max(1.0, wh * wh);
    if !det.is_finite() || det.abs() <= 1e-12 * scale {
        return None;
    }

    let g = (sx * dy2 - sy * dx2) / det;
    let h = (dx1 * sy - dy1 * sx) / det;
    let a = q[1][0] - q[0][0] + g * q[1][0];
    let b = q[3][0] - q[0][0] + h * q[3][0];
    let c = q[0][0];
    let d = q[1][1] - q[0][1] + g * q[1][1];
    let e = q[3][1] - q[0][1] + h * q[3][1];
    let f = q[0][1];

    let mat = [[a, b, c], [d, e, f], [g, h, 1.0]];
    if mat.iter().flatten().all(|v| v.is_finite()) {
        Some(mat)
    } else {
        None
    }
}

/// 3×3 行列の余因子行列（転置伴随行列 $\operatorname{adj}(H)$、純 `f64` 四則のみ）。
fn adjugate_3x3(m: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let a = m[0][0];
    let b = m[0][1];
    let c = m[0][2];
    let d = m[1][0];
    let e = m[1][1];
    let f = m[1][2];
    let g = m[2][0];
    let h = m[2][1];
    let i = m[2][2];
    [
        [e * i - f * h, c * h - b * i, b * f - c * e],
        [f * g - d * i, a * i - c * g, c * d - a * f],
        [d * h - e * g, b * g - a * h, a * e - b * d],
    ]
}

/// 3×3 行列を、参照点 `(cx, cy)` の射影分母 $w_c > 0$ となるように符号正規化する。
fn normalize_sign_at(mut m: [[f64; 3]; 3], cx: f64, cy: f64) -> Option<([[f64; 3]; 3], f64)> {
    let mut wc = m[2][0] * cx + m[2][1] * cy + m[2][2];
    if !wc.is_finite() || wc == 0.0 {
        return None;
    }
    if wc < 0.0 {
        for row in &mut m {
            for v in row {
                *v = -*v;
            }
        }
        wc = -wc;
    }
    if m.iter().flatten().all(|v| v.is_finite()) && wc.is_finite() && wc > 0.0 {
        Some((m, wc))
    } else {
        None
    }
}

/// 画素座標間の射影変換（逆写像＋順写像＋重心符号正規化済み分母）。
///
/// - 描画時の逆写像：`eval_inv(ox, oy)` は出力連続座標 `(ox, oy)` を入力連続座標 `(sx, sy)` へコピーする。
///   $w \le 10^{-6} \cdot w_c$（消失線裏側）は `None` を返す。
/// - `Reach::Transform` 用：`inv_px`（出力画素 → 入力画素）と `fwd_px`（入力画素 → 出力画素）を保持する。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Homography {
    /// 描画用の逆写像行列（出力画素 `(ox, oy, 1)` → `(u', v', w)`、`scale_x`/`scale_y` で入力画素へ）。
    pub inv_eval: [[f64; 3]; 3],
    /// `inv_eval` の商 `u'/w` へ掛ける横方向の入力寸法倍率（通常は `iw`、4 点正面化時は `1.0`）。
    pub eval_scale_x: f64,
    /// `inv_eval` の商 `v'/w` へ掛ける縦方向の入力寸法倍率（通常は `ih`、4 点正面化時は `1.0`）。
    pub eval_scale_y: f64,
    /// `Reach::Transform::backward` 用の逆写像行列（出力画素 `(ox, oy, 1)` → `(sx', sy', w)`）。
    pub inv_px: [[f64; 3]; 3],
    /// `inv_eval` / `inv_px` の重心における正の射影分母 $w_c > 0$。
    pub inv_w_center: f64,
    /// `Reach::Transform::forward` 用の順写像行列（入力画素 `(sx, sy, 1)` → `(ox', oy', w_fwd)`）。
    pub fwd_px: [[f64; 3]; 3],
    /// `fwd_px` の重心における正の射影分母 $w_{\text{fwd},c} > 0$。
    pub fwd_w_center: f64,
}

impl Homography {
    /// 入力矩形 `[0, iw] × [0, ih]` の 4 隅を出力ローカル座標 `q[0..4]` へコピーするホモグラフィを構築する
    /// （`image.transform` および `image.perspective` の `sliders` モード用）。
    pub fn from_forward_quad(q: &[[f64; 2]; 4], iw: f64, ih: f64) -> Option<Self> {
        if !iw.is_finite() || !ih.is_finite() || iw <= 0.0 || ih <= 0.0 {
            return None;
        }
        let h_unit = solve_unit_to_quad(q, iw, ih)?;
        let m_raw = adjugate_3x3(&h_unit);
        let qcx = 0.25 * (q[0][0] + q[1][0] + q[2][0] + q[3][0]);
        let qcy = 0.25 * (q[0][1] + q[1][1] + q[2][1] + q[3][1]);
        let (inv_eval, inv_w_center) = normalize_sign_at(m_raw, qcx, qcy)?;

        let inv_px = [
            [
                inv_eval[0][0] * iw,
                inv_eval[0][1] * iw,
                inv_eval[0][2] * iw,
            ],
            [
                inv_eval[1][0] * ih,
                inv_eval[1][1] * ih,
                inv_eval[1][2] * ih,
            ],
            inv_eval[2],
        ];
        let fwd_raw = [
            [h_unit[0][0] / iw, h_unit[0][1] / ih, h_unit[0][2]],
            [h_unit[1][0] / iw, h_unit[1][1] / ih, h_unit[1][2]],
            [h_unit[2][0] / iw, h_unit[2][1] / ih, h_unit[2][2]],
        ];
        let (fwd_px, fwd_w_center) = normalize_sign_at(fwd_raw, iw * 0.5, ih * 0.5)?;
        if !inv_px.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        Some(Self {
            inv_eval,
            eval_scale_x: iw,
            eval_scale_y: ih,
            inv_px,
            inv_w_center,
            fwd_px,
            fwd_w_center,
        })
    }

    /// 入力上の凸四角形 `src_pins[0..4]`（物理座標）を出力矩形 `[0, ow] × [0, oh]` へ正面化する
    /// ホモグラフィを構築する（`image.perspective` の `quad` モード用）。
    pub fn from_rectify_quad(
        src_pins: &[[f64; 2]; 4],
        iw: f64,
        ih: f64,
        ow: f64,
        oh: f64,
    ) -> Option<Self> {
        if !iw.is_finite()
            || !ih.is_finite()
            || !ow.is_finite()
            || !oh.is_finite()
            || iw <= 0.0
            || ih <= 0.0
            || ow <= 0.0
            || oh <= 0.0
        {
            return None;
        }
        // 単位正方形（出力正規化 [0, 1]²） → 入力物理 4 隅 src_pins
        let h_rect = solve_unit_to_quad(src_pins, iw, ih)?;
        let inv_raw = [
            [h_rect[0][0] / ow, h_rect[0][1] / oh, h_rect[0][2]],
            [h_rect[1][0] / ow, h_rect[1][1] / oh, h_rect[1][2]],
            [h_rect[2][0] / ow, h_rect[2][1] / oh, h_rect[2][2]],
        ];
        let (inv_eval, inv_w_center) = normalize_sign_at(inv_raw, ow * 0.5, oh * 0.5)?;

        // 入力物理座標 → 出力正規化 → 出力物理座標
        let adj = adjugate_3x3(&h_rect);
        let fwd_raw = [
            [adj[0][0] * ow, adj[0][1] * ow, adj[0][2] * ow],
            [adj[1][0] * oh, adj[1][1] * oh, adj[1][2] * oh],
            adj[2],
        ];
        let pcx = 0.25 * (src_pins[0][0] + src_pins[1][0] + src_pins[2][0] + src_pins[3][0]);
        let pcy = 0.25 * (src_pins[0][1] + src_pins[1][1] + src_pins[2][1] + src_pins[3][1]);
        let (fwd_px, fwd_w_center) = normalize_sign_at(fwd_raw, pcx, pcy)?;
        Some(Self {
            inv_eval,
            eval_scale_x: 1.0,
            eval_scale_y: 1.0,
            inv_px: inv_eval,
            inv_w_center,
            fwd_px,
            fwd_w_center,
        })
    }

    /// 出力連続座標 `(ox, oy)` を入力連続座標 `(sx, sy)` へ逆写像する。
    ///
    /// 消失線裏側・ゼロ近傍（$w \le 10^{-6} \cdot w_c$）または非有限のときは `None`。
    #[inline]
    pub fn eval_inv(&self, ox: f64, oy: f64) -> Option<(f64, f64)> {
        let m = &self.inv_eval;
        let row_w = m[2][1] * oy + m[2][2];
        let w = m[2][0] * ox + row_w;
        let cutoff = VANISHING_EPS * self.inv_w_center;
        if !w.is_finite() || w <= cutoff {
            return None;
        }
        let row_u = m[0][1] * oy + m[0][2];
        let row_v = m[1][1] * oy + m[1][2];
        let u = (m[0][0] * ox + row_u) / w;
        let v = (m[1][0] * ox + row_v) / w;
        let sx = u * self.eval_scale_x;
        let sy = v * self.eval_scale_y;
        (sx.is_finite() && sy.is_finite()).then_some((sx, sy))
    }

    /// 内部タイル高速パス用：すべてのタップが有効範囲内にあることが保証された状態で `(ox, oy)` を逆写像する。
    #[inline]
    fn eval_inv_row_fast(&self, ox: f64, row_u: f64, row_v: f64, row_w: f64) -> (f64, f64) {
        let m = &self.inv_eval;
        let w = m[2][0] * ox + row_w;
        let u = (m[0][0] * ox + row_u) / w;
        let v = (m[1][0] * ox + row_v) / w;
        (u * self.eval_scale_x, v * self.eval_scale_y)
    }

    /// 安全・直接パス用：行定数 `(row_u, row_v, row_w)` から `(ox, oy)` を逆写像する（消失線裏側は `None`）。
    #[inline]
    fn eval_inv_row(
        &self,
        ox: f64,
        row_u: f64,
        row_v: f64,
        row_w: f64,
        w_cutoff: f64,
    ) -> Option<(f64, f64)> {
        let m = &self.inv_eval;
        let w = m[2][0] * ox + row_w;
        if !w.is_finite() || w <= w_cutoff {
            return None;
        }
        let u = (m[0][0] * ox + row_u) / w;
        let v = (m[1][0] * ox + row_v) / w;
        let sx = u * self.eval_scale_x;
        let sy = v * self.eval_scale_y;
        (sx.is_finite() && sy.is_finite()).then_some((sx, sy))
    }
}

/// 共有ホモグラフィ作業領域の見積もり（`MAX_WINDOW_PIXELS` 上限により常に 1 タスク数 MiB 以内に収まる）。
pub fn homography_work_bytes(
    w_max: u64,
    h_max: u64,
    in_fmt: PixelFormat,
    filter: WarpFilter,
    outside: OutsideFill,
) -> crate::op::Work {
    let win_px = w_max.saturating_mul(h_max).min(MAX_WINDOW_PIXELS as u64);
    let raw_bytes = win_px.saturating_mul(in_fmt.bytes_per_pixel() as u64);
    let per_task = match filter {
        WarpFilter::Nearest => raw_bytes,
        WarpFilter::Bilinear | WarpFilter::Lanczos3 => {
            let lin_ch: u64 = if outside.is_mask() {
                1
            } else if is_gray(in_fmt) {
                2
            } else {
                4
            };
            let lin_bytes = win_px.saturating_mul(lin_ch * 4);
            raw_bytes.saturating_add(lin_bytes)
        }
    };
    crate::op::Work {
        shared: 0,
        per_task,
    }
}

/// `WarpFilter::Nearest` を事前分岐したあとの平滑補間フィルタ種別（本番コードから `unreachable!` を排除する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SmoothFilter {
    Bilinear,
    Lanczos3,
}

/// ホモグラフィによるタイル並列リサンプルを実行する。
///
/// - `force_safe` / `force_direct` はテスト用フラグ：通常パス（内部高速パス＋窓パス）と
///   安全境界パス・0 バイト直接参照パスが 1 ビット完全一致することを検証するために用いる。
#[allow(clippy::too_many_arguments)]
pub fn warp_homography_raster(
    px: &Raster,
    homog: Homography,
    filter: WarpFilter,
    outside: OutsideFill,
    ow: u32,
    oh: u32,
    out_fmt: PixelFormat,
    mon: &dyn Monitor,
    region: Option<(&Tiles, Option<&Raster>)>,
    force_safe: bool,
    force_direct: bool,
) -> Result<Raster, EngineError> {
    let (iw, ih) = (px.width(), px.height());
    let in_size = Size { w: iw, h: ih };
    let out_size = Size { w: ow, h: oh };
    let in_fmt = px.format();
    let in_bpp = px.bpp();
    let out_bpp = out_fmt.bytes_per_pixel();
    let palette = px.palette().map(|p| p.colors.as_slice());
    let is_mask = outside.is_mask();
    let clamp_edge = outside.clamp_edge();
    let gray = is_gray(in_fmt);
    let ch: usize = if is_mask {
        1
    } else if gray {
        2
    } else {
        4
    };
    let src_max = channel_max(in_fmt) as f32;
    let dst_max = channel_max(out_fmt);
    let src_t = linear::tables(is_16(in_fmt));
    let dst_t = linear::tables(is_16(out_fmt));
    let radius = filter.radius();
    let iw_i = i64::from(iw);
    let ih_i = i64::from(ih);
    let iw_f = f64::from(iw);
    let ih_f = f64::from(ih);
    let w_cutoff = VANISHING_EPS * homog.inv_w_center;

    let tile = move |t: IRect, out: &mut [u8]| -> Result<(), EngineError> {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let Some(read_rect) = transform_backward_rect(
            t,
            &homog.inv_px,
            homog.inv_w_center,
            radius,
            clamp_edge,
            in_size,
            out_size,
        ) else {
            return Err(EngineError::Internal(
                "変形の入力範囲を求められませんでした".into(),
            ));
        };
        if read_rect.w == 0 || read_rect.h == 0 {
            out.fill(0);
            return Ok(());
        }

        let out_row = t.w as usize * out_bpp;
        let win_px = (read_rect.w as usize).saturating_mul(read_rect.h as usize);

        // 切り出し窓が上限超え（強い縮小・消失線跨ぎ）またはテスト指定時は、巨大バッファを確保せず直接参照する
        if force_direct || win_px > MAX_WINDOW_PIXELS {
            return warp_tile_direct(
                px, &homog, filter, outside, out_fmt, t, out, out_row, in_fmt, palette, &src_t.dec,
                dst_t, src_max, dst_max, ch, iw_i, ih_i, iw_f, ih_f, w_cutoff, mon,
            );
        }

        let (rx0, ry0) = (read_rect.x, read_rect.y);
        let (rw, rh) = (read_rect.w as usize, read_rect.h as usize);
        let raw_len = rw
            .checked_mul(rh)
            .and_then(|n| n.checked_mul(in_bpp))
            .ok_or_else(|| EngineError::Limit("作業領域の大きさが上限を超えます".into()))?;
        let mut raw = alloc_vec(raw_len, 0u8)?;
        px.read_rect(read_rect, &mut raw)?;

        let smooth = match filter {
            WarpFilter::Nearest => {
                out.fill(0);
                let src_row = rw * in_bpp;
                let (rx_end, ry_end) = (rx0 + rw as i64 - 1, ry0 + rh as i64 - 1);
                let m = &homog.inv_eval;
                for oy in 0..t.h as usize {
                    if oy % 32 == 31 && mon.canceled() {
                        return Err(EngineError::Canceled);
                    }
                    let oy_f = t.y as f64 + oy as f64 + 0.5;
                    let row_u = m[0][1] * oy_f + m[0][2];
                    let row_v = m[1][1] * oy_f + m[1][2];
                    let row_w = m[2][1] * oy_f + m[2][2];
                    let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];
                    for ox in 0..t.w as usize {
                        let ox_f = t.x as f64 + ox as f64 + 0.5;
                        let Some((sx, sy)) =
                            homog.eval_inv_row(ox_f, row_u, row_v, row_w, w_cutoff)
                        else {
                            // 消失線裏側は Clamp でも一律 [0, ..., 0]
                            continue;
                        };
                        let ix = sx.floor() as i64;
                        let iy = sy.floor() as i64;
                        let (cx, cy) = if clamp_edge {
                            (ix.clamp(0, iw_i - 1), iy.clamp(0, ih_i - 1))
                        } else if ix < 0 || ix >= iw_i || iy < 0 || iy >= ih_i {
                            continue;
                        } else {
                            (ix, iy)
                        };
                        debug_assert!(
                            (rx0..=rx_end).contains(&cx) && (ry0..=ry_end).contains(&cy),
                            "nearest ({cx},{cy}) outside [{rx0}..={rx_end}]x[{ry0}..={ry_end}]"
                        );
                        let lx = (cx.clamp(rx0, rx_end) - rx0) as usize;
                        let ly = (cy.clamp(ry0, ry_end) - ry0) as usize;
                        let s = ly * src_row + lx * in_bpp;
                        let d = ox * out_bpp;
                        if in_fmt == out_fmt {
                            dst_line[d..d + out_bpp].copy_from_slice(&raw[s..s + in_bpp]);
                        } else {
                            convert_pixel(
                                in_fmt,
                                palette,
                                &raw[s..s + in_bpp],
                                out_fmt,
                                [0, 0, 0],
                                &mut dst_line[d..d + out_bpp],
                            )?;
                        }
                    }
                }
                return Ok(());
            }
            WarpFilter::Bilinear => SmoothFilter::Bilinear,
            WarpFilter::Lanczos3 => SmoothFilter::Lanczos3,
        };

        // 平滑フィルタ（bilinear・lanczos3）：有効入力窓のみを f32 へ展開
        let lin_len = rw
            .checked_mul(rh)
            .and_then(|n| n.checked_mul(ch))
            .ok_or_else(|| EngineError::Limit("作業領域の大きさが上限を超えます".into()))?;
        let mut lin = alloc_vec(lin_len, 0.0f32)?;
        if is_mask {
            decode_mask_to_linear(in_fmt, &raw, &mut lin)?;
        } else {
            decode_to_linear(in_fmt, palette, &src_t.dec, src_max, &raw, &mut lin)?;
        }
        drop(raw);

        // タイル 4 隅がすべて消失線の手前（2×カットオフ以上）かつ全タップが有効窓・入力内に収まる内部タイル判定
        let inner = !force_safe && {
            let corners = [
                (t.x as f64, t.y as f64),
                (t.right() as f64, t.y as f64),
                (t.x as f64, t.bottom() as f64),
                (t.right() as f64, t.bottom() as f64),
            ];
            let safe_cutoff = 2.0 * w_cutoff;
            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            let mut all_valid = true;
            let m = &homog.inv_eval;
            for (px_c, py_c) in corners {
                let w = m[2][0] * px_c + (m[2][1] * py_c + m[2][2]);
                if !w.is_finite() || w <= safe_cutoff {
                    all_valid = false;
                    break;
                }
                let u = (m[0][0] * px_c + (m[0][1] * py_c + m[0][2])) / w;
                let v = (m[1][0] * px_c + (m[1][1] * py_c + m[1][2])) / w;
                let sx = u * homog.eval_scale_x;
                let sy = v * homog.eval_scale_y;
                if !sx.is_finite() || !sy.is_finite() {
                    all_valid = false;
                    break;
                }
                min_x = math::min(min_x, sx);
                max_x = math::max(max_x, sx);
                min_y = math::min(min_y, sy);
                max_y = math::max(max_y, sy);
            }
            if all_valid {
                let (neg_r, pos_r) = match filter {
                    WarpFilter::Bilinear => (1.0, 2.0),
                    WarpFilter::Lanczos3 => (3.0, 4.0),
                    WarpFilter::Nearest => (0.0, 1.0),
                };
                let lo_x = (min_x - neg_r).floor() as i64;
                let hi_x = (max_x + pos_r).ceil() as i64;
                let lo_y = (min_y - neg_r).floor() as i64;
                let hi_y = (max_y + pos_r).ceil() as i64;
                lo_x >= rx0
                    && hi_x < rx0 + rw as i64
                    && lo_y >= ry0
                    && hi_y < ry0 + rh as i64
                    && lo_x >= 0
                    && hi_x < iw_i
                    && lo_y >= 0
                    && hi_y < ih_i
            } else {
                false
            }
        };

        let rx_max = rx0 + rw as i64 - 1;
        let ry_max = ry0 + rh as i64 - 1;
        let lin_row = rw * ch;
        let safe_x_min = rx0.max(0);
        let safe_x_max = rx_max.min(iw_i - 1);
        let safe_y_min = ry0.max(0);
        let safe_y_max = ry_max.min(ih_i - 1);
        let m = &homog.inv_eval;

        for oy in 0..t.h as usize {
            if oy % 32 == 31 && mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let oy_f = t.y as f64 + oy as f64 + 0.5;
            let row_u = m[0][1] * oy_f + m[0][2];
            let row_v = m[1][1] * oy_f + m[1][2];
            let row_w = m[2][1] * oy_f + m[2][2];
            let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];

            match smooth {
                SmoothFilter::Bilinear => {
                    if inner {
                        for ox in 0..t.w as usize {
                            let ox_f = t.x as f64 + ox as f64 + 0.5;
                            let (sx, sy) = homog.eval_inv_row_fast(ox_f, row_u, row_v, row_w);
                            let (bx, wx0, wx1) = bilinear_weights(sx);
                            let (by, wy0, wy1) = bilinear_weights(sy);
                            let lx0 = (bx - rx0) as usize * ch;
                            let ly0 = (by - ry0) as usize * lin_row;
                            let r0 = &lin[ly0..ly0 + lin_row];
                            let r1 = &lin[ly0 + lin_row..ly0 + 2 * lin_row];
                            let dst_px = &mut dst_line[ox * out_bpp..(ox + 1) * out_bpp];
                            if is_mask {
                                let v = bilinear_inner_1(r0, r1, lx0, wx0, wx1, wy0, wy1);
                                write_mask_pixel(out_fmt, v, dst_px);
                            } else {
                                let acc = if ch == 4 {
                                    bilinear_inner_4(r0, r1, lx0, wx0, wx1, wy0, wy1)
                                } else {
                                    bilinear_inner_2(r0, r1, lx0, wx0, wx1, wy0, wy1)
                                };
                                write_linear_pixel(out_fmt, dst_t, dst_max, acc, dst_px);
                            }
                        }
                    } else {
                        for ox in 0..t.w as usize {
                            let ox_f = t.x as f64 + ox as f64 + 0.5;
                            let dst_px = &mut dst_line[ox * out_bpp..(ox + 1) * out_bpp];
                            let Some((sx, sy)) =
                                homog.eval_inv_row(ox_f, row_u, row_v, row_w, w_cutoff)
                            else {
                                dst_px.fill(0);
                                continue;
                            };
                            if !clamp_edge
                                && (sx < -1.5 || sx > iw_f + 1.5 || sy < -1.5 || sy > ih_f + 1.5)
                            {
                                dst_px.fill(0);
                                continue;
                            }
                            let (bx, wx0, wx1) = bilinear_weights(sx);
                            let (by, wy0, wy1) = bilinear_weights(sy);
                            if !clamp_edge
                                && (bx.saturating_add(1) < 0
                                    || bx >= iw_i
                                    || by.saturating_add(1) < 0
                                    || by >= ih_i)
                            {
                                dst_px.fill(0);
                                continue;
                            }
                            let in_bounds = !force_safe
                                && bx >= safe_x_min
                                && bx < safe_x_max
                                && by >= safe_y_min
                                && by < safe_y_max;
                            let acc = if in_bounds {
                                let lx0 = (bx - rx0) as usize * ch;
                                let ly0 = (by - ry0) as usize * lin_row;
                                let r0 = &lin[ly0..ly0 + lin_row];
                                let r1 = &lin[ly0 + lin_row..ly0 + 2 * lin_row];
                                match ch {
                                    4 => bilinear_inner_4(r0, r1, lx0, wx0, wx1, wy0, wy1),
                                    2 => bilinear_inner_2(r0, r1, lx0, wx0, wx1, wy0, wy1),
                                    _ => [
                                        bilinear_inner_1(r0, r1, lx0, wx0, wx1, wy0, wy1),
                                        0.0,
                                        0.0,
                                        0.0,
                                    ],
                                }
                            } else {
                                convolve_window(
                                    &lin,
                                    lin_row,
                                    ch,
                                    rx0,
                                    ry0,
                                    rx_max,
                                    ry_max,
                                    iw_i,
                                    ih_i,
                                    clamp_edge,
                                    bx,
                                    by,
                                    &[wx0, wx1],
                                    &[wy0, wy1],
                                )
                            };
                            if is_mask {
                                write_mask_pixel(out_fmt, acc[0], dst_px);
                            } else {
                                write_linear_pixel(out_fmt, dst_t, dst_max, acc, dst_px);
                            }
                        }
                    }
                }
                SmoothFilter::Lanczos3 => {
                    if inner {
                        for ox in 0..t.w as usize {
                            let ox_f = t.x as f64 + ox as f64 + 0.5;
                            let (sx, sy) = homog.eval_inv_row_fast(ox_f, row_u, row_v, row_w);
                            let (bx, wx) = lanczos3_weights(sx);
                            let (by, wy) = lanczos3_weights(sy);
                            let lx_start = (bx - 2 - rx0) as usize * ch;
                            let ly_start = (by - 2 - ry0) as usize;
                            let dst_px = &mut dst_line[ox * out_bpp..(ox + 1) * out_bpp];
                            if is_mask {
                                let v =
                                    lanczos3_inner_1(&lin, lin_row, lx_start, ly_start, &wx, &wy);
                                write_mask_pixel(out_fmt, v, dst_px);
                            } else {
                                let acc = if ch == 4 {
                                    lanczos3_inner_4(&lin, lin_row, lx_start, ly_start, &wx, &wy)
                                } else {
                                    lanczos3_inner_2(&lin, lin_row, lx_start, ly_start, &wx, &wy)
                                };
                                write_linear_pixel(out_fmt, dst_t, dst_max, acc, dst_px);
                            }
                        }
                    } else {
                        for ox in 0..t.w as usize {
                            let ox_f = t.x as f64 + ox as f64 + 0.5;
                            let dst_px = &mut dst_line[ox * out_bpp..(ox + 1) * out_bpp];
                            let Some((sx, sy)) =
                                homog.eval_inv_row(ox_f, row_u, row_v, row_w, w_cutoff)
                            else {
                                dst_px.fill(0);
                                continue;
                            };
                            if !clamp_edge
                                && (sx < -3.5 || sx > iw_f + 3.5 || sy < -3.5 || sy > ih_f + 3.5)
                            {
                                dst_px.fill(0);
                                continue;
                            }
                            let (bx, wx) = lanczos3_weights(sx);
                            let (by, wy) = lanczos3_weights(sy);
                            if !clamp_edge
                                && (bx.saturating_add(3) < 0
                                    || bx.saturating_sub(2) >= iw_i
                                    || by.saturating_add(3) < 0
                                    || by.saturating_sub(2) >= ih_i)
                            {
                                dst_px.fill(0);
                                continue;
                            }
                            let in_bounds = !force_safe
                                && bx.saturating_sub(2) >= safe_x_min
                                && bx.saturating_add(3) <= safe_x_max
                                && by.saturating_sub(2) >= safe_y_min
                                && by.saturating_add(3) <= safe_y_max;
                            let acc = if in_bounds {
                                let lx_start = (bx - 2 - rx0) as usize * ch;
                                let ly_start = (by - 2 - ry0) as usize;
                                match ch {
                                    4 => lanczos3_inner_4(
                                        &lin, lin_row, lx_start, ly_start, &wx, &wy,
                                    ),
                                    2 => lanczos3_inner_2(
                                        &lin, lin_row, lx_start, ly_start, &wx, &wy,
                                    ),
                                    _ => [
                                        lanczos3_inner_1(
                                            &lin, lin_row, lx_start, ly_start, &wx, &wy,
                                        ),
                                        0.0,
                                        0.0,
                                        0.0,
                                    ],
                                }
                            } else {
                                convolve_window(
                                    &lin,
                                    lin_row,
                                    ch,
                                    rx0,
                                    ry0,
                                    rx_max,
                                    ry_max,
                                    iw_i,
                                    ih_i,
                                    clamp_edge,
                                    bx.saturating_sub(2),
                                    by.saturating_sub(2),
                                    &wx,
                                    &wy,
                                )
                            };
                            if is_mask {
                                write_mask_pixel(out_fmt, acc[0], dst_px);
                            } else {
                                write_linear_pixel(out_fmt, dst_t, dst_max, acc, dst_px);
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    };

    match region {
        None => Raster::from_tile_fn(ow, oh, out_fmt, None, mon, tile),
        Some((pick, base)) => {
            Raster::from_tiles_picked(ow, oh, out_fmt, None, mon, pick, base, tile)
        }
    }
}

/// 窓 `lin` 上での境界安全な 2 次元分離畳み込み（`bilinear` 2 タップ・`lanczos3` 6 タップ共用）。
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn convolve_window(
    lin: &[f32],
    lin_row: usize,
    ch: usize,
    rx0: i64,
    ry0: i64,
    rx_max: i64,
    ry_max: i64,
    iw_i: i64,
    ih_i: i64,
    clamp_edge: bool,
    x_start: i64,
    y_start: i64,
    wx: &[f32],
    wy: &[f32],
) -> [f32; 4] {
    let mut acc = [0.0f32; 4];
    for (j, &wy_j) in wy.iter().enumerate() {
        let iy = y_start.saturating_add(j as i64);
        let row_off = if clamp_edge {
            let clamped = iy.clamp(0, ih_i - 1);
            debug_assert!(
                (ry0..=ry_max).contains(&clamped),
                "warp y {clamped} outside [{ry0}..={ry_max}]"
            );
            Some((clamped.clamp(ry0, ry_max) - ry0) as usize * lin_row)
        } else if iy >= 0 && iy < ih_i {
            debug_assert!(
                (ry0..=ry_max).contains(&iy),
                "warp y {iy} outside [{ry0}..={ry_max}]"
            );
            Some((iy.clamp(ry0, ry_max) - ry0) as usize * lin_row)
        } else {
            None
        };
        let Some(row_off) = row_off else {
            continue;
        };
        let mut h = [0.0f32; 4];
        for (i, &wx_i) in wx.iter().enumerate() {
            let ix = x_start.saturating_add(i as i64);
            let col = if clamp_edge {
                let clamped = ix.clamp(0, iw_i - 1);
                debug_assert!(
                    (rx0..=rx_max).contains(&clamped),
                    "warp x {clamped} outside [{rx0}..={rx_max}]"
                );
                Some((clamped.clamp(rx0, rx_max) - rx0) as usize * ch)
            } else if ix >= 0 && ix < iw_i {
                debug_assert!(
                    (rx0..=rx_max).contains(&ix),
                    "warp x {ix} outside [{rx0}..={rx_max}]"
                );
                Some((ix.clamp(rx0, rx_max) - rx0) as usize * ch)
            } else {
                None
            };
            if let Some(col) = col {
                let p = &lin[row_off + col..row_off + col + ch];
                for k in 0..ch {
                    h[k] += wx_i * p[k];
                }
            }
        }
        for k in 0..ch {
            acc[k] += wy_j * h[k];
        }
    }
    acc
}

/// 巨大切り出し窓を回避する 0 バイト確保直接参照経路（窓経路と 1 ビット完全一致）。
#[allow(clippy::too_many_arguments)]
fn warp_tile_direct(
    px: &Raster,
    homog: &Homography,
    filter: WarpFilter,
    outside: OutsideFill,
    out_fmt: PixelFormat,
    t: IRect,
    out: &mut [u8],
    out_row: usize,
    in_fmt: PixelFormat,
    palette: Option<&[[u8; 4]]>,
    dec: &[f32],
    dst_t: &linear::Tables,
    src_max: f32,
    dst_max: u32,
    ch: usize,
    iw_i: i64,
    ih_i: i64,
    iw_f: f64,
    ih_f: f64,
    w_cutoff: f64,
    mon: &dyn Monitor,
) -> Result<(), EngineError> {
    let clamp_edge = outside.clamp_edge();
    let is_mask = outside.is_mask();
    let out_bpp = out_fmt.bytes_per_pixel();
    let m = &homog.inv_eval;

    let smooth = match filter {
        WarpFilter::Nearest => {
            out.fill(0);
            for oy in 0..t.h as usize {
                if oy % 32 == 31 && mon.canceled() {
                    return Err(EngineError::Canceled);
                }
                let oy_f = t.y as f64 + oy as f64 + 0.5;
                let row_u = m[0][1] * oy_f + m[0][2];
                let row_v = m[1][1] * oy_f + m[1][2];
                let row_w = m[2][1] * oy_f + m[2][2];
                let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];
                for ox in 0..t.w as usize {
                    let ox_f = t.x as f64 + ox as f64 + 0.5;
                    let Some((sx, sy)) = homog.eval_inv_row(ox_f, row_u, row_v, row_w, w_cutoff)
                    else {
                        continue;
                    };
                    let ix = sx.floor() as i64;
                    let iy = sy.floor() as i64;
                    let (cx, cy) = if clamp_edge {
                        (ix.clamp(0, iw_i - 1), iy.clamp(0, ih_i - 1))
                    } else if ix < 0 || ix >= iw_i || iy < 0 || iy >= ih_i {
                        continue;
                    } else {
                        (ix, iy)
                    };
                    let Some(src_px) = px.pixel(cx as u32, cy as u32) else {
                        continue;
                    };
                    let d = ox * out_bpp;
                    if in_fmt == out_fmt {
                        dst_line[d..d + out_bpp].copy_from_slice(src_px);
                    } else {
                        convert_pixel(
                            in_fmt,
                            palette,
                            src_px,
                            out_fmt,
                            [0, 0, 0],
                            &mut dst_line[d..d + out_bpp],
                        )?;
                    }
                }
            }
            return Ok(());
        }
        WarpFilter::Bilinear => SmoothFilter::Bilinear,
        WarpFilter::Lanczos3 => SmoothFilter::Lanczos3,
    };

    for oy in 0..t.h as usize {
        if oy % 32 == 31 && mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let oy_f = t.y as f64 + oy as f64 + 0.5;
        let row_u = m[0][1] * oy_f + m[0][2];
        let row_v = m[1][1] * oy_f + m[1][2];
        let row_w = m[2][1] * oy_f + m[2][2];
        let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];
        for ox in 0..t.w as usize {
            let ox_f = t.x as f64 + ox as f64 + 0.5;
            let dst_px = &mut dst_line[ox * out_bpp..(ox + 1) * out_bpp];
            let Some((sx, sy)) = homog.eval_inv_row(ox_f, row_u, row_v, row_w, w_cutoff) else {
                dst_px.fill(0);
                continue;
            };
            let acc = match smooth {
                SmoothFilter::Bilinear => {
                    if !clamp_edge && (sx < -1.5 || sx > iw_f + 1.5 || sy < -1.5 || sy > ih_f + 1.5)
                    {
                        dst_px.fill(0);
                        continue;
                    }
                    let (bx, wx0, wx1) = bilinear_weights(sx);
                    let (by, wy0, wy1) = bilinear_weights(sy);
                    if !clamp_edge
                        && (bx.saturating_add(1) < 0
                            || bx >= iw_i
                            || by.saturating_add(1) < 0
                            || by >= ih_i)
                    {
                        dst_px.fill(0);
                        continue;
                    }
                    convolve_direct(
                        px,
                        in_fmt,
                        palette,
                        dec,
                        src_max,
                        is_mask,
                        ch,
                        iw_i,
                        ih_i,
                        clamp_edge,
                        bx,
                        by,
                        &[wx0, wx1],
                        &[wy0, wy1],
                    )?
                }
                SmoothFilter::Lanczos3 => {
                    if !clamp_edge && (sx < -3.5 || sx > iw_f + 3.5 || sy < -3.5 || sy > ih_f + 3.5)
                    {
                        dst_px.fill(0);
                        continue;
                    }
                    let (bx, wx) = lanczos3_weights(sx);
                    let (by, wy) = lanczos3_weights(sy);
                    if !clamp_edge
                        && (bx.saturating_add(3) < 0
                            || bx.saturating_sub(2) >= iw_i
                            || by.saturating_add(3) < 0
                            || by.saturating_sub(2) >= ih_i)
                    {
                        dst_px.fill(0);
                        continue;
                    }
                    convolve_direct(
                        px,
                        in_fmt,
                        palette,
                        dec,
                        src_max,
                        is_mask,
                        ch,
                        iw_i,
                        ih_i,
                        clamp_edge,
                        bx.saturating_sub(2),
                        by.saturating_sub(2),
                        &wx,
                        &wy,
                    )?
                }
            };
            if is_mask {
                write_mask_pixel(out_fmt, acc[0], dst_px);
            } else {
                write_linear_pixel(out_fmt, dst_t, dst_max, acc, dst_px);
            }
        }
    }
    Ok(())
}

/// 入力 [`Raster`] の 1 画素を直接読んで畳む 2 次元分離畳み込み（窓経路と 1 ビット完全一致）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn convolve_direct(
    px: &Raster,
    in_fmt: PixelFormat,
    palette: Option<&[[u8; 4]]>,
    dec: &[f32],
    src_max: f32,
    is_mask: bool,
    ch: usize,
    iw_i: i64,
    ih_i: i64,
    clamp_edge: bool,
    x_start: i64,
    y_start: i64,
    wx: &[f32],
    wy: &[f32],
) -> Result<[f32; 4], EngineError> {
    let mut acc = [0.0f32; 4];
    for (j, &wy_j) in wy.iter().enumerate() {
        let iy = y_start.saturating_add(j as i64);
        let cy = if clamp_edge {
            iy.clamp(0, ih_i - 1) as u32
        } else if iy >= 0 && iy < ih_i {
            iy as u32
        } else {
            continue;
        };
        let mut h = [0.0f32; 4];
        for (i, &wx_i) in wx.iter().enumerate() {
            let ix = x_start.saturating_add(i as i64);
            let cx = if clamp_edge {
                ix.clamp(0, iw_i - 1) as u32
            } else if ix >= 0 && ix < iw_i {
                ix as u32
            } else {
                continue;
            };
            let Some(raw_px) = px.pixel(cx, cy) else {
                continue;
            };
            let p = if is_mask {
                [decode_mask_single(in_fmt, raw_px)?, 0.0, 0.0, 0.0]
            } else {
                decode_linear_single(in_fmt, palette, dec, src_max, raw_px)?
            };
            for k in 0..ch {
                h[k] += wx_i * p[k];
            }
        }
        for k in 0..ch {
            acc[k] += wy_j * h[k];
        }
    }
    Ok(acc)
}

#[inline]
fn decode_mask_single(in_fmt: PixelFormat, raw_px: &[u8]) -> Result<f32, EngineError> {
    match in_fmt {
        PixelFormat::Gray8 => Ok(f32::from(raw_px[0]) / 255.0),
        PixelFormat::Gray16 => Ok(f32::from(u16::from_le_bytes([raw_px[0], raw_px[1]])) / 65_535.0),
        _ => Err(EngineError::Internal(
            "マスク補間は Gray8 / Gray16 専用です".into(),
        )),
    }
}

#[inline]
fn decode_linear_single(
    in_fmt: PixelFormat,
    palette: Option<&[[u8; 4]]>,
    dec: &[f32],
    src_max: f32,
    p: &[u8],
) -> Result<[f32; 4], EngineError> {
    match in_fmt {
        PixelFormat::Rgb8 => Ok([
            dec[usize::from(p[0])],
            dec[usize::from(p[1])],
            dec[usize::from(p[2])],
            1.0,
        ]),
        PixelFormat::Rgba8 => {
            let a = f32::from(p[3]) / src_max;
            Ok([
                dec[usize::from(p[0])] * a,
                dec[usize::from(p[1])] * a,
                dec[usize::from(p[2])] * a,
                a,
            ])
        }
        PixelFormat::Rgb16 => Ok([
            dec[usize::from(u16::from_le_bytes([p[0], p[1]]))],
            dec[usize::from(u16::from_le_bytes([p[2], p[3]]))],
            dec[usize::from(u16::from_le_bytes([p[4], p[5]]))],
            1.0,
        ]),
        PixelFormat::Rgba16 => {
            let a = f32::from(u16::from_le_bytes([p[6], p[7]])) / src_max;
            Ok([
                dec[usize::from(u16::from_le_bytes([p[0], p[1]]))] * a,
                dec[usize::from(u16::from_le_bytes([p[2], p[3]]))] * a,
                dec[usize::from(u16::from_le_bytes([p[4], p[5]]))] * a,
                a,
            ])
        }
        PixelFormat::Gray8 => Ok([dec[usize::from(p[0])], 1.0, 0.0, 0.0]),
        PixelFormat::GrayA8 => {
            let a = f32::from(p[1]) / src_max;
            Ok([dec[usize::from(p[0])] * a, a, 0.0, 0.0])
        }
        PixelFormat::Gray16 => Ok([
            dec[usize::from(u16::from_le_bytes([p[0], p[1]]))],
            1.0,
            0.0,
            0.0,
        ]),
        PixelFormat::GrayA16 => {
            let a = f32::from(u16::from_le_bytes([p[2], p[3]])) / src_max;
            Ok([
                dec[usize::from(u16::from_le_bytes([p[0], p[1]]))] * a,
                a,
                0.0,
                0.0,
            ])
        }
        PixelFormat::Indexed8 => {
            let colors =
                palette.ok_or_else(|| EngineError::Internal("パレットがありません".into()))?;
            let c = colors.get(usize::from(p[0])).ok_or_else(|| {
                EngineError::Internal("パレットにない番号の画素があります".into())
            })?;
            let a = f32::from(c[3]) / src_max;
            Ok([
                dec[usize::from(c[0])] * a,
                dec[usize::from(c[1])] * a,
                dec[usize::from(c[2])] * a,
                a,
            ])
        }
    }
}

/// `try_reserve_exact` で 0 初期化バッファを確保する（確保失敗は `EngineError::Limit`）。
pub(crate) fn alloc_vec<T: Clone>(len: usize, val: T) -> Result<Vec<T>, EngineError> {
    let mut v = Vec::new();
    let bytes = len.saturating_mul(std::mem::size_of::<T>());
    v.try_reserve_exact(len)
        .map_err(|_| EngineError::Limit(format!("{bytes} バイトを確保できません")))?;
    v.resize(len, val);
    Ok(v)
}

/// 連続座標 `coord` に対する `lanczos3` の 1 軸 6 タップの重み（`docs/editing.md` §19.5・§24.1 凍結式）。
///
/// 画素 `base - 2 ..= base + 3` の 6 タップに対応する正規化済み `f32` 重み（和 1.0）を返す。
/// - `u = coord - 0.5`、`base = floor(u)`、`f = u - base`。IEEE 754 丸めで `u ∈ [-2^-53, 0)` のとき
///   `f == 1.0` となる特異点は `base += 1; f = 0` に正規化する。
/// - `f > 0.5` のときは `g = 1 - f ∈ [0, 0.5]` で計算してから 6 要素を逆順反転し、
///   `f → 1` 近傍の桁落ちを根絶するとともに左右対称性をビット単位で保証する。
/// - `g ≤ 1e-15` のときは `0/0 = NaN` を防ぎ中心タップ 1 点へ厳密収束させる。
pub(crate) fn lanczos3_weights(coord: f64) -> (i64, [f32; 6]) {
    let u = coord - 0.5;
    let mut base_f = u.floor();
    let mut f = u - base_f;
    if f >= 1.0 {
        base_f += 1.0;
        f = 0.0;
    }
    let base = base_f as i64;
    let flip = f > 0.5;
    let g = if flip { 1.0 - f } else { f };
    if g <= 1e-15 {
        let mut w = [0.0f32; 6];
        w[if flip { 3 } else { 2 }] = 1.0;
        return (base, w);
    }
    const SQRT3_HALF: f64 = 0.866_025_403_784_438_6; // √3 / 2
    let pi_g = std::f64::consts::PI * g;
    let pi_g3 = pi_g / 3.0;
    let s1 = math::sin(pi_g);
    let s3 = math::sin(pi_g3);
    let c3 = math::cos(pi_g3);
    let hc3 = SQRT3_HALF * c3;
    let half_s3 = 0.5 * s3;
    // m ∈ {-2, -1, 0, 1, 2, 3}、距離 d = m - g。定数 3/π² は正規化で約分されるため省略して凍結。
    let num = [
        (-s1) * (-hc3 + half_s3),
        s1 * (-hc3 - half_s3),
        (-s1) * (-s3),
        s1 * (hc3 - half_s3),
        (-s1) * (hc3 + half_s3),
        s1 * s3,
    ];
    let mut raw = [0.0f64; 6];
    let mut sum = 0.0f64;
    for (idx, m) in (-2..=3).enumerate() {
        let d = f64::from(m) - g;
        let v = num[idx] / (d * d);
        raw[idx] = v;
        sum += v;
    }
    let mut w = [0.0f32; 6];
    for i in 0..6 {
        w[i] = (raw[i] / sum) as f32;
    }
    if flip {
        w.reverse();
    }
    (base, w)
}

/// 連続座標 `coord` に対する `bilinear` の 1 軸 2 タップ分解（画素 `base`・`base + 1` と重み `[1 - f, f]`）。
#[inline]
pub(crate) fn bilinear_weights(coord: f64) -> (i64, f32, f32) {
    let u = coord - 0.5;
    let mut base_f = u.floor();
    let mut f = u - base_f;
    if f >= 1.0 {
        base_f += 1.0;
        f = 0.0;
    }
    (base_f as i64, (1.0 - f) as f32, f as f32)
}

#[inline]
pub(crate) fn clamp01(x: f32) -> f32 {
    if x > 1.0 {
        1.0
    } else if x >= 0.0 {
        x
    } else {
        0.0
    }
}

/// 入力矩形 `raw` を線形光乗算済み `f32`（`ch = 2` または `4`）へ展開する（形式特化・ビット一致）。
pub(crate) fn decode_to_linear(
    in_fmt: PixelFormat,
    palette: Option<&[[u8; 4]]>,
    dec: &[f32],
    src_max: f32,
    raw: &[u8],
    lin: &mut [f32],
) -> Result<(), EngineError> {
    match in_fmt {
        PixelFormat::Rgb8 => {
            for (p, l) in raw
                .as_chunks::<3>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<4>().0.iter_mut())
            {
                l[0] = dec[usize::from(p[0])];
                l[1] = dec[usize::from(p[1])];
                l[2] = dec[usize::from(p[2])];
                l[3] = 1.0;
            }
        }
        PixelFormat::Rgba8 => {
            for (p, l) in raw
                .as_chunks::<4>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<4>().0.iter_mut())
            {
                let a = f32::from(p[3]) / src_max;
                l[0] = dec[usize::from(p[0])] * a;
                l[1] = dec[usize::from(p[1])] * a;
                l[2] = dec[usize::from(p[2])] * a;
                l[3] = a;
            }
        }
        PixelFormat::Rgb16 => {
            for (p, l) in raw
                .as_chunks::<6>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<4>().0.iter_mut())
            {
                l[0] = dec[usize::from(u16::from_le_bytes([p[0], p[1]]))];
                l[1] = dec[usize::from(u16::from_le_bytes([p[2], p[3]]))];
                l[2] = dec[usize::from(u16::from_le_bytes([p[4], p[5]]))];
                l[3] = 1.0;
            }
        }
        PixelFormat::Rgba16 => {
            for (p, l) in raw
                .as_chunks::<8>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<4>().0.iter_mut())
            {
                let a = f32::from(u16::from_le_bytes([p[6], p[7]])) / src_max;
                l[0] = dec[usize::from(u16::from_le_bytes([p[0], p[1]]))] * a;
                l[1] = dec[usize::from(u16::from_le_bytes([p[2], p[3]]))] * a;
                l[2] = dec[usize::from(u16::from_le_bytes([p[4], p[5]]))] * a;
                l[3] = a;
            }
        }
        PixelFormat::Gray8 => {
            for (&p, l) in raw.iter().zip(lin.as_chunks_mut::<2>().0.iter_mut()) {
                l[0] = dec[usize::from(p)];
                l[1] = 1.0;
            }
        }
        PixelFormat::GrayA8 => {
            for (p, l) in raw
                .as_chunks::<2>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<2>().0.iter_mut())
            {
                let a = f32::from(p[1]) / src_max;
                l[0] = dec[usize::from(p[0])] * a;
                l[1] = a;
            }
        }
        PixelFormat::Gray16 => {
            for (p, l) in raw
                .as_chunks::<2>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<2>().0.iter_mut())
            {
                l[0] = dec[usize::from(u16::from_le_bytes([p[0], p[1]]))];
                l[1] = 1.0;
            }
        }
        PixelFormat::GrayA16 => {
            for (p, l) in raw
                .as_chunks::<4>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<2>().0.iter_mut())
            {
                let a = f32::from(u16::from_le_bytes([p[2], p[3]])) / src_max;
                l[0] = dec[usize::from(u16::from_le_bytes([p[0], p[1]]))] * a;
                l[1] = a;
            }
        }
        PixelFormat::Indexed8 => {
            let colors =
                palette.ok_or_else(|| EngineError::Internal("パレットがありません".into()))?;
            for (&idx, l) in raw.iter().zip(lin.as_chunks_mut::<4>().0.iter_mut()) {
                let c = colors.get(usize::from(idx)).ok_or_else(|| {
                    EngineError::Internal("パレットにない番号の画素があります".into())
                })?;
                let a = f32::from(c[3]) / src_max;
                l[0] = dec[usize::from(c[0])] * a;
                l[1] = dec[usize::from(c[1])] * a;
                l[2] = dec[usize::from(c[2])] * a;
                l[3] = a;
            }
        }
    }
    Ok(())
}

/// マスク入力矩形 `raw`（`Gray8` / `Gray16`）を sRGB 伝達関数に通さず直接線形カバレッジ `f32`（1 チャンネル）へ展開する。
pub(crate) fn decode_mask_to_linear(
    in_fmt: PixelFormat,
    raw: &[u8],
    lin: &mut [f32],
) -> Result<(), EngineError> {
    match in_fmt {
        PixelFormat::Gray8 => {
            for (&p, l) in raw.iter().zip(lin.iter_mut()) {
                *l = f32::from(p) / 255.0;
            }
            Ok(())
        }
        PixelFormat::Gray16 => {
            for (p, l) in raw.as_chunks::<2>().0.iter().zip(lin.iter_mut()) {
                *l = f32::from(u16::from_le_bytes([p[0], p[1]])) / 65_535.0;
            }
            Ok(())
        }
        _ => Err(EngineError::Internal(
            "マスク補間は Gray8 / Gray16 専用です".into(),
        )),
    }
}

#[inline]
pub(crate) fn bilinear_inner_4(
    r0: &[f32],
    r1: &[f32],
    lx0: usize,
    wx0: f32,
    wx1: f32,
    wy0: f32,
    wy1: f32,
) -> [f32; 4] {
    let p00 = &r0[lx0..lx0 + 4];
    let p01 = &r0[lx0 + 4..lx0 + 8];
    let p10 = &r1[lx0..lx0 + 4];
    let p11 = &r1[lx0 + 4..lx0 + 8];
    let mut acc = [0.0f32; 4];
    for k in 0..4 {
        let h0 = wx0 * p00[k] + wx1 * p01[k];
        let h1 = wx0 * p10[k] + wx1 * p11[k];
        acc[k] = wy0 * h0 + wy1 * h1;
    }
    acc
}

#[inline]
pub(crate) fn bilinear_inner_2(
    r0: &[f32],
    r1: &[f32],
    lx0: usize,
    wx0: f32,
    wx1: f32,
    wy0: f32,
    wy1: f32,
) -> [f32; 4] {
    let h00 = wx0 * r0[lx0] + wx1 * r0[lx0 + 2];
    let h10 = wx0 * r1[lx0] + wx1 * r1[lx0 + 2];
    let h01 = wx0 * r0[lx0 + 1] + wx1 * r0[lx0 + 3];
    let h11 = wx0 * r1[lx0 + 1] + wx1 * r1[lx0 + 3];
    [wy0 * h00 + wy1 * h10, wy0 * h01 + wy1 * h11, 0.0, 0.0]
}

#[inline]
pub(crate) fn bilinear_inner_1(
    r0: &[f32],
    r1: &[f32],
    lx0: usize,
    wx0: f32,
    wx1: f32,
    wy0: f32,
    wy1: f32,
) -> f32 {
    let h0 = wx0 * r0[lx0] + wx1 * r0[lx0 + 1];
    let h1 = wx0 * r1[lx0] + wx1 * r1[lx0 + 1];
    wy0 * h0 + wy1 * h1
}

#[inline]
pub(crate) fn lanczos3_inner_4(
    lin: &[f32],
    lin_row: usize,
    lx_start: usize,
    ly_start: usize,
    wx: &[f32; 6],
    wy: &[f32; 6],
) -> [f32; 4] {
    let mut acc = [0.0f32; 4];
    for (j, &wy_j) in wy.iter().enumerate() {
        let r = &lin[(ly_start + j) * lin_row + lx_start..];
        let mut h = [0.0f32; 4];
        for (i, &wx_i) in wx.iter().enumerate() {
            let p = &r[i * 4..i * 4 + 4];
            h[0] += wx_i * p[0];
            h[1] += wx_i * p[1];
            h[2] += wx_i * p[2];
            h[3] += wx_i * p[3];
        }
        acc[0] += wy_j * h[0];
        acc[1] += wy_j * h[1];
        acc[2] += wy_j * h[2];
        acc[3] += wy_j * h[3];
    }
    acc
}

#[inline]
pub(crate) fn lanczos3_inner_2(
    lin: &[f32],
    lin_row: usize,
    lx_start: usize,
    ly_start: usize,
    wx: &[f32; 6],
    wy: &[f32; 6],
) -> [f32; 4] {
    let mut acc = [0.0f32; 4];
    for (j, &wy_j) in wy.iter().enumerate() {
        let r = &lin[(ly_start + j) * lin_row + lx_start..];
        let mut h0 = 0.0f32;
        let mut h1 = 0.0f32;
        for (i, &wx_i) in wx.iter().enumerate() {
            let o = i * 2;
            h0 += wx_i * r[o];
            h1 += wx_i * r[o + 1];
        }
        acc[0] += wy_j * h0;
        acc[1] += wy_j * h1;
    }
    acc
}

#[inline]
pub(crate) fn lanczos3_inner_1(
    lin: &[f32],
    lin_row: usize,
    lx_start: usize,
    ly_start: usize,
    wx: &[f32; 6],
    wy: &[f32; 6],
) -> f32 {
    let mut acc = 0.0f32;
    for (j, &wy_j) in wy.iter().enumerate() {
        let r = &lin[(ly_start + j) * lin_row + lx_start..];
        let mut h0 = 0.0f32;
        for (i, &wx_i) in wx.iter().enumerate() {
            h0 += wx_i * r[i];
        }
        acc += wy_j * h0;
    }
    acc
}

/// 線形光乗算済み畳み込み結果 `acc` を出力画素バイト列へ符号化する（形式特化・ビット一致）。
#[inline]
pub(crate) fn write_linear_pixel(
    out_fmt: PixelFormat,
    dst_t: &linear::Tables,
    dst_max: u32,
    acc: [f32; 4],
    dst_px: &mut [u8],
) {
    match out_fmt {
        PixelFormat::Rgb8 => {
            let a = clamp01(acc[3]);
            if a > 0.0 {
                dst_px[0] = dst_t.encode(clamp01(acc[0] / a)) as u8;
                dst_px[1] = dst_t.encode(clamp01(acc[1] / a)) as u8;
                dst_px[2] = dst_t.encode(clamp01(acc[2] / a)) as u8;
            } else {
                dst_px[0] = 0;
                dst_px[1] = 0;
                dst_px[2] = 0;
            }
        }
        PixelFormat::Rgba8 => {
            let a = clamp01(acc[3]);
            if a > 0.0 {
                dst_px[0] = dst_t.encode(clamp01(acc[0] / a)) as u8;
                dst_px[1] = dst_t.encode(clamp01(acc[1] / a)) as u8;
                dst_px[2] = dst_t.encode(clamp01(acc[2] / a)) as u8;
                dst_px[3] = ((a * dst_max as f32 + 0.5) as u32).min(dst_max) as u8;
            } else {
                dst_px.fill(0);
            }
        }
        PixelFormat::Rgb16 => {
            let a = clamp01(acc[3]);
            if a > 0.0 {
                let r = dst_t.encode(clamp01(acc[0] / a)) as u16;
                let g = dst_t.encode(clamp01(acc[1] / a)) as u16;
                let b = dst_t.encode(clamp01(acc[2] / a)) as u16;
                dst_px[0..2].copy_from_slice(&r.to_le_bytes());
                dst_px[2..4].copy_from_slice(&g.to_le_bytes());
                dst_px[4..6].copy_from_slice(&b.to_le_bytes());
            } else {
                dst_px.fill(0);
            }
        }
        PixelFormat::Rgba16 => {
            let a = clamp01(acc[3]);
            if a > 0.0 {
                let r = dst_t.encode(clamp01(acc[0] / a)) as u16;
                let g = dst_t.encode(clamp01(acc[1] / a)) as u16;
                let b = dst_t.encode(clamp01(acc[2] / a)) as u16;
                let av = ((a * dst_max as f32 + 0.5) as u32).min(dst_max) as u16;
                dst_px[0..2].copy_from_slice(&r.to_le_bytes());
                dst_px[2..4].copy_from_slice(&g.to_le_bytes());
                dst_px[4..6].copy_from_slice(&b.to_le_bytes());
                dst_px[6..8].copy_from_slice(&av.to_le_bytes());
            } else {
                dst_px.fill(0);
            }
        }
        PixelFormat::Gray8 => {
            let a = clamp01(acc[1]);
            dst_px[0] = if a > 0.0 {
                dst_t.encode(clamp01(acc[0] / a)) as u8
            } else {
                0
            };
        }
        PixelFormat::GrayA8 => {
            let a = clamp01(acc[1]);
            if a > 0.0 {
                dst_px[0] = dst_t.encode(clamp01(acc[0] / a)) as u8;
                dst_px[1] = ((a * dst_max as f32 + 0.5) as u32).min(dst_max) as u8;
            } else {
                dst_px[0] = 0;
                dst_px[1] = 0;
            }
        }
        PixelFormat::Gray16 => {
            let a = clamp01(acc[1]);
            let y = if a > 0.0 {
                dst_t.encode(clamp01(acc[0] / a)) as u16
            } else {
                0
            };
            dst_px[0..2].copy_from_slice(&y.to_le_bytes());
        }
        PixelFormat::GrayA16 => {
            let a = clamp01(acc[1]);
            if a > 0.0 {
                let y = dst_t.encode(clamp01(acc[0] / a)) as u16;
                let av = ((a * dst_max as f32 + 0.5) as u32).min(dst_max) as u16;
                dst_px[0..2].copy_from_slice(&y.to_le_bytes());
                dst_px[2..4].copy_from_slice(&av.to_le_bytes());
            } else {
                dst_px.fill(0);
            }
        }
        PixelFormat::Indexed8 => {
            dst_px.fill(0);
        }
    }
}

/// マスク線形カバレッジ畳み込み結果 `v ∈ [0, 1]` を `Gray8` / `Gray16` へ直接線形量子化する。
#[inline]
pub(crate) fn write_mask_pixel(out_fmt: PixelFormat, v: f32, dst_px: &mut [u8]) {
    let c = clamp01(v);
    match out_fmt {
        PixelFormat::Gray8 => {
            dst_px[0] = ((c * 255.0 + 0.5) as u32).min(255) as u8;
        }
        PixelFormat::Gray16 => {
            let y = ((c * 65_535.0 + 0.5) as u32).min(65_535) as u16;
            dst_px[0..2].copy_from_slice(&y.to_le_bytes());
        }
        _ => dst_px.fill(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::NoMonitor;
    use crate::testgen::InputGen;
    use crate::value::Value;

    #[test]
    fn validate_quad_accepts_convex_and_mirrored_and_rejects_degenerate() {
        // 通常の凸四角形・鏡像反転凸四角形は受理
        assert!(validate_quad(&UNIT_QUAD, -4.0, 5.0, "corners").is_ok());
        assert!(
            validate_quad(
                &[[1.0, 0.0], [0.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
                -4.0,
                5.0,
                "corners"
            )
            .is_ok()
        );
        // 凹・自己交差・3 点共線・極短辺・範囲外・非有限は拒否
        assert!(
            validate_quad(
                &[[0.0, 0.0], [1.0, 0.0], [0.25, 0.25], [0.0, 1.0]],
                -4.0,
                5.0,
                "corners"
            )
            .is_err()
        );
        assert!(
            validate_quad(
                &[[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
                -4.0,
                5.0,
                "corners"
            )
            .is_err()
        );
        assert!(
            validate_quad(
                &[[0.0, 0.0], [0.5, 0.0], [1.0, 0.0], [0.0, 1.0]],
                -4.0,
                5.0,
                "corners"
            )
            .is_err()
        );
        assert!(
            validate_quad(
                &[[0.0, 0.0], [5e-5, 0.0], [1.0, 1.0], [0.0, 1.0]],
                -4.0,
                5.0,
                "corners"
            )
            .is_err()
        );
        assert!(
            validate_quad(
                &[[-4.1, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
                -4.0,
                5.0,
                "corners"
            )
            .is_err()
        );
        assert!(
            validate_quad(
                &[[f64::NAN, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
                -4.0,
                5.0,
                "corners"
            )
            .is_err()
        );
    }

    #[test]
    fn homography_fast_safe_and_direct_paths_are_bit_identical() {
        let Value::Image(img) = (InputGen::Noise {
            w: 120,
            h: 90,
            fmt: PixelFormat::Rgba8,
            seed: 901,
        })
        .generate()
        .unwrap() else {
            panic!();
        };
        let q = [[10.0, 5.0], [115.0, 12.0], [105.0, 88.0], [4.0, 79.0]];
        let homog = Homography::from_forward_quad(&q, 120.0, 90.0).unwrap();
        for filter in [
            WarpFilter::Nearest,
            WarpFilter::Bilinear,
            WarpFilter::Lanczos3,
        ] {
            for outside in [OutsideFill::Transparent, OutsideFill::Clamp] {
                let fast = warp_homography_raster(
                    &img.px,
                    homog,
                    filter,
                    outside,
                    120,
                    90,
                    PixelFormat::Rgba8,
                    &NoMonitor,
                    None,
                    false,
                    false,
                )
                .unwrap();
                let safe = warp_homography_raster(
                    &img.px,
                    homog,
                    filter,
                    outside,
                    120,
                    90,
                    PixelFormat::Rgba8,
                    &NoMonitor,
                    None,
                    true,
                    false,
                )
                .unwrap();
                let direct = warp_homography_raster(
                    &img.px,
                    homog,
                    filter,
                    outside,
                    120,
                    90,
                    PixelFormat::Rgba8,
                    &NoMonitor,
                    None,
                    false,
                    true,
                )
                .unwrap();
                assert_eq!(fast, safe, "fast vs safe: {filter:?} {outside:?}");
                assert_eq!(fast, direct, "fast vs direct: {filter:?} {outside:?}");
            }
        }
    }

    #[test]
    fn huge_coords_near_vanishing_line_and_i64_saturation_clamp_safely() {
        // 2×2 画像：左列は暗色 [10, 20, 30]、右列は明色 [200, 210, 220]
        let rows = [
            10u8, 20, 30, 200, 210, 220, // y = 0
            10, 20, 30, 200, 210, 220, // y = 1
        ];
        let src = Raster::from_rows(2, 2, PixelFormat::Rgb8, None, &rows).unwrap();

        // 1. 消失線直前（w が 1e-6 * w_c をわずかに上回り |sx| > i32::MAX になるケース）の 3 経路完全一致
        let inv_huge_32 = [[1.0e5, 0.0, -1.0e5], [0.0, 1.0, 0.0], [0.0, 0.0, 2.0e-6]];
        let homog_huge_32 = Homography {
            inv_eval: inv_huge_32,
            eval_scale_x: 2.0,
            eval_scale_y: 2.0,
            inv_px: [
                [inv_huge_32[0][0] * 2.0, 0.0, inv_huge_32[0][2] * 2.0],
                [0.0, 2.0, 0.0],
                inv_huge_32[2],
            ],
            inv_w_center: 1.0,
            fwd_px: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            fwd_w_center: 1.0,
        };
        let (sx0, _) = homog_huge_32.eval_inv(0.5, 0.5).unwrap();
        let (sx1, _) = homog_huge_32.eval_inv(1.5, 0.5).unwrap();
        assert!(sx0.abs() > f64::from(i32::MAX), "sx0={sx0}");
        assert!(sx1.abs() > f64::from(i32::MAX), "sx1={sx1}");
        for filter in [
            WarpFilter::Nearest,
            WarpFilter::Bilinear,
            WarpFilter::Lanczos3,
        ] {
            for outside in [OutsideFill::Transparent, OutsideFill::Clamp] {
                let out_fmt = if outside == OutsideFill::Transparent {
                    PixelFormat::Rgba8
                } else {
                    PixelFormat::Rgb8
                };
                let fast = warp_homography_raster(
                    &src,
                    homog_huge_32,
                    filter,
                    outside,
                    4,
                    2,
                    out_fmt,
                    &NoMonitor,
                    None,
                    false,
                    false,
                )
                .unwrap();
                let safe = warp_homography_raster(
                    &src,
                    homog_huge_32,
                    filter,
                    outside,
                    4,
                    2,
                    out_fmt,
                    &NoMonitor,
                    None,
                    true,
                    false,
                )
                .unwrap();
                let direct = warp_homography_raster(
                    &src,
                    homog_huge_32,
                    filter,
                    outside,
                    4,
                    2,
                    out_fmt,
                    &NoMonitor,
                    None,
                    false,
                    true,
                )
                .unwrap();
                assert_eq!(fast, safe, "huge32 fast vs safe: {filter:?} {outside:?}");
                assert_eq!(
                    fast, direct,
                    "huge32 fast vs direct: {filter:?} {outside:?}"
                );
            }
        }

        // 2. i64::MIN / i64::MAX 飽和境界（|sx| >= 1e25）：デバッグオーバーフローせず正しい端へクランプされる
        let inv_sat = [[2.0e25, 0.0, -2.0e25], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let homog_sat = Homography {
            inv_eval: inv_sat,
            eval_scale_x: 1.0,
            eval_scale_y: 1.0,
            inv_px: inv_sat,
            inv_w_center: 1.0,
            fwd_px: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            fwd_w_center: 1.0,
        };
        // ox = 0 (中心 0.5) → sx = -1e25 (i64::MIN 飽和 → 左端 [10,20,30])
        // ox = 1 (中心 1.5) → sx = +1e25 (i64::MAX 飽和 → 右端 [200,210,220])
        for filter in [
            WarpFilter::Nearest,
            WarpFilter::Bilinear,
            WarpFilter::Lanczos3,
        ] {
            for (force_safe, force_direct) in [(false, false), (true, false), (false, true)] {
                let out = warp_homography_raster(
                    &src,
                    homog_sat,
                    filter,
                    OutsideFill::Clamp,
                    2,
                    2,
                    PixelFormat::Rgb8,
                    &NoMonitor,
                    None,
                    force_safe,
                    force_direct,
                )
                .unwrap();
                assert_eq!(
                    out.pixel(0, 0).unwrap(),
                    &[10, 20, 30],
                    "i64::MIN が左端へ正しくクランプされる ({filter:?}, {force_safe}, {force_direct})"
                );
                assert_eq!(
                    out.pixel(1, 0).unwrap(),
                    &[200, 210, 220],
                    "i64::MAX が右端へ正しくクランプされる ({filter:?}, {force_safe}, {force_direct})"
                );
            }
        }
    }
}
