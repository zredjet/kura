//! `image.warp` v1：制御格子ワープ（区分双 3 次 Catmull-Rom → 双 3 次 Bézier 厳密凸包。M24 段 2。docs/editing.md §24.3）。
//!
//! - 制御格子 `cols × rows`（各 `1..=8`、既定 `3×3`）の `(cols + 1) × (rows + 1)` 制御点（正規化座標 `[-4.0, 5.0]`）を
//!   線形反射外挿で拡張し、横→縦の 1D Catmull-Rom → 3 次 Bézier 閉形式変換で各セル等価な双 3 次 Bézier 16 制御点
//!   $B_{r,s}$ を算出する（Catmull-Rom の 1/8 オーバーシュートを凸包へ厳密包含）。
//! - 総分割数基準（等倍 `previewLevel == 0` は `64`、レベル `k >= 1` は `32`）でセルあたり分割数
//!   $S_x = \max(4, \lceil N_{\text{tot}} / \text{cols} \rceil),\; S_y = \max(4, \lceil N_{\text{tot}} / \text{rows} \rceil)$
//!   を凍結し、固定対角線（左上–右下）の細分化三角メッシュを厳密昇順 `(cell_y, cell_x, sub_y, sub_x, tri)` で
//!   `256×256` 出力タイルバケット（CSR 形式、上限超過時は 0 バイト直接走査）へ登録する。
//! - 逆写像は重心座標 $\lambda_0, \lambda_1, \lambda_2 \ge -10^{-9}$ の昇順最後優先 z-order（逆順走査の先頭優先と 1 ビット同一）で
//!   1 三角形を一意選択し、所属セルの双 3 次 Bézier $F(s, t)$ に対する固定回数（等倍 2 回・レベル `k >= 1` は 1 回）の
//!   2×2 Newton 精密化（特異・過大ステップ時はその反復を棄却して直前受理解で打ち切り、毎回三角形局所外接矩形
//!   `±margin` と `[0, 1]²` の共通部分へクランプ）を経て、`imaging::warp` の共有線形光畳み込みカーネルで描く。
//! - 本番コードでは OS `libm`・`mul_add`・`HashMap`・`unreachable!()`・`unwrap()`・`expect()`・`panic!` を一切使わず、
//!   全確保を `try_reserve_exact`・全タップ座標を `i64` 飽和演算で行う。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::geom::{IPoint, IRect, Size};
use crate::imaging::convert::convert_pixel;
use crate::imaging::linear;
use crate::imaging::pixels::{channel_max, is_16, is_gray, with_alpha};
use crate::imaging::resample::smooth_format;
use crate::imaging::warp::{
    MAX_WINDOW_PIXELS, OutsideFill, SmoothFilter, TransformCanvas, WarpFilter, alloc_vec,
    bilinear_inner_1, bilinear_inner_2, bilinear_inner_4, bilinear_weights, convolve_direct,
    decode_mask_to_linear, decode_to_linear, homography_work_bytes, is_mask_format,
    lanczos3_inner_1, lanczos3_inner_2, lanczos3_inner_4, lanczos3_weights, write_linear_pixel,
    write_mask_pixel,
};
use crate::mapping::{SpaceMap, TimeMap};
use crate::math;
use crate::monitor::{Monitor, NoMonitor};
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::image::transform::check_preview_bounds;
use crate::ops::util::{bad_param, image_of, param_issue, warn_assumed_linear};
use crate::render::preview::{MAX_LEVEL, Preview, scale_len, scale_point};
use crate::render::region::{
    Area, FrameTiles, Reach, Tiles, WarpReachData, WarpReachTri, base_image, exact_image_size,
    pick_of,
};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::{Image, PixelFormat, Raster, TILE, Value};

/// 制御格子の列数・行数の下限。
pub const WARP_GRID_MIN: u8 = 1;
/// 制御格子の列数・行数の上限。
pub const WARP_GRID_MAX: u8 = 8;
/// 制御点正規化座標の許容下限。
pub const WARP_COORD_MIN: f64 = -4.0;
/// 制御点正規化座標の許容上限。
pub const WARP_COORD_MAX: f64 = 5.0;

/// 等倍（`previewLevel == 0`）の総分割数基準（docs/editing.md §24.3）。
const SUBDIV_TOTAL_FULL: u32 = 64;
/// プレビューレベル（`previewLevel >= 1`）の総分割数基準（docs/editing.md §24.3）。
const SUBDIV_TOTAL_PREVIEW: u32 = 32;
/// セルあたり最小分割数。
const SUBDIV_CELL_MIN: u32 = 4;
/// CSR タイルバケット総要素数の上限（`2,097,152 × 4 B = 8 MiB`）。超過時は 0 バイト直接走査へ自動切替する。
const MAX_BUCKET_ENTRIES: usize = 2_097_152;
/// 重心座標の包含許容差（docs/editing.md §24.3）。
const BARY_EPS: f64 = -1e-9;

/// 指定した列数・行数（`1..=8`）の厳密均一制御格子 `[i / cols, j / rows]` を生成する（行優先）。
pub fn uniform_warp_grid(cols: u8, rows: u8) -> Vec<[f64; 2]> {
    let cols = cols.clamp(WARP_GRID_MIN, WARP_GRID_MAX);
    let rows = rows.clamp(WARP_GRID_MIN, WARP_GRID_MAX);
    let nc = usize::from(cols) + 1;
    let nr = usize::from(rows) + 1;
    let cf = f64::from(cols);
    let rf = f64::from(rows);
    let mut pts = Vec::with_capacity(nc * nr);
    for j in 0..nr {
        let y = j as f64 / rf;
        for i in 0..nc {
            let x = i as f64 / cf;
            pts.push([x, y]);
        }
    }
    pts
}

/// 画面側プリセット用の純粋ワープ形状種別（文書には標準 `cols`/`rows`/`points` のみを保存する。docs/editing.md §24.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarpPreset {
    /// アーチ（放物線状の曲げ）。
    Arch,
    /// フラグ（正弦波の上下うねり）。
    Flag,
    /// 膨らみ（中心からの放射膨張・収縮）。
    Bulge,
    /// 魚眼（外枠を保ちつつ中心付近を強く膨張・収縮）。
    Fisheye,
    /// 波（縦横 2 軸の穏やかな正弦波）。
    Wave,
}

/// プリセット形状から標準 `(cols, rows, points)` の制御点列を純粋生成する（`bend ∈ [-1.0, 1.0]`）。
///
/// `bend == 0.0` では厳密な均一格子 [`uniform_warp_grid`] を返す。
pub fn warp_preset_grid(preset: WarpPreset, cols: u8, rows: u8, bend: f64) -> Vec<[f64; 2]> {
    let cols = cols.clamp(WARP_GRID_MIN, WARP_GRID_MAX);
    let rows = rows.clamp(WARP_GRID_MIN, WARP_GRID_MAX);
    let b = if bend.is_finite() {
        math::min(1.0, math::max(-1.0, bend))
    } else {
        0.0
    };
    if b == 0.0 {
        return uniform_warp_grid(cols, rows);
    }
    let nc = usize::from(cols) + 1;
    let nr = usize::from(rows) + 1;
    let cf = f64::from(cols);
    let rf = f64::from(rows);
    let two_pi = 2.0 * std::f64::consts::PI;
    let mut pts = Vec::with_capacity(nc * nr);
    for j in 0..nr {
        let v = j as f64 / rf;
        let t = 2.0 * v - 1.0;
        for i in 0..nc {
            let u = i as f64 / cf;
            let s = 2.0 * u - 1.0;
            let (x, y) = match preset {
                WarpPreset::Arch => (u, v - 0.25 * b * (1.0 - s * s)),
                WarpPreset::Flag => (u, v + 0.15 * b * math::sin(two_pi * u)),
                WarpPreset::Bulge => {
                    let r2 = s * s + t * t;
                    let factor = 1.0 + 0.35 * b * math::max(0.0, 1.0 - 0.5 * r2);
                    (0.5 + 0.5 * s * factor, 0.5 + 0.5 * t * factor)
                }
                WarpPreset::Fisheye => {
                    let factor = 1.0 + 0.45 * b * (1.0 - s * s) * (1.0 - t * t);
                    (0.5 + 0.5 * s * factor, 0.5 + 0.5 * t * factor)
                }
                WarpPreset::Wave => (
                    u + 0.10 * b * math::sin(two_pi * v),
                    v + 0.10 * b * math::sin(two_pi * u),
                ),
            };
            pts.push([
                math::min(WARP_COORD_MAX, math::max(WARP_COORD_MIN, x)),
                math::min(WARP_COORD_MAX, math::max(WARP_COORD_MIN, y)),
            ]);
        }
    }
    pts
}

/// 制御格子ワープの引数（docs/editing.md §24.3）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct WarpParams {
    /// 横の格子セル数（`1..=8`、既定 `3`）。
    pub cols: u8,
    /// 縦の格子セル数（`1..=8`、既定 `3`）。
    pub rows: u8,
    /// 制御点の正規化座標列（長さ `(cols + 1) * (rows + 1)`、行優先、各成分 `[-4.0, 5.0]`）。
    pub points: Vec<[f64; 2]>,
    /// キャンバスの決め方（既定 `keep`）。
    pub canvas: TransformCanvas,
    /// 外側領域の扱い（既定 `transparent`）。
    pub outside: OutsideFill,
    /// 補間フィルタ（既定 `lanczos3`）。
    pub filter: WarpFilter,
    /// プレビューレベル用の出力矩形（原点＋大きさ。画面には出さない。既定 `null`）。
    #[serde(rename = "previewBounds")]
    pub preview_bounds: Option<IRect>,
    /// プレビューレベル番号（`0..=3`、既定 `0`。`>= 1` で細分化総数を 32・Newton 1 回へ切替える。画面には出さない）。
    #[serde(rename = "previewLevel")]
    pub preview_level: u8,
}

impl Default for WarpParams {
    fn default() -> Self {
        Self {
            cols: 3,
            rows: 3,
            points: uniform_warp_grid(3, 3),
            canvas: TransformCanvas::Keep,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Lanczos3,
            preview_bounds: None,
            preview_level: 0,
        }
    }
}

impl OpParams for WarpParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "cols",
                    ParamKind::Int {
                        min: i64::from(WARP_GRID_MIN),
                        max: i64::from(WARP_GRID_MAX),
                        step: 1,
                    },
                    Unit::None,
                    json!(3),
                ),
                spec(
                    "rows",
                    ParamKind::Int {
                        min: i64::from(WARP_GRID_MIN),
                        max: i64::from(WARP_GRID_MAX),
                        step: 1,
                    },
                    Unit::None,
                    json!(3),
                ),
                spec(
                    "points",
                    ParamKind::WarpGrid,
                    Unit::None,
                    json!(uniform_warp_grid(3, 3)),
                ),
                spec(
                    "canvas",
                    ParamKind::Enum {
                        values: &["expand", "keep"],
                    },
                    Unit::None,
                    json!("keep"),
                ),
                spec(
                    "outside",
                    ParamKind::Enum {
                        values: &["transparent", "clamp", "mask"],
                    },
                    Unit::None,
                    json!("transparent"),
                ),
                spec(
                    "filter",
                    ParamKind::Enum {
                        values: &["nearest", "bilinear", "lanczos3"],
                    },
                    Unit::None,
                    json!("lanczos3"),
                ),
                spec("previewBounds", ParamKind::Rect, Unit::Px, json!(null))
                    .source()
                    .advanced()
                    .hidden(),
                spec(
                    "previewLevel",
                    ParamKind::Int {
                        min: 0,
                        max: i64::from(MAX_LEVEL),
                        step: 1,
                    },
                    Unit::None,
                    json!(0),
                )
                .source()
                .advanced()
                .hidden(),
            ],
        }
    }
}

/// 制御格子ワープ（`image.warp` v1）。
pub struct Warp;

/// `ParamKind::WarpGrid` の大枠範囲検査（`ParamSchema::check_ranges` 用：長さ `4..=81`・座標 `[-4.0, 5.0]`）。
pub(crate) fn warp_grid_out_of_range(v: &serde_json::Value) -> bool {
    let Some(arr) = v.as_array() else {
        return false;
    };
    let min_len = (usize::from(WARP_GRID_MIN) + 1) * (usize::from(WARP_GRID_MIN) + 1);
    let max_len = (usize::from(WARP_GRID_MAX) + 1) * (usize::from(WARP_GRID_MAX) + 1);
    if !(min_len..=max_len).contains(&arr.len()) {
        return true;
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
                && (!n.is_finite() || !(WARP_COORD_MIN..=WARP_COORD_MAX).contains(&n))
            {
                return true;
            }
        }
    }
    false
}

/// 完全恒等（全制御点が厳密均一格子、かつ `previewBounds == None && previewLevel == 0`）か。
pub fn is_identity(p: &WarpParams) -> bool {
    if p.preview_bounds.is_some()
        || p.preview_level != 0
        || !(WARP_GRID_MIN..=WARP_GRID_MAX).contains(&p.cols)
        || !(WARP_GRID_MIN..=WARP_GRID_MAX).contains(&p.rows)
    {
        return false;
    }
    let nc = usize::from(p.cols) + 1;
    let nr = usize::from(p.rows) + 1;
    if p.points.len() != nc * nr {
        return false;
    }
    let cf = f64::from(p.cols);
    let rf = f64::from(p.rows);
    for j in 0..nr {
        let y = j as f64 / rf;
        for i in 0..nc {
            let x = i as f64 / cf;
            if p.points[j * nc + i] != [x, y] {
                return false;
            }
        }
    }
    true
}

/// 推論・実行の出力画素形式。
fn out_format(p: &WarpParams, fmt: PixelFormat) -> PixelFormat {
    if is_identity(p) {
        return fmt;
    }
    match p.outside {
        OutsideFill::Transparent => with_alpha(smooth_format(fmt)),
        OutsideFill::Clamp => smooth_format(fmt),
        OutsideFill::Mask => fmt,
    }
}

/// 引数と入力形式の厳密検証。
fn check_params(p: &WarpParams, fmt: PixelFormat, max_dim: u64) -> Result<(), Issues> {
    if p.outside == OutsideFill::Mask && !is_mask_format(fmt) {
        return Err(Issues::one(Issue::error(
            IssueCode::BadInput,
            "outside: mask は Gray8 / Gray16 入力専用です",
        )));
    }
    if !(WARP_GRID_MIN..=WARP_GRID_MAX).contains(&p.cols) {
        return Err(param_issue(
            "cols",
            IssueCode::OutOfRange,
            "cols は 1〜8 にします",
        ));
    }
    if !(WARP_GRID_MIN..=WARP_GRID_MAX).contains(&p.rows) {
        return Err(param_issue(
            "rows",
            IssueCode::OutOfRange,
            "rows は 1〜8 にします",
        ));
    }
    let want_len = (usize::from(p.cols) + 1) * (usize::from(p.rows) + 1);
    if p.points.len() != want_len {
        return Err(bad_param(
            "points",
            format!("points の個数は (cols+1)*(rows+1) = {want_len} 個にします"),
        ));
    }
    for &[x, y] in &p.points {
        if !x.is_finite()
            || !y.is_finite()
            || !(WARP_COORD_MIN..=WARP_COORD_MAX).contains(&x)
            || !(WARP_COORD_MIN..=WARP_COORD_MAX).contains(&y)
        {
            return Err(param_issue(
                "points",
                IssueCode::OutOfRange,
                "points が範囲の外です",
            ));
        }
    }
    if p.preview_level > MAX_LEVEL {
        return Err(param_issue(
            "previewLevel",
            IssueCode::OutOfRange,
            "previewLevel は 0〜3 にします",
        ));
    }
    check_preview_bounds(p.preview_bounds, max_dim)?;
    Ok(())
}

/// 有限値同士の高速クランプ（`lo <= hi`・全引数有限のホットパス用。分岐ゼロ `fcsel` に落ちる）。
#[inline(always)]
fn clamp_finite(x: f64, lo: f64, hi: f64) -> f64 {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}

/// セル 1 個分の双 3 次曲面（Bézier 16 制御点から変換した単項式係数 `m[t_pow][s_pow]` と厳密凸包外接矩形）。
#[derive(Debug, Clone, Copy)]
struct BicubicPatch {
    /// $F_x(s, t) = \sum_{r,c} mx[r][c] \, t^r s^c$。
    mx: [[f64; 4]; 4],
    /// $F_y(s, t) = \sum_{r,c} my[r][c] \, t^r s^c$。
    my: [[f64; 4]; 4],
    /// 元の双 3 次 Bézier 16 制御点の厳密凸包外接矩形 `[min_x, max_x, min_y, max_y]`。
    bounds: [f64; 4],
}

/// 1 次元 3 次 Bézier 4 制御点 `[b0, b1, b2, b3]` を単項式係数 `[c0, c1, c2, c3]` へ変換する。
#[inline]
fn bezier_to_monomial_1d(b: [f64; 4]) -> [f64; 4] {
    [
        b[0],
        3.0 * (b[1] - b[0]),
        3.0 * (b[0] - 2.0 * b[1] + b[2]),
        -b[0] + 3.0 * b[1] - 3.0 * b[2] + b[3],
    ]
}

impl BicubicPatch {
    /// 双 3 次 Bézier 16 制御点 `bx`, `by` から単項式評価テーブルと厳密凸包外接矩形を構築する。
    fn from_bezier(bx: [[f64; 4]; 4], by: [[f64; 4]; 4]) -> Self {
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for r in 0..4 {
            for c in 0..4 {
                min_x = math::min(min_x, bx[r][c]);
                max_x = math::max(max_x, bx[r][c]);
                min_y = math::min(min_y, by[r][c]);
                max_y = math::max(max_y, by[r][c]);
            }
        }
        let mut hx = [[0.0f64; 4]; 4];
        let mut hy = [[0.0f64; 4]; 4];
        for r in 0..4 {
            hx[r] = bezier_to_monomial_1d(bx[r]);
            hy[r] = bezier_to_monomial_1d(by[r]);
        }
        let mut mx = [[0.0f64; 4]; 4];
        let mut my = [[0.0f64; 4]; 4];
        for c in 0..4 {
            let cx = bezier_to_monomial_1d([hx[0][c], hx[1][c], hx[2][c], hx[3][c]]);
            let cy = bezier_to_monomial_1d([hy[0][c], hy[1][c], hy[2][c], hy[3][c]]);
            for r in 0..4 {
                mx[r][c] = cx[r];
                my[r][c] = cy[r];
            }
        }
        Self {
            mx,
            my,
            bounds: [min_x, max_x, min_y, max_y],
        }
    }

    /// 双 3 次曲面 $F(s, t)$ を Horner 単項式評価（純 `f64` 四則のみ）で計算する。
    #[inline]
    fn eval(&self, s: f64, t: f64) -> [f64; 2] {
        let x0 = ((self.mx[0][3] * s + self.mx[0][2]) * s + self.mx[0][1]) * s + self.mx[0][0];
        let x1 = ((self.mx[1][3] * s + self.mx[1][2]) * s + self.mx[1][1]) * s + self.mx[1][0];
        let x2 = ((self.mx[2][3] * s + self.mx[2][2]) * s + self.mx[2][1]) * s + self.mx[2][0];
        let x3 = ((self.mx[3][3] * s + self.mx[3][2]) * s + self.mx[3][1]) * s + self.mx[3][0];

        let y0 = ((self.my[0][3] * s + self.my[0][2]) * s + self.my[0][1]) * s + self.my[0][0];
        let y1 = ((self.my[1][3] * s + self.my[1][2]) * s + self.my[1][1]) * s + self.my[1][0];
        let y2 = ((self.my[2][3] * s + self.my[2][2]) * s + self.my[2][1]) * s + self.my[2][0];
        let y3 = ((self.my[3][3] * s + self.my[3][2]) * s + self.my[3][1]) * s + self.my[3][0];

        [
            ((x3 * t + x2) * t + x1) * t + x0,
            ((y3 * t + y2) * t + y1) * t + y0,
        ]
    }

    /// 双 3 次曲面 $F(s, t)$ とヤコビアン $(\partial F/\partial s,\; \partial F/\partial t)$ を Horner 法で同時評価する。
    #[inline(always)]
    fn eval_with_jacobian(&self, s: f64, t: f64) -> (f64, f64, f64, f64, f64, f64) {
        let m = &self.mx;
        let rx0 = ((m[0][3] * s + m[0][2]) * s + m[0][1]) * s + m[0][0];
        let rx1 = ((m[1][3] * s + m[1][2]) * s + m[1][1]) * s + m[1][0];
        let rx2 = ((m[2][3] * s + m[2][2]) * s + m[2][1]) * s + m[2][0];
        let rx3 = ((m[3][3] * s + m[3][2]) * s + m[3][1]) * s + m[3][0];

        let drx0 = (3.0 * m[0][3] * s + 2.0 * m[0][2]) * s + m[0][1];
        let drx1 = (3.0 * m[1][3] * s + 2.0 * m[1][2]) * s + m[1][1];
        let drx2 = (3.0 * m[2][3] * s + 2.0 * m[2][2]) * s + m[2][1];
        let drx3 = (3.0 * m[3][3] * s + 2.0 * m[3][2]) * s + m[3][1];

        let n = &self.my;
        let ry0 = ((n[0][3] * s + n[0][2]) * s + n[0][1]) * s + n[0][0];
        let ry1 = ((n[1][3] * s + n[1][2]) * s + n[1][1]) * s + n[1][0];
        let ry2 = ((n[2][3] * s + n[2][2]) * s + n[2][1]) * s + n[2][0];
        let ry3 = ((n[3][3] * s + n[3][2]) * s + n[3][1]) * s + n[3][0];

        let dry0 = (3.0 * n[0][3] * s + 2.0 * n[0][2]) * s + n[0][1];
        let dry1 = (3.0 * n[1][3] * s + 2.0 * n[1][2]) * s + n[1][1];
        let dry2 = (3.0 * n[2][3] * s + 2.0 * n[2][2]) * s + n[2][1];
        let dry3 = (3.0 * n[3][3] * s + 2.0 * n[3][2]) * s + n[3][1];

        let fx = ((rx3 * t + rx2) * t + rx1) * t + rx0;
        let dfx_dt = (3.0 * rx3 * t + 2.0 * rx2) * t + rx1;
        let dfx_ds = ((drx3 * t + drx2) * t + drx1) * t + drx0;

        let fy = ((ry3 * t + ry2) * t + ry1) * t + ry0;
        let dfy_dt = (3.0 * ry3 * t + 2.0 * ry2) * t + ry1;
        let dfy_ds = ((dry3 * t + dry2) * t + dry1) * t + dry0;

        (fx, fy, dfx_ds, dfx_dt, dfy_ds, dfy_dt)
    }

    /// 16 制御点の厳密凸包外接矩形 `[min_x, max_x, min_y, max_y]`。
    #[inline]
    fn control_bounds(&self) -> [f64; 4] {
        self.bounds
    }
}

/// 1 次元 Catmull-Rom 4 点 `[p_{-1}, p_0, p_1, p_2]` を等価な 3 次 Bézier 4 制御点へ変換する。
#[inline]
fn catmull_rom_to_bezier_1d(p: [f64; 4]) -> [f64; 4] {
    [
        p[1],
        p[1] + (p[2] - p[0]) / 6.0,
        p[2] - (p[3] - p[1]) / 6.0,
        p[2],
    ]
}

/// 拡張格子座標 `(j, i)`（`j ∈ -1..=rows+1`, `i ∈ -1..=cols+1`）の線形反射外挿点を読む。
///
/// `cols >= 1` かつ `rows >= 1` のため `1×1` 格子を含むすべての格子サイズで安全に動作する。
#[inline]
fn reflected_grid_point(
    points: &[[f64; 2]],
    cols: usize,
    rows: usize,
    j: isize,
    i: isize,
    scale: [f64; 2],
    off: [f64; 2],
) -> [f64; 2] {
    let nc = cols + 1;
    let raw = |row: usize, col: usize| -> [f64; 2] {
        let p = points[row * nc + col];
        [p[0] * scale[0] - off[0], p[1] * scale[1] - off[1]]
    };
    let horiz = |row: usize, ci: isize| -> [f64; 2] {
        if ci < 0 {
            let p0 = raw(row, 0);
            let p1 = raw(row, 1);
            [2.0 * p0[0] - p1[0], 2.0 * p0[1] - p1[1]]
        } else if ci > cols as isize {
            let pn = raw(row, cols);
            let pm = raw(row, cols - 1);
            [2.0 * pn[0] - pm[0], 2.0 * pn[1] - pm[1]]
        } else {
            raw(row, ci as usize)
        }
    };
    if j < 0 {
        let p0 = horiz(0, i);
        let p1 = horiz(1, i);
        [2.0 * p0[0] - p1[0], 2.0 * p0[1] - p1[1]]
    } else if j > rows as isize {
        let pn = horiz(rows, i);
        let pm = horiz(rows - 1, i);
        [2.0 * pn[0] - pm[0], 2.0 * pn[1] - pm[1]]
    } else {
        horiz(j as usize, i)
    }
}

/// 全 `cols * rows` セルの双 3 次 Bézier パッチを構築する（純 `f64` 四則のみ）。
fn build_patches(
    cols: u8,
    rows: u8,
    points: &[[f64; 2]],
    scale_x: f64,
    scale_y: f64,
    off_x: f64,
    off_y: f64,
) -> Result<Vec<BicubicPatch>, EngineError> {
    if !(WARP_GRID_MIN..=WARP_GRID_MAX).contains(&cols)
        || !(WARP_GRID_MIN..=WARP_GRID_MAX).contains(&rows)
    {
        return Err(EngineError::Invalid(bad_param(
            "cols",
            "cols / rows は 1〜8 にします",
        )));
    }
    let c_u = usize::from(cols);
    let r_u = usize::from(rows);
    let want_len = (c_u + 1) * (r_u + 1);
    if points.len() != want_len {
        return Err(EngineError::Invalid(bad_param(
            "points",
            format!("points の個数は (cols+1)*(rows+1) = {want_len} 個にします"),
        )));
    }
    let mut patches = Vec::new();
    patches
        .try_reserve_exact(c_u * r_u)
        .map_err(|_| EngineError::Limit("ワープパッチ領域を確保できません".into()))?;

    for cy in 0..r_u {
        for cx in 0..c_u {
            let mut hx = [[0.0f64; 4]; 4];
            let mut hy = [[0.0f64; 4]; 4];
            for r in 0..4 {
                let gj = cy as isize + r as isize - 1;
                let mut rx = [0.0f64; 4];
                let mut ry = [0.0f64; 4];
                for c in 0..4 {
                    let gi = cx as isize + c as isize - 1;
                    let pt = reflected_grid_point(
                        points,
                        c_u,
                        r_u,
                        gj,
                        gi,
                        [scale_x, scale_y],
                        [off_x, off_y],
                    );
                    rx[c] = pt[0];
                    ry[c] = pt[1];
                }
                hx[r] = catmull_rom_to_bezier_1d(rx);
                hy[r] = catmull_rom_to_bezier_1d(ry);
            }
            let mut bx = [[0.0f64; 4]; 4];
            let mut by = [[0.0f64; 4]; 4];
            for c in 0..4 {
                let col_x = catmull_rom_to_bezier_1d([hx[0][c], hx[1][c], hx[2][c], hx[3][c]]);
                let col_y = catmull_rom_to_bezier_1d([hy[0][c], hy[1][c], hy[2][c], hy[3][c]]);
                for r in 0..4 {
                    bx[r][c] = col_x[r];
                    by[r][c] = col_y[r];
                }
            }
            patches.push(BicubicPatch::from_bezier(bx, by));
        }
    }
    Ok(patches)
}

/// 確定した入力寸法 `(iw, ih)` に対する出力原点 `(x0, y0)` と出力寸法 `(ow, oh)` を算出する。
///
/// `canvas: expand` の外接矩形は全セルの双 3 次 Bézier 16 制御点から厳密に算出する（1/8 オーバーシュート完全包含）。
pub fn output_bounds_exact(p: &WarpParams, iw: u64, ih: u64) -> (i64, i64, u64, u64) {
    if let Some(r) = p.preview_bounds {
        return (r.x, r.y, u64::from(r.w), u64::from(r.h));
    }
    if p.canvas == TransformCanvas::Keep || iw == 0 || ih == 0 {
        return (0, 0, iw.max(1), ih.max(1));
    }
    let (wf, hf) = (iw as f64, ih as f64);
    let Ok(patches) = build_patches(p.cols, p.rows, &p.points, wf, hf, 0.0, 0.0) else {
        return (0, 0, u64::MAX, u64::MAX);
    };
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for patch in &patches {
        let b = patch.control_bounds();
        min_x = math::min(min_x, b[0]);
        max_x = math::max(max_x, b[1]);
        min_y = math::min(min_y, b[2]);
        max_y = math::max(max_y, b[3]);
    }
    if !min_x.is_finite() || !max_x.is_finite() || !min_y.is_finite() || !max_y.is_finite() {
        return (0, 0, u64::MAX, u64::MAX);
    }
    let x0 = min_x.floor() as i64;
    let y0 = min_y.floor() as i64;
    let x1 = max_x.ceil() as i64;
    let y1 = max_y.ceil() as i64;
    let ow = x1.saturating_sub(x0).max(1) as u64;
    let oh = y1.saturating_sub(y0).max(1) as u64;
    (x0, y0, ow, oh)
}

/// 出力の `Dim` を推論する（`Dim::AtMost` 入力時は正規化 Bézier 16 制御点スパンから保守的上界を算出）。
fn infer_dims(p: &WarpParams, w: Dim, h: Dim, max_dim: u64) -> (Dim, Dim) {
    if let Some(r) = p.preview_bounds {
        return (Dim::Exact(u64::from(r.w)), Dim::Exact(u64::from(r.h)));
    }
    if let (Some(iw), Some(ih)) = (w.exact(), h.exact()) {
        let (_, _, ow, oh) = output_bounds_exact(p, iw, ih);
        return (Dim::Exact(ow), Dim::Exact(oh));
    }
    match p.canvas {
        TransformCanvas::Keep => (w, h),
        TransformCanvas::Expand => {
            let cap = max_dim.max(1);
            let Ok(patches) = build_patches(p.cols, p.rows, &p.points, 1.0, 1.0, 0.0, 0.0) else {
                return (Dim::AtMost(cap), Dim::AtMost(cap));
            };
            let mut min_cx = f64::INFINITY;
            let mut max_cx = f64::NEG_INFINITY;
            let mut min_cy = f64::INFINITY;
            let mut max_cy = f64::NEG_INFINITY;
            for patch in &patches {
                let b = patch.control_bounds();
                min_cx = math::min(min_cx, b[0]);
                max_cx = math::max(max_cx, b[1]);
                min_cy = math::min(min_cy, b[2]);
                max_cy = math::max(max_cy, b[3]);
            }
            let span_x = math::max(0.0, max_cx - min_cx);
            let span_y = math::max(0.0, max_cy - min_cy);
            let ew_f = (span_x * (w.max() as f64)).ceil();
            let eh_f = (span_y * (h.max() as f64)).ceil();
            let ew = if ew_f.is_finite() && ew_f < u64::MAX as f64 {
                (ew_f as u64).saturating_add(2).max(1)
            } else {
                u64::MAX
            };
            let eh = if eh_f.is_finite() && eh_f < u64::MAX as f64 {
                (eh_f as u64).saturating_add(2).max(1)
            } else {
                u64::MAX
            };
            (Dim::AtMost(ew.min(cap)), Dim::AtMost(eh.min(cap)))
        }
    }
}

/// プレビューレベルに応じた細分化パラメータ `(subdiv_x, subdiv_y, k_iter, delta_max, margin)`。
fn subdiv_params(cols: u8, rows: u8, preview_level: u8) -> (u32, u32, u32, f64, f64) {
    let cols = cols.clamp(WARP_GRID_MIN, WARP_GRID_MAX);
    let rows = rows.clamp(WARP_GRID_MIN, WARP_GRID_MAX);
    let n_tot = if preview_level == 0 {
        SUBDIV_TOTAL_FULL
    } else {
        SUBDIV_TOTAL_PREVIEW
    };
    let s_x = n_tot.div_ceil(u32::from(cols)).max(SUBDIV_CELL_MIN);
    let s_y = n_tot.div_ceil(u32::from(rows)).max(SUBDIV_CELL_MIN);
    let k_iter = if preview_level == 0 { 2 } else { 1 };
    let delta_max = 1.5 / f64::from(s_x.min(s_y));
    let margin = f64::from(k_iter) * delta_max;
    (s_x, s_y, k_iter, delta_max, margin)
}

/// 細分化メッシュの三角形 1 枚（厳密昇順 `(cell_y, cell_x, sub_y, sub_x, tri)`）。
#[derive(Debug, Clone, Copy)]
struct MeshTri {
    v0: [f64; 2],
    e1: [f64; 2],
    e2: [f64; 2],
    inv_denom: f64,
    /// スキャンライン水平区間クリップ用の傾き係数 `(a0, a1, a2)` とその逆数（`0.0` は水平辺）。
    a1: f64,
    a2: f64,
    a0: f64,
    inv_a1: f64,
    inv_a2: f64,
    inv_a0: f64,
    st0: [f64; 2],
    st1: [f64; 2],
    st2: [f64; 2],
    /// 三角形の `(s, t)` 外接矩形（初期解クランプ用）。
    st_min: [f64; 2],
    st_max: [f64; 2],
    /// Newton 受理解クランプ範囲 `(st_min - margin, st_max + margin) ∩ [0, 1]²`。
    clamp_s_lo: f64,
    clamp_s_hi: f64,
    clamp_t_lo: f64,
    clamp_t_hi: f64,
    /// 出力ローカル座標での外接矩形 `[min_x, max_x, min_y, max_y]`。
    out_bounds: [f64; 4],
    /// 入力物理座標での保守範囲 `[sx_min, sx_max, sy_min, sy_max]`（Newton 変位マージン込み・`Reach::Warp` 用）。
    in_bounds: [f64; 4],
    /// 入力物理座標での密範囲 `[sx0, sx1, sy0, sy1]`（マージンなし・タイル窓切り出し高速化用）。
    tight_in_bounds: [f64; 4],
    cell_idx: u16,
    cell_x: u8,
    cell_y: u8,
}

impl MeshTri {
    /// 固定スキャンライン係数 `(b1, b2)` と `ox` から三角形内判定と初期 `(s0, t0)` を算出する（2 乗算 2 加算）。
    #[inline(always)]
    fn hit_barycentric_row(&self, ox: f64, b1: f64, b2: f64) -> Option<(f64, f64)> {
        let px = ox - self.v0[0];
        let l1 = px * self.a1 + b1;
        if l1 < BARY_EPS {
            return None;
        }
        let l2 = px * self.a2 + b2;
        if l2 < BARY_EPS {
            return None;
        }
        let l0 = 1.0 - l1 - l2;
        if l0 >= BARY_EPS {
            let s = clamp_finite(
                l0 * self.st0[0] + l1 * self.st1[0] + l2 * self.st2[0],
                self.st_min[0],
                self.st_max[0],
            );
            let t = clamp_finite(
                l0 * self.st0[1] + l1 * self.st1[1] + l2 * self.st2[1],
                self.st_min[1],
                self.st_max[1],
            );
            Some((s, t))
        } else {
            None
        }
    }

    /// 点 `(ox, oy)` が三角形内（重心座標 `>= -1e-9`）なら初期局所座標 `(s0, t0)` を返す（`hit_barycentric_row` と 1 ビット同一）。
    #[inline]
    fn hit_barycentric(&self, ox: f64, oy: f64) -> Option<(f64, f64)> {
        let py = oy - self.v0[1];
        let b1 = -py * self.e2[0] * self.inv_denom;
        let b2 = py * self.e1[0] * self.inv_denom;
        self.hit_barycentric_row(ox, b1, b2)
    }

    /// 固定スキャンライン `oy_f` 上で三角形が重なりうる保守的 `ox` 区間と行定数 `(ox_start, ox_end, b1, b2)` を返す。
    #[inline(always)]
    fn scanline_span(
        &self,
        oy_f: f64,
        tile_x: i64,
        x_lo: i64,
        x_hi: i64,
    ) -> Option<(usize, usize, f64, f64)> {
        let py = oy_f - self.v0[1];
        let b1 = -py * self.e2[0] * self.inv_denom;
        let b2 = py * self.e1[0] * self.inv_denom;
        // 悪条件の針状三角形では桁落ち取りこぼしを避け、タイル内 AABB 全幅へ安全にバイパスする
        if !b1.is_finite()
            || !b2.is_finite()
            || b1.abs() + b2.abs() > 1e4
            || self.a1.abs() + self.a2.abs() > 1e4
        {
            return Some(((x_lo - tile_x) as usize, (x_hi - tile_x) as usize, b1, b2));
        }
        let b0 = 1.0 + py * (self.e2[0] - self.e1[0]) * self.inv_denom;
        let thr = BARY_EPS - 1e-6;
        let mut px_lo = (x_lo as f64 + 0.5) - self.v0[0];
        let mut px_hi = ((x_hi - 1) as f64 + 0.5) - self.v0[0];

        for (a, inv_a, b) in [
            (self.a1, self.inv_a1, b1),
            (self.a2, self.inv_a2, b2),
            (self.a0, self.inv_a0, b0),
        ] {
            if inv_a != 0.0 {
                let bound = (thr - b) * inv_a;
                if a > 0.0 {
                    if bound > px_lo {
                        px_lo = bound;
                    }
                } else if bound < px_hi {
                    px_hi = bound;
                }
            } else if b < -1e-3 {
                return None;
            }
        }
        if px_lo > px_hi + 1.0 {
            return None;
        }
        let gx_lo = clamp_floor_tile(px_lo + self.v0[0] - 1.0, x_lo, x_hi);
        let gx_hi = clamp_ceil_tile(px_hi + self.v0[0] + 1.0, x_lo, x_hi);
        if gx_lo >= gx_hi {
            None
        } else {
            Some(((gx_lo - tile_x) as usize, (gx_hi - tile_x) as usize, b1, b2))
        }
    }
}

/// 細分化メッシュ＋出力 `256×256` タイルバケット（描画と `Reach::Warp` で共有構築）。
struct WarpMesh {
    cols: u8,
    rows: u8,
    iw: u32,
    ih: u32,
    ow: u32,
    oh: u32,
    cell_scale_x: f64,
    cell_scale_y: f64,
    k_iter: u32,
    delta_max: f64,
    det_eps: f64,
    patches: Vec<BicubicPatch>,
    tris: Vec<MeshTri>,
    tiles_x: u32,
    tiles_y: u32,
    /// 平坦 CSR タイルバケット（上限超過時は `None` となり全三角形を AABB 絞り込みで直接走査）。
    bucket_offsets: Option<Vec<u32>>,
    bucket_tris: Vec<u32>,
}

/// 有限 `f64` を `[lo, hi]` へ安全に床クランプする。
#[inline]
fn clamp_floor_tile(v: f64, lo: i64, hi: i64) -> i64 {
    if !v.is_finite() || v <= lo as f64 {
        lo
    } else if v >= hi as f64 {
        hi
    } else {
        (v.floor() as i64).clamp(lo, hi)
    }
}

/// 有限 `f64` を `[lo, hi]` へ安全に天井クランプする。
#[inline]
fn clamp_ceil_tile(v: f64, lo: i64, hi: i64) -> i64 {
    if !v.is_finite() || v >= hi as f64 {
        hi
    } else if v <= lo as f64 {
        lo
    } else {
        (v.ceil() as i64).clamp(lo, hi)
    }
}

impl WarpMesh {
    /// 確定寸法に対する細分化三角メッシュとタイルバケットを構築する。
    fn build(
        p: &WarpParams,
        in_size: Size,
        out_rect: IRect,
        mon: &dyn Monitor,
    ) -> Result<Self, EngineError> {
        let (iw, ih) = (in_size.w, in_size.h);
        let (x0, y0, ow, oh) = (out_rect.x, out_rect.y, out_rect.w, out_rect.h);
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        if iw == 0 || ih == 0 || ow == 0 || oh == 0 {
            return Err(EngineError::Invalid(bad_param(
                "previewBounds",
                "幅・高さは 1 以上にします",
            )));
        }
        let (iw_f, ih_f) = (f64::from(iw), f64::from(ih));
        let (x0_f, y0_f) = (x0 as f64, y0 as f64);
        let patches = build_patches(p.cols, p.rows, &p.points, iw_f, ih_f, x0_f, y0_f)?;
        let (s_x, s_y, k_iter, delta_max, margin) = subdiv_params(p.cols, p.rows, p.preview_level);

        let cols_u = usize::from(p.cols);
        let rows_u = usize::from(p.rows);
        let sx_u = s_x as usize;
        let sy_u = s_y as usize;
        let max_tris = cols_u * rows_u * sx_u * sy_u * 2;

        let mut tris = Vec::new();
        tris.try_reserve_exact(max_tris)
            .map_err(|_| EngineError::Limit("ワープメッシュを確保できません".into()))?;

        let grid_stride = sx_u + 1;
        let mut verts = alloc_vec((sy_u + 1) * grid_stride, [0.0f64; 2])?;
        let sx_f = f64::from(s_x);
        let sy_f = f64::from(s_y);
        let cols_f = f64::from(p.cols);
        let rows_f = f64::from(p.rows);

        for cy in 0..rows_u {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            for cx in 0..cols_u {
                let cell_idx = cy * cols_u + cx;
                let patch = &patches[cell_idx];
                // セル内細分化格子頂点を 1 回ずつ評価（隣接三角形間で 1 ビット同一頂点を共有）
                for j in 0..=sy_u {
                    let t = j as f64 / sy_f;
                    for i in 0..=sx_u {
                        let s = i as f64 / sx_f;
                        verts[j * grid_stride + i] = patch.eval(s, t);
                    }
                }
                for sub_y in 0..sy_u {
                    let t0_q = sub_y as f64 / sy_f;
                    let t1_q = (sub_y + 1) as f64 / sy_f;
                    let clamp_t_lo = math::max(0.0, t0_q - margin);
                    let clamp_t_hi = math::min(1.0, t1_q + margin);
                    let sy_min = ((cy as f64 + clamp_t_lo) / rows_f) * ih_f;
                    let sy_max = ((cy as f64 + clamp_t_hi) / rows_f) * ih_f;
                    let tight_sy0 = ((cy as f64 + t0_q) / rows_f) * ih_f;
                    let tight_sy1 = ((cy as f64 + t1_q) / rows_f) * ih_f;

                    for sub_x in 0..sx_u {
                        let s0_q = sub_x as f64 / sx_f;
                        let s1_q = (sub_x + 1) as f64 / sx_f;
                        let clamp_s_lo = math::max(0.0, s0_q - margin);
                        let clamp_s_hi = math::min(1.0, s1_q + margin);
                        let sx_min = ((cx as f64 + clamp_s_lo) / cols_f) * iw_f;
                        let sx_max = ((cx as f64 + clamp_s_hi) / cols_f) * iw_f;
                        let tight_sx0 = ((cx as f64 + s0_q) / cols_f) * iw_f;
                        let tight_sx1 = ((cx as f64 + s1_q) / cols_f) * iw_f;

                        let v_tl = verts[sub_y * grid_stride + sub_x];
                        let v_tr = verts[sub_y * grid_stride + sub_x + 1];
                        let v_br = verts[(sub_y + 1) * grid_stride + sub_x + 1];
                        let v_bl = verts[(sub_y + 1) * grid_stride + sub_x];

                        // 固定対角線（左上–右下）：tri 0 = (TL, TR, BR)、tri 1 = (TL, BR, BL)
                        let tri_defs = [
                            (v_tl, v_tr, v_br, [s0_q, t0_q], [s1_q, t0_q], [s1_q, t1_q]),
                            (v_tl, v_br, v_bl, [s0_q, t0_q], [s1_q, t1_q], [s0_q, t1_q]),
                        ];
                        for (p0, p1, p2, st0, st1, st2) in tri_defs {
                            let e1 = [p1[0] - p0[0], p1[1] - p0[1]];
                            let e2 = [p2[0] - p0[0], p2[1] - p0[1]];
                            let denom = e1[0] * e2[1] - e2[0] * e1[1];
                            if !denom.is_finite() || denom.abs() <= 1e-12 {
                                continue;
                            }
                            let inv_denom = 1.0 / denom;
                            if !inv_denom.is_finite() {
                                continue;
                            }
                            let min_x = math::min(p0[0], math::min(p1[0], p2[0]));
                            let max_x = math::max(p0[0], math::max(p1[0], p2[0]));
                            let min_y = math::min(p0[1], math::min(p1[1], p2[1]));
                            let max_y = math::max(p0[1], math::max(p1[1], p2[1]));
                            if !min_x.is_finite()
                                || !max_x.is_finite()
                                || !min_y.is_finite()
                                || !max_y.is_finite()
                            {
                                continue;
                            }
                            let a1 = e2[1] * inv_denom;
                            let a2 = -e1[1] * inv_denom;
                            let a0 = (e1[1] - e2[1]) * inv_denom;
                            let inv_slope = |a: f64| {
                                if a.abs() > 1e-12 { 1.0 / a } else { 0.0 }
                            };
                            tris.push(MeshTri {
                                v0: p0,
                                e1,
                                e2,
                                inv_denom,
                                a1,
                                a2,
                                a0,
                                inv_a1: inv_slope(a1),
                                inv_a2: inv_slope(a2),
                                inv_a0: inv_slope(a0),
                                st0,
                                st1,
                                st2,
                                st_min: [s0_q, t0_q],
                                st_max: [s1_q, t1_q],
                                clamp_s_lo,
                                clamp_s_hi,
                                clamp_t_lo,
                                clamp_t_hi,
                                out_bounds: [min_x, max_x, min_y, max_y],
                                in_bounds: [sx_min, sx_max, sy_min, sy_max],
                                tight_in_bounds: [tight_sx0, tight_sx1, tight_sy0, tight_sy1],
                                cell_idx: cell_idx as u16,
                                cell_x: cx as u8,
                                cell_y: cy as u8,
                            });
                        }
                    }
                }
            }
        }

        // 平坦 CSR タイルバケット構築（パス 1 で総件数を数え、上限超過時は 0 バイト直接走査へ自動切替）
        let tiles_x = ow.div_ceil(TILE);
        let tiles_y = oh.div_ceil(TILE);
        let tiles_n = (tiles_x as usize).saturating_mul(tiles_y as usize);
        let ow_i = i64::from(ow);
        let oh_i = i64::from(oh);
        let ts = i64::from(TILE);

        let tile_span = |b: [f64; 4]| -> Option<(u32, u32, u32, u32)> {
            let x0 = clamp_floor_tile(b[0] - 1.5, 0, ow_i);
            let x1 = clamp_ceil_tile(b[1] + 1.5, 0, ow_i);
            let y0 = clamp_floor_tile(b[2] - 1.5, 0, oh_i);
            let y1 = clamp_ceil_tile(b[3] + 1.5, 0, oh_i);
            if x0 >= x1 || y0 >= y1 {
                return None;
            }
            Some((
                (x0 / ts) as u32,
                ((x1 - 1) / ts) as u32,
                (y0 / ts) as u32,
                ((y1 - 1) / ts) as u32,
            ))
        };

        let mut total_entries: usize = 0;
        let mut counts = if tiles_n > 0 && tiles_n <= MAX_BUCKET_ENTRIES {
            alloc_vec(tiles_n, 0u32)?
        } else {
            Vec::new()
        };

        if !counts.is_empty() {
            for tri in &tris {
                let Some((tx0, tx1, ty0, ty1)) = tile_span(tri.out_bounds) else {
                    continue;
                };
                let area = ((tx1 - tx0 + 1) as usize).saturating_mul((ty1 - ty0 + 1) as usize);
                total_entries = total_entries.saturating_add(area);
                if total_entries > MAX_BUCKET_ENTRIES {
                    break;
                }
                for ty in ty0..=ty1 {
                    let row = (ty as usize) * (tiles_x as usize);
                    for tx in tx0..=tx1 {
                        counts[row + tx as usize] += 1;
                    }
                }
            }
        }

        let (bucket_offsets, bucket_tris) =
            if !counts.is_empty() && total_entries <= MAX_BUCKET_ENTRIES {
                let mut offsets = alloc_vec(tiles_n + 1, 0u32)?;
                let mut acc = 0u32;
                for i in 0..tiles_n {
                    offsets[i] = acc;
                    acc = acc.saturating_add(counts[i]);
                }
                offsets[tiles_n] = acc;

                // `counts` を書込カーソル配列として再利用（追加確保を避ける）
                counts.copy_from_slice(&offsets[..tiles_n]);
                let mut b_tris = alloc_vec(acc as usize, 0u32)?;

                for (ti, tri) in tris.iter().enumerate() {
                    let Some((tx0, tx1, ty0, ty1)) = tile_span(tri.out_bounds) else {
                        continue;
                    };
                    for ty in ty0..=ty1 {
                        let row = (ty as usize) * (tiles_x as usize);
                        for tx in tx0..=tx1 {
                            let bi = row + tx as usize;
                            let pos = counts[bi] as usize;
                            if let Some(slot) = b_tris.get_mut(pos) {
                                *slot = ti as u32;
                            }
                            counts[bi] += 1;
                        }
                    }
                }
                (Some(offsets), b_tris)
            } else {
                (None, Vec::new())
            };

        let wh = iw_f + ih_f;
        let det_eps = 1e-8 * math::max(1.0, wh * wh);

        Ok(Self {
            cols: p.cols,
            rows: p.rows,
            iw,
            ih,
            ow,
            oh,
            cell_scale_x: iw_f / cols_f,
            cell_scale_y: ih_f / rows_f,
            k_iter,
            delta_max,
            det_eps,
            patches,
            tris,
            tiles_x,
            tiles_y,
            bucket_offsets,
            bucket_tris,
        })
    }

    /// 選択済み三角形 `tri` の初期局所座標 `(s0, t0)` から Newton 精密化を経て入力連続座標 `(sx, sy)` を求める。
    #[inline(always)]
    fn refine_with_patch(
        &self,
        patch: &BicubicPatch,
        tri: &MeshTri,
        ox_f: f64,
        oy_f: f64,
        s0: f64,
        t0: f64,
    ) -> (f64, f64) {
        let mut s = s0;
        let mut t = t0;
        for _ in 0..self.k_iter {
            let (fx, fy, j00, j01, j10, j11) = patch.eval_with_jacobian(s, t);
            let rx = ox_f - fx;
            let ry = oy_f - fy;
            let det = j00 * j11 - j01 * j10;
            if !det.is_finite() || det.abs() <= self.det_eps {
                break;
            }
            let inv_det = 1.0 / det;
            let ds = (j11 * rx - j01 * ry) * inv_det;
            let dt = (-j10 * rx + j00 * ry) * inv_det;
            if !ds.is_finite()
                || !dt.is_finite()
                || ds.abs() > self.delta_max
                || dt.abs() > self.delta_max
            {
                break;
            }
            s = clamp_finite(s + ds, tri.clamp_s_lo, tri.clamp_s_hi);
            t = clamp_finite(t + dt, tri.clamp_t_lo, tri.clamp_t_hi);
        }
        (
            (f64::from(tri.cell_x) + s) * self.cell_scale_x,
            (f64::from(tri.cell_y) + t) * self.cell_scale_y,
        )
    }

    /// 選択済み三角形 `tri` の初期局所座標 `(s0, t0)` から Newton 精密化を経て入力連続座標 `(sx, sy)` を求める。
    #[inline]
    fn refine_to_input(&self, tri: &MeshTri, ox_f: f64, oy_f: f64, s0: f64, t0: f64) -> (f64, f64) {
        self.refine_with_patch(
            &self.patches[tri.cell_idx as usize],
            tri,
            ox_f,
            oy_f,
            s0,
            t0,
        )
    }

    /// `Reach::Warp` 用の共有データへ変換する。
    fn into_reach_data(
        self,
        radius: u32,
        clamp_edge: bool,
    ) -> Result<Arc<WarpReachData>, EngineError> {
        let mut cell_out_bounds = Vec::new();
        cell_out_bounds
            .try_reserve_exact(self.patches.len())
            .map_err(|_| EngineError::Limit("ワープ Reach セル範囲を確保できません".into()))?;
        for patch in &self.patches {
            cell_out_bounds.push(patch.control_bounds());
        }
        let mut tris = Vec::new();
        tris.try_reserve_exact(self.tris.len())
            .map_err(|_| EngineError::Limit("ワープ Reach 三角形列を確保できません".into()))?;
        for t in self.tris {
            tris.push(WarpReachTri {
                out_bounds: t.out_bounds,
                in_bounds: t.in_bounds,
            });
        }
        Ok(Arc::new(WarpReachData {
            cols: self.cols,
            rows: self.rows,
            radius,
            clamp_edge,
            in_size: Size {
                w: self.iw,
                h: self.ih,
            },
            out_size: Size {
                w: self.ow,
                h: self.oh,
            },
            cell_out_bounds,
            tris,
            tiles_x: self.tiles_x,
            tiles_y: self.tiles_y,
            bucket_offsets: self.bucket_offsets,
            bucket_tris: self.bucket_tris,
        }))
    }
}

/// 出力タイル `t` 内の候補三角形群から密な入力切り出し矩形 `read_rect` を算出する。
///
/// `Reach::Warp::backward` は Newton 最大変位マージン込み `in_bounds` でタイル存在を保証するため、
/// ここではマージンを除いた密範囲 `tight_in_bounds` にフィルタ半径＋余裕を加えた最小窓だけを展開し、
/// 稀に窓外へ出たタップのみ `convolve_direct` へ透過的に委譲する（1 ビット完全一致・窓展開量 約 2.2 分の 1）。
fn tile_tight_read_rect(
    mesh: &WarpMesh,
    t: IRect,
    candidates: &[u32],
    radius: u32,
    clamp_edge: bool,
) -> IRect {
    let qx0 = t.x as f64 - 1.5;
    let qx1 = t.right() as f64 + 1.5;
    let qy0 = t.y as f64 - 1.5;
    let qy1 = t.bottom() as f64 + 1.5;
    let mut found = false;
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    for &ti in candidates {
        let Some(tri) = mesh.tris.get(ti as usize) else {
            continue;
        };
        let b = tri.out_bounds;
        if b[1] < qx0 || b[0] > qx1 || b[3] < qy0 || b[2] > qy1 {
            continue;
        }
        let ib = tri.tight_in_bounds;
        found = true;
        min_x = math::min(min_x, ib[0]);
        max_x = math::max(max_x, ib[1]);
        min_y = math::min(min_y, ib[2]);
        max_y = math::max(max_y, ib[3]);
    }
    if !found {
        return IRect::new(0, 0, 0, 0);
    }

    // `Reach::Warp::backward` と厳密一致の pad = radius + 1.0 を用い、ホールタイル読み出しを構造的に防ぐ
    let pad = f64::from(radius) + 1.0;
    let lo_x = min_x - pad;
    let hi_x = max_x + pad;
    let lo_y = min_y - pad;
    let hi_y = max_y + pad;
    let iw_i = i64::from(mesh.iw);
    let ih_i = i64::from(mesh.ih);
    if clamp_edge {
        let w_last = iw_i - 1;
        let h_last = ih_i - 1;
        let cx0 = clamp_floor_tile(lo_x, 0, w_last);
        let cx1_raw = clamp_ceil_tile(hi_x, 0, iw_i);
        let cy0 = clamp_floor_tile(lo_y, 0, h_last);
        let cy1_raw = clamp_ceil_tile(hi_y, 0, ih_i);
        let cx1 = cx1_raw.saturating_sub(1).max(cx0).clamp(0, w_last);
        let cy1 = cy1_raw.saturating_sub(1).max(cy0).clamp(0, h_last);
        return IRect::new(cx0, cy0, (cx1 - cx0 + 1) as u32, (cy1 - cy0 + 1) as u32);
    }
    let cx0 = clamp_floor_tile(lo_x, 0, iw_i);
    let cx1 = clamp_ceil_tile(hi_x, 0, iw_i);
    let cy0 = clamp_floor_tile(lo_y, 0, ih_i);
    let cy1 = clamp_ceil_tile(hi_y, 0, ih_i);
    if cx0 >= cx1 || cy0 >= cy1 {
        return IRect::new(0, 0, 0, 0);
    }
    IRect::new(cx0, cy0, (cx1 - cx0) as u32, (cy1 - cy0) as u32)
}

/// 1 画素の入力連続座標 `(sx, sy)` を密窓 `lin`（窓外・端タップは `convolve_direct`）からサンプリングして `dst_px` へ書き出す。
#[allow(clippy::too_many_arguments)]
#[inline]
fn shade_pixel_window(
    sx: f64,
    sy: f64,
    smooth: SmoothFilter,
    is_mask: bool,
    clamp_edge: bool,
    px: &Raster,
    in_fmt: PixelFormat,
    palette: Option<&[[u8; 4]]>,
    dec: &[f32],
    src_max: f32,
    lin: &[f32],
    lin_row: usize,
    ch: usize,
    rx0: i64,
    ry0: i64,
    safe_x_min: i64,
    safe_x_max: i64,
    safe_y_min: i64,
    safe_y_max: i64,
    iw_i: i64,
    ih_i: i64,
    iw_f: f64,
    ih_f: f64,
    out_fmt: PixelFormat,
    dst_t: &linear::Tables,
    dst_max: u32,
    dst_px: &mut [u8],
) -> Result<(), EngineError> {
    let acc = match smooth {
        SmoothFilter::Bilinear => {
            if !clamp_edge && (sx < -1.5 || sx > iw_f + 1.5 || sy < -1.5 || sy > ih_f + 1.5) {
                dst_px.fill(0);
                return Ok(());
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
                return Ok(());
            }
            if bx >= safe_x_min && bx < safe_x_max && by >= safe_y_min && by < safe_y_max {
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
        }
        SmoothFilter::Lanczos3 => {
            if !clamp_edge && (sx < -3.5 || sx > iw_f + 3.5 || sy < -3.5 || sy > ih_f + 3.5) {
                dst_px.fill(0);
                return Ok(());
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
                return Ok(());
            }
            if bx.saturating_sub(2) >= safe_x_min
                && bx.saturating_add(3) <= safe_x_max
                && by.saturating_sub(2) >= safe_y_min
                && by.saturating_add(3) <= safe_y_max
            {
                let lx_start = (bx - 2 - rx0) as usize * ch;
                let ly_start = (by - 2 - ry0) as usize;
                match ch {
                    4 => lanczos3_inner_4(lin, lin_row, lx_start, ly_start, &wx, &wy),
                    2 => lanczos3_inner_2(lin, lin_row, lx_start, ly_start, &wx, &wy),
                    _ => [
                        lanczos3_inner_1(lin, lin_row, lx_start, ly_start, &wx, &wy),
                        0.0,
                        0.0,
                        0.0,
                    ],
                }
            } else {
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
        }
    };
    if is_mask {
        write_mask_pixel(out_fmt, acc[0], dst_px);
    } else {
        write_linear_pixel(out_fmt, dst_t, dst_max, acc, dst_px);
    }
    Ok(())
}

/// 1 画素の入力連続座標 `(sx, sy)` を 0 バイト直接参照でサンプリングして `dst_px` へ書き出す。
#[allow(clippy::too_many_arguments)]
#[inline]
fn shade_pixel_direct(
    sx: f64,
    sy: f64,
    filter: WarpFilter,
    is_mask: bool,
    clamp_edge: bool,
    px: &Raster,
    in_fmt: PixelFormat,
    palette: Option<&[[u8; 4]]>,
    dec: &[f32],
    src_max: f32,
    ch: usize,
    iw_i: i64,
    ih_i: i64,
    iw_f: f64,
    ih_f: f64,
    out_fmt: PixelFormat,
    dst_t: &linear::Tables,
    dst_max: u32,
    dst_px: &mut [u8],
) -> Result<(), EngineError> {
    let smooth = match filter {
        WarpFilter::Nearest => {
            let ix = sx.floor() as i64;
            let iy = sy.floor() as i64;
            let (cx, cy) = if clamp_edge {
                (ix.clamp(0, iw_i - 1), iy.clamp(0, ih_i - 1))
            } else if ix < 0 || ix >= iw_i || iy < 0 || iy >= ih_i {
                dst_px.fill(0);
                return Ok(());
            } else {
                (ix, iy)
            };
            if let Some(src_px) = px.pixel(cx as u32, cy as u32) {
                if in_fmt == out_fmt {
                    dst_px.copy_from_slice(src_px);
                } else {
                    convert_pixel(in_fmt, palette, src_px, out_fmt, [0, 0, 0], dst_px)?;
                }
            }
            return Ok(());
        }
        WarpFilter::Bilinear => SmoothFilter::Bilinear,
        WarpFilter::Lanczos3 => SmoothFilter::Lanczos3,
    };
    let acc = match smooth {
        SmoothFilter::Bilinear => {
            if !clamp_edge && (sx < -1.5 || sx > iw_f + 1.5 || sy < -1.5 || sy > ih_f + 1.5) {
                dst_px.fill(0);
                return Ok(());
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
                return Ok(());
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
            if !clamp_edge && (sx < -3.5 || sx > iw_f + 3.5 || sy < -3.5 || sy > ih_f + 3.5) {
                dst_px.fill(0);
                return Ok(());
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
                return Ok(());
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
    Ok(())
}

/// 細分化三角メッシュによるタイル並列ワープ描画本体。
///
/// `force_direct`・`force_bruteforce` はテスト用フラグ：通常経路（逆順 AABB ラスタ＋窓補間）と
/// 0 バイト直接参照経路・素朴昇順総当たり経路の 1 ビット完全一致照合に用いる。
#[allow(clippy::too_many_arguments)]
fn warp_mesh_raster(
    px: &Raster,
    mesh: Arc<WarpMesh>,
    filter: WarpFilter,
    outside: OutsideFill,
    out_fmt: PixelFormat,
    mon: &dyn Monitor,
    region: Option<(&Tiles, Option<&Raster>)>,
    force_direct: bool,
    force_bruteforce: bool,
) -> Result<Raster, EngineError> {
    let (ow, oh) = (mesh.ow, mesh.oh);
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
    let iw_i = i64::from(mesh.iw);
    let ih_i = i64::from(mesh.ih);
    let iw_f = f64::from(mesh.iw);
    let ih_f = f64::from(mesh.ih);

    let tile = move |t: IRect, out: &mut [u8]| -> Result<(), EngineError> {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        out.fill(0);
        if mesh.tris.is_empty() {
            return Ok(());
        }

        // テスト用素朴昇順総当たり経路（各画素で全三角形を昇順走査し最後優先を選択）
        if force_bruteforce {
            let out_row = t.w as usize * out_bpp;
            for oy in 0..t.h as usize {
                if oy % 32 == 31 && mon.canceled() {
                    return Err(EngineError::Canceled);
                }
                let oy_f = t.y as f64 + oy as f64 + 0.5;
                let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];
                for ox in 0..t.w as usize {
                    let gx = t.x + ox as i64;
                    let gy = t.y + oy as i64;
                    let ox_f = gx as f64 + 0.5;
                    let mut chosen: Option<(&MeshTri, f64, f64)> = None;
                    for tri in &mesh.tris {
                        let x_lo = clamp_floor_tile(tri.out_bounds[0] - 0.6, t.x, t.right());
                        let x_hi = clamp_ceil_tile(tri.out_bounds[1] + 0.6, t.x, t.right());
                        let y_lo = clamp_floor_tile(tri.out_bounds[2] - 0.6, t.y, t.bottom());
                        let y_hi = clamp_ceil_tile(tri.out_bounds[3] + 0.6, t.y, t.bottom());
                        if gx < x_lo || gx >= x_hi || gy < y_lo || gy >= y_hi {
                            continue;
                        }
                        if let Some((s0, t0)) = tri.hit_barycentric(ox_f, oy_f) {
                            chosen = Some((tri, s0, t0));
                        }
                    }
                    if let Some((tri, s0, t0)) = chosen {
                        let (sx, sy) = mesh.refine_to_input(tri, ox_f, oy_f, s0, t0);
                        let dst_px = &mut dst_line[ox * out_bpp..(ox + 1) * out_bpp];
                        shade_pixel_direct(
                            sx, sy, filter, is_mask, clamp_edge, px, in_fmt, palette, &src_t.dec,
                            src_max, ch, iw_i, ih_i, iw_f, ih_f, out_fmt, dst_t, dst_max, dst_px,
                        )?;
                    }
                }
            }
            return Ok(());
        }

        // このタイルに重なる候補三角形列（厳密昇順）を取得
        let tx = (t.x as u32) / TILE;
        let ty = (t.y as u32) / TILE;
        let mut fallback_candidates: Vec<u32> = Vec::new();
        let candidates: &[u32] = if let Some(offsets) = &mesh.bucket_offsets {
            let b_idx = (ty as usize) * (mesh.tiles_x as usize) + (tx as usize);
            match (offsets.get(b_idx), offsets.get(b_idx + 1)) {
                (Some(&s), Some(&e)) => &mesh.bucket_tris[s as usize..e as usize],
                _ => &[],
            }
        } else {
            let qx0 = t.x as f64 - 1.5;
            let qx1 = t.right() as f64 + 1.5;
            let qy0 = t.y as f64 - 1.5;
            let qy1 = t.bottom() as f64 + 1.5;
            let mut match_count = 0usize;
            for tri in &mesh.tris {
                let b = tri.out_bounds;
                if b[1] >= qx0 && b[0] <= qx1 && b[3] >= qy0 && b[2] <= qy1 {
                    match_count += 1;
                }
            }
            fallback_candidates
                .try_reserve_exact(match_count)
                .map_err(|_| EngineError::Limit("ワープ候補配列を確保できません".into()))?;
            for (ti, tri) in mesh.tris.iter().enumerate() {
                let b = tri.out_bounds;
                if b[1] >= qx0 && b[0] <= qx1 && b[3] >= qy0 && b[2] <= qy1 {
                    fallback_candidates.push(ti as u32);
                }
            }
            &fallback_candidates
        };

        if candidates.is_empty() {
            return Ok(());
        }

        let read_rect = tile_tight_read_rect(&mesh, t, candidates, radius, clamp_edge);
        if read_rect.w == 0 || read_rect.h == 0 {
            return Ok(());
        }

        let tw = t.w as usize;
        let th = t.h as usize;
        let tile_px = tw * th;
        let out_row = tw * out_bpp;
        let mut hit = alloc_vec(tile_px, 0u8)?;
        let mut remaining = tile_px;
        let win_px = (read_rect.w as usize).saturating_mul(read_rect.h as usize);

        // 巨大切り出し窓回避（0 バイト直接参照経路）
        if force_direct || win_px > MAX_WINDOW_PIXELS {
            for (step, &ti) in candidates.iter().rev().enumerate() {
                if remaining == 0 {
                    break;
                }
                if step % 32 == 31 && mon.canceled() {
                    return Err(EngineError::Canceled);
                }
                let Some(tri) = mesh.tris.get(ti as usize) else {
                    continue;
                };
                let x_lo = clamp_floor_tile(tri.out_bounds[0] - 0.6, t.x, t.right());
                let x_hi = clamp_ceil_tile(tri.out_bounds[1] + 0.6, t.x, t.right());
                let y_lo = clamp_floor_tile(tri.out_bounds[2] - 0.6, t.y, t.bottom());
                let y_hi = clamp_ceil_tile(tri.out_bounds[3] + 0.6, t.y, t.bottom());
                if x_lo >= x_hi || y_lo >= y_hi {
                    continue;
                }
                let patch = &mesh.patches[tri.cell_idx as usize];
                let oy_lo = (y_lo - t.y) as usize;
                let oy_hi = (y_hi - t.y) as usize;
                for oy in oy_lo..oy_hi {
                    if (oy - oy_lo) % 32 == 31 && mon.canceled() {
                        return Err(EngineError::Canceled);
                    }
                    let oy_f = t.y as f64 + oy as f64 + 0.5;
                    let Some((ox_lo, ox_hi, b1, b2)) = tri.scanline_span(oy_f, t.x, x_lo, x_hi)
                    else {
                        continue;
                    };
                    let row_hit = oy * tw;
                    let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];
                    for ox in ox_lo..ox_hi {
                        if hit[row_hit + ox] != 0 {
                            continue;
                        }
                        let ox_f = t.x as f64 + ox as f64 + 0.5;
                        let Some((s0, t0)) = tri.hit_barycentric_row(ox_f, b1, b2) else {
                            continue;
                        };
                        hit[row_hit + ox] = 1;
                        remaining -= 1;
                        let (sx, sy) = mesh.refine_with_patch(patch, tri, ox_f, oy_f, s0, t0);
                        let dst_px = &mut dst_line[ox * out_bpp..(ox + 1) * out_bpp];
                        shade_pixel_direct(
                            sx, sy, filter, is_mask, clamp_edge, px, in_fmt, palette, &src_t.dec,
                            src_max, ch, iw_i, ih_i, iw_f, ih_f, out_fmt, dst_t, dst_max, dst_px,
                        )?;
                    }
                }
            }
            return Ok(());
        }

        // 密窓展開高速経路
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
                let src_row = rw * in_bpp;
                let (rx_end, ry_end) = (rx0 + rw as i64 - 1, ry0 + rh as i64 - 1);
                for (step, &ti) in candidates.iter().rev().enumerate() {
                    if remaining == 0 {
                        break;
                    }
                    if step % 32 == 31 && mon.canceled() {
                        return Err(EngineError::Canceled);
                    }
                    let Some(tri) = mesh.tris.get(ti as usize) else {
                        continue;
                    };
                    let x_lo = clamp_floor_tile(tri.out_bounds[0] - 0.6, t.x, t.right());
                    let x_hi = clamp_ceil_tile(tri.out_bounds[1] + 0.6, t.x, t.right());
                    let y_lo = clamp_floor_tile(tri.out_bounds[2] - 0.6, t.y, t.bottom());
                    let y_hi = clamp_ceil_tile(tri.out_bounds[3] + 0.6, t.y, t.bottom());
                    if x_lo >= x_hi || y_lo >= y_hi {
                        continue;
                    }
                    let patch = &mesh.patches[tri.cell_idx as usize];
                    let oy_lo = (y_lo - t.y) as usize;
                    let oy_hi = (y_hi - t.y) as usize;
                    for oy in oy_lo..oy_hi {
                        if (oy - oy_lo) % 32 == 31 && mon.canceled() {
                            return Err(EngineError::Canceled);
                        }
                        let oy_f = t.y as f64 + oy as f64 + 0.5;
                        let Some((ox_lo, ox_hi, b1, b2)) = tri.scanline_span(oy_f, t.x, x_lo, x_hi)
                        else {
                            continue;
                        };
                        let row_hit = oy * tw;
                        let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];
                        for ox in ox_lo..ox_hi {
                            if hit[row_hit + ox] != 0 {
                                continue;
                            }
                            let ox_f = t.x as f64 + ox as f64 + 0.5;
                            let Some((s0, t0)) = tri.hit_barycentric_row(ox_f, b1, b2) else {
                                continue;
                            };
                            hit[row_hit + ox] = 1;
                            remaining -= 1;
                            let (sx, sy) = mesh.refine_with_patch(patch, tri, ox_f, oy_f, s0, t0);
                            let ix = sx.floor() as i64;
                            let iy = sy.floor() as i64;
                            let (cx, cy) = if clamp_edge {
                                (ix.clamp(0, iw_i - 1), iy.clamp(0, ih_i - 1))
                            } else if ix < 0 || ix >= iw_i || iy < 0 || iy >= ih_i {
                                continue;
                            } else {
                                (ix, iy)
                            };
                            let d = ox * out_bpp;
                            if (rx0..=rx_end).contains(&cx) && (ry0..=ry_end).contains(&cy) {
                                let lx = (cx - rx0) as usize;
                                let ly = (cy - ry0) as usize;
                                let s = ly * src_row + lx * in_bpp;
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
                            } else if let Some(src_px) = px.pixel(cx as u32, cy as u32) {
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
                    }
                }
                return Ok(());
            }
            WarpFilter::Bilinear => SmoothFilter::Bilinear,
            WarpFilter::Lanczos3 => SmoothFilter::Lanczos3,
        };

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

        let rx_max = rx0 + rw as i64 - 1;
        let ry_max = ry0 + rh as i64 - 1;
        let lin_row = rw * ch;
        let safe_x_min = rx0.max(0);
        let safe_x_max = rx_max.min(iw_i - 1);
        let safe_y_min = ry0.max(0);
        let safe_y_max = ry_max.min(ih_i - 1);

        // 最頻ホットパス（レベル 1〜3 プレビュー＆8 ビット透明カラー出力：Bilinear + RGBA8）の分岐なし特化ループ
        if smooth == SmoothFilter::Bilinear && !is_mask && ch == 4 && out_fmt == PixelFormat::Rgba8
        {
            for (step, &ti) in candidates.iter().rev().enumerate() {
                if remaining == 0 {
                    break;
                }
                if step % 32 == 31 && mon.canceled() {
                    return Err(EngineError::Canceled);
                }
                let Some(tri) = mesh.tris.get(ti as usize) else {
                    continue;
                };
                let x_lo = clamp_floor_tile(tri.out_bounds[0] - 0.6, t.x, t.right());
                let x_hi = clamp_ceil_tile(tri.out_bounds[1] + 0.6, t.x, t.right());
                let y_lo = clamp_floor_tile(tri.out_bounds[2] - 0.6, t.y, t.bottom());
                let y_hi = clamp_ceil_tile(tri.out_bounds[3] + 0.6, t.y, t.bottom());
                if x_lo >= x_hi || y_lo >= y_hi {
                    continue;
                }
                let patch = &mesh.patches[tri.cell_idx as usize];
                let oy_lo = (y_lo - t.y) as usize;
                let oy_hi = (y_hi - t.y) as usize;
                for oy in oy_lo..oy_hi {
                    if (oy - oy_lo) % 32 == 31 && mon.canceled() {
                        return Err(EngineError::Canceled);
                    }
                    let oy_f = t.y as f64 + oy as f64 + 0.5;
                    let Some((ox_lo, ox_hi, b1, b2)) = tri.scanline_span(oy_f, t.x, x_lo, x_hi)
                    else {
                        continue;
                    };
                    let row_hit = oy * tw;
                    let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];
                    for ox in ox_lo..ox_hi {
                        if hit[row_hit + ox] != 0 {
                            continue;
                        }
                        let ox_f = t.x as f64 + ox as f64 + 0.5;
                        let Some((s0, t0)) = tri.hit_barycentric_row(ox_f, b1, b2) else {
                            continue;
                        };
                        hit[row_hit + ox] = 1;
                        remaining -= 1;
                        let (sx, sy) = mesh.refine_with_patch(patch, tri, ox_f, oy_f, s0, t0);
                        let dst_px = &mut dst_line[ox * 4..ox * 4 + 4];
                        if !clamp_edge
                            && (sx < -1.5 || sx > iw_f + 1.5 || sy < -1.5 || sy > ih_f + 1.5)
                        {
                            continue;
                        }
                        let (bx, wx0, wx1) = bilinear_weights(sx);
                        let (by, wy0, wy1) = bilinear_weights(sy);
                        if bx >= safe_x_min
                            && bx < safe_x_max
                            && by >= safe_y_min
                            && by < safe_y_max
                        {
                            let lx0 = (bx - rx0) as usize * 4;
                            let ly0 = (by - ry0) as usize * lin_row;
                            let r0 = &lin[ly0..ly0 + lin_row];
                            let r1 = &lin[ly0 + lin_row..ly0 + 2 * lin_row];
                            let acc = bilinear_inner_4(r0, r1, lx0, wx0, wx1, wy0, wy1);
                            if acc[3] == 1.0 {
                                let clamp01_f32 = |v: f32| {
                                    if v <= 0.0 || v.is_nan() {
                                        0.0
                                    } else if v >= 1.0 {
                                        1.0
                                    } else {
                                        v
                                    }
                                };
                                dst_px[0] = dst_t.encode(clamp01_f32(acc[0])) as u8;
                                dst_px[1] = dst_t.encode(clamp01_f32(acc[1])) as u8;
                                dst_px[2] = dst_t.encode(clamp01_f32(acc[2])) as u8;
                                dst_px[3] = 255;
                            } else {
                                write_linear_pixel(PixelFormat::Rgba8, dst_t, 255, acc, dst_px);
                            }
                        } else if clamp_edge
                            || (bx.saturating_add(1) >= 0
                                && bx < iw_i
                                && by.saturating_add(1) >= 0
                                && by < ih_i)
                        {
                            let acc = convolve_direct(
                                px,
                                in_fmt,
                                palette,
                                &src_t.dec,
                                src_max,
                                false,
                                4,
                                iw_i,
                                ih_i,
                                clamp_edge,
                                bx,
                                by,
                                &[wx0, wx1],
                                &[wy0, wy1],
                            )?;
                            write_linear_pixel(PixelFormat::Rgba8, dst_t, 255, acc, dst_px);
                        }
                    }
                }
            }
            return Ok(());
        }

        for (step, &ti) in candidates.iter().rev().enumerate() {
            if remaining == 0 {
                break;
            }
            if step % 32 == 31 && mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let Some(tri) = mesh.tris.get(ti as usize) else {
                continue;
            };
            let x_lo = clamp_floor_tile(tri.out_bounds[0] - 0.6, t.x, t.right());
            let x_hi = clamp_ceil_tile(tri.out_bounds[1] + 0.6, t.x, t.right());
            let y_lo = clamp_floor_tile(tri.out_bounds[2] - 0.6, t.y, t.bottom());
            let y_hi = clamp_ceil_tile(tri.out_bounds[3] + 0.6, t.y, t.bottom());
            if x_lo >= x_hi || y_lo >= y_hi {
                continue;
            }
            let patch = &mesh.patches[tri.cell_idx as usize];
            let oy_lo = (y_lo - t.y) as usize;
            let oy_hi = (y_hi - t.y) as usize;
            for oy in oy_lo..oy_hi {
                if (oy - oy_lo) % 32 == 31 && mon.canceled() {
                    return Err(EngineError::Canceled);
                }
                let oy_f = t.y as f64 + oy as f64 + 0.5;
                let Some((ox_lo, ox_hi, b1, b2)) = tri.scanline_span(oy_f, t.x, x_lo, x_hi) else {
                    continue;
                };
                let row_hit = oy * tw;
                let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];
                for ox in ox_lo..ox_hi {
                    if hit[row_hit + ox] != 0 {
                        continue;
                    }
                    let ox_f = t.x as f64 + ox as f64 + 0.5;
                    let Some((s0, t0)) = tri.hit_barycentric_row(ox_f, b1, b2) else {
                        continue;
                    };
                    hit[row_hit + ox] = 1;
                    remaining -= 1;
                    let (sx, sy) = mesh.refine_with_patch(patch, tri, ox_f, oy_f, s0, t0);
                    let dst_px = &mut dst_line[ox * out_bpp..(ox + 1) * out_bpp];
                    shade_pixel_window(
                        sx, sy, smooth, is_mask, clamp_edge, px, in_fmt, palette, &src_t.dec,
                        src_max, &lin, lin_row, ch, rx0, ry0, safe_x_min, safe_x_max, safe_y_min,
                        safe_y_max, iw_i, ih_i, iw_f, ih_f, out_fmt, dst_t, dst_max, dst_px,
                    )?;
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

/// 全体の描画と範囲の描画の共通本体。
fn warp_value(
    p: &WarpParams,
    inputs: &[&Value],
    cx: &mut ApplyCx<'_>,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Applied, EngineError> {
    cx.check()?;
    let img = image_of(inputs[0], Warp::ID)?;
    if let Err(issues) = check_params(p, img.px.format(), cx.limits.max_dim) {
        return Err(if issues.0.iter().any(|i| i.code == IssueCode::TooLarge) {
            EngineError::Limit("出力が大きすぎます".into())
        } else {
            EngineError::Invalid(issues)
        });
    }
    let (iw, ih) = (img.px.width(), img.px.height());
    let (x0, y0, ow_u64, oh_u64) = output_bounds_exact(p, u64::from(iw), u64::from(ih));
    let out_fmt = out_format(p, img.px.format());
    let out_shape = Shape::Image {
        w: Dim::Exact(ow_u64),
        h: Dim::Exact(oh_u64),
        fmt: out_fmt,
    };
    cx.limits.check(&out_shape).map_err(EngineError::Limit)?;
    let (ow, oh) = (
        u32::try_from(ow_u64).map_err(|_| EngineError::Limit("出力が大きすぎます".into()))?,
        u32::try_from(oh_u64).map_err(|_| EngineError::Limit("出力が大きすぎます".into()))?,
    );

    let region_picked: Option<(Tiles, Option<&Raster>)> = match region {
        Some((tiles, base)) => Some((pick_of(tiles, 0, ow, oh), base_image(base)?)),
        None => None,
    };

    if is_identity(p) {
        cx.check()?;
        let px = match &region_picked {
            None => img.px.clone(),
            Some((pick, base)) => Raster::splice(&img.px, pick, *base)?,
        };
        return Ok(Applied {
            value: Value::Image(Arc::new(Image {
                px,
                meta: img.meta.clone(),
            })),
            space: Some(SpaceMap::Identity),
            time: None,
            state: None,
        });
    }

    if p.filter != WarpFilter::Nearest && !p.outside.is_mask() {
        warn_assumed_linear(cx, &img.meta, None);
    }

    let mesh = Arc::new(WarpMesh::build(
        p,
        Size { w: iw, h: ih },
        IRect::new(x0, y0, ow, oh),
        cx.mon,
    )?);
    let region_ref = region_picked.as_ref().map(|(pick, base)| (pick, *base));
    let px = warp_mesh_raster(
        &img.px, mesh, p.filter, p.outside, out_fmt, cx.mon, region_ref, false, false,
    )?;

    Ok(Applied {
        value: Value::Image(Arc::new(Image {
            px,
            meta: img.meta.clone(),
        })),
        space: Some(SpaceMap::Reset),
        time: None,
        state: None,
    })
}

impl Op for Warp {
    const ID: &'static str = "image.warp";
    const VERSION: u16 = 1;
    type Params = WarpParams;

    fn signature() -> Signature {
        Signature {
            inputs: &[PortSpec {
                name: "image",
                accepts: &[ValueKind::Image],
                optional: false,
            }],
            lift: Lift::PerFrame,
            numeric: Numeric::Float,
            meta: MetaAccess::Map,
        }
    }

    fn infer(p: &WarpParams, inputs: &[Shape], cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        let Shape::Image { w, h, fmt } = inputs[0] else {
            return Err(Issues::none());
        };
        check_params(p, fmt, cx.limits.max_dim)?;

        let (ow, oh) = infer_dims(p, w, h, cx.limits.max_dim);
        let out_fmt = out_format(p, fmt);
        let key = if p.preview_bounds.is_some() {
            "previewBounds"
        } else {
            "points"
        };
        if ow.max() > cx.limits.max_dim || oh.max() > cx.limits.max_dim {
            return Err(param_issue(key, IssueCode::TooLarge, "出力が大きすぎます"));
        }
        let shape = Shape::Image {
            w: ow,
            h: oh,
            fmt: out_fmt,
        };
        if let Err(msg) = cx.limits.check(&shape) {
            return Err(param_issue(key, IssueCode::TooLarge, msg));
        }
        let space = if is_identity(p) {
            SpaceMap::Identity
        } else {
            SpaceMap::Reset
        };
        Ok(Inferred {
            shape,
            space,
            time: TimeMap::Identity,
            cost: ow.max().saturating_mul(oh.max()),
        })
    }

    fn apply(
        p: &WarpParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        warp_value(p, inputs, cx, None)
    }

    fn numeric_for(p: &WarpParams) -> Numeric {
        if is_identity(p) {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn work_bytes(p: &WarpParams, inputs: &[Shape], out: &Shape) -> Work {
        if is_identity(p)
            || !(WARP_GRID_MIN..=WARP_GRID_MAX).contains(&p.cols)
            || !(WARP_GRID_MIN..=WARP_GRID_MAX).contains(&p.rows)
        {
            return Work::ZERO;
        }
        let Some(Shape::Image { w, h, fmt }) = inputs.first().copied() else {
            return Work::ZERO;
        };
        let (out_w, out_h) = match *out {
            Shape::Image { w: ow, h: oh, .. } => (ow.max(), oh.max()),
            _ => (w.max(), h.max()),
        };
        let (s_x, s_y, _, _, _) = subdiv_params(p.cols, p.rows, p.preview_level);
        let num_cells = u64::from(p.cols).saturating_mul(u64::from(p.rows));
        let num_tris = num_cells
            .saturating_mul(u64::from(s_x))
            .saturating_mul(u64::from(s_y))
            .saturating_mul(2);
        let patches_bytes = num_cells.saturating_mul(std::mem::size_of::<BicubicPatch>() as u64);
        let tris_bytes = num_tris.saturating_mul(std::mem::size_of::<MeshTri>() as u64);
        let verts_bytes = u64::from(s_x)
            .saturating_add(1)
            .saturating_mul(u64::from(s_y).saturating_add(1))
            .saturating_mul(16);
        let tiles_n = out_w
            .div_ceil(u64::from(TILE))
            .saturating_mul(out_h.div_ceil(u64::from(TILE)));
        let offsets_bytes = if tiles_n <= MAX_BUCKET_ENTRIES as u64 {
            // offsets (tiles_n + 1) + 構築時 counts/cursor (tiles_n)
            tiles_n
                .saturating_mul(2)
                .saturating_add(1)
                .saturating_mul(4)
        } else {
            0
        };
        // 保守的上界：全三角形が全タイルを覆う場合でも MAX_BUCKET_ENTRIES（8 MiB）で厳密有界
        let bucket_entries = num_tris
            .saturating_mul(tiles_n)
            .min(MAX_BUCKET_ENTRIES as u64);
        let bucket_bytes = bucket_entries.saturating_mul(4);
        let shared = patches_bytes
            .saturating_add(tris_bytes)
            .saturating_add(verts_bytes)
            .saturating_add(offsets_bytes)
            .saturating_add(bucket_bytes);

        let tile_hit_bytes = out_w
            .min(u64::from(TILE))
            .saturating_mul(out_h.min(u64::from(TILE)));
        // 直接走査フォールバック時のタイル別 `fallback_candidates` 最大容量も含める
        let fallback_cand_bytes = num_tris.saturating_mul(4);
        let base_task = homography_work_bytes(w.max(), h.max(), fmt, p.filter, p.outside).per_task;
        Work {
            shared,
            per_task: base_task
                .saturating_add(tile_hit_bytes)
                .saturating_add(fallback_cand_bytes),
        }
    }

    fn examples() -> Vec<Example<WarpParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        // Catmull-Rom 1/8 オーバーシュートを含む 3×3 制御格子
        let mut overshoot = uniform_warp_grid(3, 3);
        overshoot[0][1] = 0.35;
        overshoot[3][1] = 0.35;
        // 自己交差折り畳み 2×2 格子
        let mut folded = uniform_warp_grid(2, 2);
        folded[4] = [0.85, 0.85];
        folded[5] = [0.25, 0.50];

        vec![
            Example {
                name: "identity-uniform-3x3",
                params: WarpParams::default(),
                inputs: vec![noise(24, 16, PixelFormat::Rgb8, 280)],
            },
            Example {
                name: "arch-expand-across-tiles",
                params: WarpParams {
                    cols: 3,
                    rows: 3,
                    points: warp_preset_grid(WarpPreset::Arch, 3, 3, 0.6),
                    canvas: TransformCanvas::Expand,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Bilinear,
                    preview_bounds: None,
                    preview_level: 0,
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgb8, 281)],
            },
            Example {
                name: "flag-keep-lanczos3-rgba16",
                params: WarpParams {
                    cols: 3,
                    rows: 3,
                    points: warp_preset_grid(WarpPreset::Flag, 3, 3, 0.5),
                    canvas: TransformCanvas::Keep,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Lanczos3,
                    preview_bounds: None,
                    preview_level: 0,
                },
                inputs: vec![noise(40, 30, PixelFormat::Rgba16, 282)],
            },
            Example {
                name: "bulge-clamp-rgb8",
                params: WarpParams {
                    cols: 3,
                    rows: 3,
                    points: warp_preset_grid(WarpPreset::Bulge, 3, 3, 0.45),
                    canvas: TransformCanvas::Keep,
                    outside: OutsideFill::Clamp,
                    filter: WarpFilter::Lanczos3,
                    preview_bounds: None,
                    preview_level: 0,
                },
                inputs: vec![noise(36, 28, PixelFormat::Rgb8, 283)],
            },
            Example {
                name: "mask-gray8-fisheye",
                params: WarpParams {
                    cols: 3,
                    rows: 3,
                    points: warp_preset_grid(WarpPreset::Fisheye, 3, 3, 0.5),
                    canvas: TransformCanvas::Keep,
                    outside: OutsideFill::Mask,
                    filter: WarpFilter::Bilinear,
                    preview_bounds: None,
                    preview_level: 0,
                },
                inputs: vec![noise(48, 36, PixelFormat::Gray8, 284)],
            },
            Example {
                name: "mask-gray16-expand-overshoot",
                params: WarpParams {
                    cols: 3,
                    rows: 3,
                    points: overshoot,
                    canvas: TransformCanvas::Expand,
                    outside: OutsideFill::Mask,
                    filter: WarpFilter::Lanczos3,
                    preview_bounds: None,
                    preview_level: 0,
                },
                inputs: vec![noise(32, 24, PixelFormat::Gray16, 285)],
            },
            Example {
                name: "folded-self-intersect-zorder",
                params: WarpParams {
                    cols: 2,
                    rows: 2,
                    points: folded,
                    canvas: TransformCanvas::Expand,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Bilinear,
                    preview_bounds: None,
                    preview_level: 0,
                },
                inputs: vec![noise(36, 36, PixelFormat::Rgba8, 286)],
            },
            Example {
                name: "grid-8x8-wave",
                params: WarpParams {
                    cols: 8,
                    rows: 8,
                    points: warp_preset_grid(WarpPreset::Wave, 8, 8, 0.4),
                    canvas: TransformCanvas::Keep,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Bilinear,
                    preview_bounds: None,
                    preview_level: 0,
                },
                inputs: vec![noise(44, 32, PixelFormat::Rgb8, 287)],
            },
            Example {
                name: "nearest-indexed-1x1",
                params: WarpParams {
                    cols: 1,
                    rows: 1,
                    points: vec![[0.05, 0.0], [0.95, 0.1], [0.0, 0.95], [1.0, 0.9]],
                    canvas: TransformCanvas::Expand,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Nearest,
                    preview_bounds: None,
                    preview_level: 0,
                },
                inputs: vec![noise(24, 18, PixelFormat::Indexed8, 288)],
            },
            Example {
                name: "preview-bounds-and-level",
                params: WarpParams {
                    cols: 3,
                    rows: 3,
                    points: warp_preset_grid(WarpPreset::Arch, 3, 3, 0.4),
                    canvas: TransformCanvas::Expand,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Bilinear,
                    preview_bounds: Some(IRect::new(-2, -6, 36, 32)),
                    preview_level: 2,
                },
                inputs: vec![noise(30, 22, PixelFormat::GrayA16, 289)],
            },
        ]
    }

    const REGION: bool = true;

    fn reach(p: &WarpParams, inputs: &[Shape]) -> Reach {
        if is_identity(p) {
            return Reach::Same;
        }
        if !(WARP_GRID_MIN..=WARP_GRID_MAX).contains(&p.cols)
            || !(WARP_GRID_MIN..=WARP_GRID_MAX).contains(&p.rows)
            || p.points.len() != (usize::from(p.cols) + 1) * (usize::from(p.rows) + 1)
        {
            return Reach::Global;
        }
        let Some(in_size) = inputs.first().and_then(exact_image_size) else {
            return Reach::Global;
        };
        let (x0, y0, ow_u64, oh_u64) =
            output_bounds_exact(p, u64::from(in_size.w), u64::from(in_size.h));
        let (Ok(ow), Ok(oh)) = (u32::try_from(ow_u64), u32::try_from(oh_u64)) else {
            return Reach::Global;
        };
        if ow == 0 || oh == 0 {
            return Reach::Global;
        }
        let Ok(mesh) = WarpMesh::build(p, in_size, IRect::new(x0, y0, ow, oh), &NoMonitor) else {
            return Reach::Global;
        };
        match mesh.into_reach_data(p.filter.radius(), p.outside.clamp_edge()) {
            Ok(data) => Reach::Warp(data),
            Err(_) => Reach::Global,
        }
    }

    fn effect(p: &WarpParams, _inputs: &[Shape]) -> Area {
        if is_identity(p) {
            Area::Empty
        } else {
            Area::All
        }
    }

    fn param_change(old: &WarpParams, new: &WarpParams, _inputs: &[Shape]) -> Area {
        if old == new || (is_identity(old) && is_identity(new)) {
            Area::Empty
        } else {
            Area::All
        }
    }

    fn apply_region(
        p: &WarpParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(warp_value(p, inputs, cx, Some((tiles, base))))
    }

    fn preview(_p: &WarpParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(p: &WarpParams, level: u8, _inputs: &[Shape], full: &[Shape]) -> WarpParams {
        let filter = match p.filter {
            WarpFilter::Lanczos3 => WarpFilter::Bilinear,
            other => other,
        };
        if is_identity(p) {
            return WarpParams {
                filter,
                ..p.clone()
            };
        }
        let preview_level = level.min(MAX_LEVEL);
        if let Some(r) = p.preview_bounds {
            let origin = scale_point(IPoint { x: r.x, y: r.y }, level);
            return WarpParams {
                filter,
                preview_bounds: Some(IRect::new(
                    origin.x,
                    origin.y,
                    scale_len(r.w, level),
                    scale_len(r.h, level),
                )),
                preview_level,
                ..p.clone()
            };
        }
        if p.canvas == TransformCanvas::Expand
            && let Some(Shape::Image {
                w: Dim::Exact(iw),
                h: Dim::Exact(ih),
                ..
            }) = full.first().copied()
        {
            let (x0, y0, ow, oh) = output_bounds_exact(p, iw, ih);
            let origin = scale_point(IPoint { x: x0, y: y0 }, level);
            let sw = scale_len(u32::try_from(ow).unwrap_or(u32::MAX), level);
            let sh = scale_len(u32::try_from(oh).unwrap_or(u32::MAX), level);
            return WarpParams {
                filter,
                preview_bounds: Some(IRect::new(origin.x, origin.y, sw, sh)),
                preview_level,
                ..p.clone()
            };
        }
        WarpParams {
            filter,
            preview_level,
            ..p.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::NoMonitor;
    use crate::testgen::InputGen;

    #[test]
    fn bicubic_bezier_interpolates_every_grid_point_and_captures_overshoot() {
        // 3×3 制御格子：中央行を持ち上げ、端を下げて Catmull-Rom 1/8 オーバーシュートを起こす
        let mut pts = uniform_warp_grid(3, 3);
        pts[0][1] = 0.4;
        pts[1][1] = 0.0;
        pts[2][1] = 0.0;
        pts[3][1] = 0.4;
        let patches = build_patches(3, 3, &pts, 100.0, 100.0, 0.0, 0.0).unwrap();
        // 全セルの 4 隅が制御点に厳密一致
        for cy in 0..3usize {
            for cx in 0..3usize {
                let patch = &patches[cy * 3 + cx];
                let p_tl = pts[cy * 4 + cx];
                let p_tr = pts[cy * 4 + cx + 1];
                let p_bl = pts[(cy + 1) * 4 + cx];
                let p_br = pts[(cy + 1) * 4 + cx + 1];
                for ((s, t), want) in [
                    ((0.0, 0.0), p_tl),
                    ((1.0, 0.0), p_tr),
                    ((0.0, 1.0), p_bl),
                    ((1.0, 1.0), p_br),
                ] {
                    let got = patch.eval(s, t);
                    assert!(
                        (got[0] - want[0] * 100.0).abs() < 1e-12
                            && (got[1] - want[1] * 100.0).abs() < 1e-12,
                        "cell ({cx},{cy}) ({s},{t}): got {got:?} want {:?}",
                        [want[0] * 100.0, want[1] * 100.0]
                    );
                }
            }
        }
        // 中央セル (1, 0) 上辺 (s = 0.5, t = 0) は 1/8 * (-0.4) = -0.05 (-5.0 px) へオーバーシュートする
        let mid = patches[1].eval(0.5, 0.0);
        assert!(
            (mid[1] - (-5.0)).abs() < 1e-12,
            "Catmull-Rom 1/8 オーバーシュート: {mid:?}"
        );
        // 双 3 次 Bézier 16 制御点の厳密凸包はそのオーバーシュートを完全包含する（min_y = -6.667 <= -5.0）
        let b = patches[1].control_bounds();
        assert!(
            b[2] <= mid[1],
            "Bézier 凸包 min_y {} <= mid_y {}",
            b[2],
            mid[1]
        );
    }

    #[test]
    fn fast_window_direct_and_bruteforce_paths_are_bit_identical_on_self_intersecting_warp() {
        let Value::Image(img) = (InputGen::Noise {
            w: 48,
            h: 40,
            fmt: PixelFormat::Rgba8,
            seed: 9201,
        })
        .generate()
        .unwrap() else {
            panic!();
        };
        // 強い自己交差折り畳み 2×2 格子で z-order 昇順最後優先の一致を照合
        let mut pts = uniform_warp_grid(2, 2);
        pts[4] = [0.9, 0.85];
        pts[5] = [0.2, 0.5];
        let p = WarpParams {
            cols: 2,
            rows: 2,
            points: pts,
            canvas: TransformCanvas::Expand,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Bilinear,
            preview_bounds: None,
            preview_level: 0,
        };
        let (x0, y0, ow, oh) = output_bounds_exact(&p, 48, 40);
        let mesh = Arc::new(
            WarpMesh::build(
                &p,
                Size { w: 48, h: 40 },
                IRect::new(x0, y0, ow as u32, oh as u32),
                &NoMonitor,
            )
            .unwrap(),
        );

        for filter in [
            WarpFilter::Nearest,
            WarpFilter::Bilinear,
            WarpFilter::Lanczos3,
        ] {
            for outside in [OutsideFill::Transparent, OutsideFill::Clamp] {
                let fast = warp_mesh_raster(
                    &img.px,
                    Arc::clone(&mesh),
                    filter,
                    outside,
                    PixelFormat::Rgba8,
                    &NoMonitor,
                    None,
                    false,
                    false,
                )
                .unwrap();
                let direct = warp_mesh_raster(
                    &img.px,
                    Arc::clone(&mesh),
                    filter,
                    outside,
                    PixelFormat::Rgba8,
                    &NoMonitor,
                    None,
                    true,
                    false,
                )
                .unwrap();
                let brute = warp_mesh_raster(
                    &img.px,
                    Arc::clone(&mesh),
                    filter,
                    outside,
                    PixelFormat::Rgba8,
                    &NoMonitor,
                    None,
                    false,
                    true,
                )
                .unwrap();
                assert_eq!(fast, direct, "fast vs direct: {filter:?} {outside:?}");
                assert_eq!(fast, brute, "fast vs brute: {filter:?} {outside:?}");
            }
        }
    }

    #[test]
    fn collapsed_degenerate_patch_and_presets_never_produce_nan() {
        // 全制御点が同一点 (0.5, 0.5) に潰れた特異ヤコビアン格子でも NaN / panic ゼロ
        let collapsed = vec![[0.5, 0.5]; 16];
        let p = WarpParams {
            cols: 3,
            rows: 3,
            points: collapsed,
            canvas: TransformCanvas::Keep,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Bilinear,
            preview_bounds: None,
            preview_level: 0,
        };
        let mesh = Arc::new(
            WarpMesh::build(
                &p,
                Size { w: 20, h: 20 },
                IRect::new(0, 0, 20, 20),
                &NoMonitor,
            )
            .unwrap(),
        );
        assert!(mesh.tris.is_empty());

        for preset in [
            WarpPreset::Arch,
            WarpPreset::Flag,
            WarpPreset::Bulge,
            WarpPreset::Fisheye,
            WarpPreset::Wave,
        ] {
            assert_eq!(
                warp_preset_grid(preset, 3, 3, 0.0),
                uniform_warp_grid(3, 3),
                "{preset:?} bend=0 は厳密均一格子"
            );
            let pts = warp_preset_grid(preset, 4, 3, 0.8);
            assert_eq!(pts.len(), 20);
            assert!(pts.iter().all(|&[x, y]| x.is_finite()
                && y.is_finite()
                && (WARP_COORD_MIN..=WARP_COORD_MAX).contains(&x)
                && (WARP_COORD_MIN..=WARP_COORD_MAX).contains(&y)));
        }
    }

    /// M1 回帰：極細の針状三角形（`|denom| > 1e-12` かつ `a1, a2` が巨大）でも `scanline_span` が
    /// 桁落ちでヒット画素を取りこぼさず、`fast == direct == brute` を 1 ビット維持する。
    #[test]
    fn needle_triangle_scanline_span_never_misses_hit_pixels() {
        let p0 = [0.0f64, 0.0];
        let p1 = [100.0f64, 100.0];
        let p2 = [100.0f64, 100.0 + 1e-13];
        let e1 = [p1[0] - p0[0], p1[1] - p0[1]];
        let e2 = [p2[0] - p0[0], p2[1] - p0[1]];
        let denom = e1[0] * e2[1] - e2[0] * e1[1];
        assert!(
            denom.abs() > 1e-12,
            "針状三角形がメッシュ登録閾値を超える: {denom:e}"
        );
        let inv_denom = 1.0 / denom;
        let a1 = e2[1] * inv_denom;
        let a2 = -e1[1] * inv_denom;
        let a0 = (e1[1] - e2[1]) * inv_denom;
        let inv_slope = |a: f64| if a.abs() > 1e-12 { 1.0 / a } else { 0.0 };
        let tri = MeshTri {
            v0: p0,
            e1,
            e2,
            inv_denom,
            a1,
            a2,
            a0,
            inv_a1: inv_slope(a1),
            inv_a2: inv_slope(a2),
            inv_a0: inv_slope(a0),
            st0: [0.0, 0.0],
            st1: [1.0, 0.0],
            st2: [1.0, 1.0],
            st_min: [0.0, 0.0],
            st_max: [1.0, 1.0],
            clamp_s_lo: 0.0,
            clamp_s_hi: 1.0,
            clamp_t_lo: 0.0,
            clamp_t_hi: 1.0,
            out_bounds: [0.0, 100.0, 0.0, 100.0 + 1e-13],
            in_bounds: [0.0, 100.0, 0.0, 100.0],
            tight_in_bounds: [0.0, 100.0, 0.0, 100.0],
            cell_idx: 0,
            cell_x: 0,
            cell_y: 0,
        };
        let mut hit_count = 0usize;
        for oy in 0..101usize {
            let oy_f = oy as f64 + 0.5;
            let span = tri.scanline_span(oy_f, 0, 0, 101);
            for ox in 0..101usize {
                let ox_f = ox as f64 + 0.5;
                if tri.hit_barycentric(ox_f, oy_f).is_some() {
                    hit_count += 1;
                    let (lo, hi, b1, b2) =
                        span.expect("ヒット画素を含む行が scanline_span で空にならないこと");
                    assert!(
                        (lo..hi).contains(&ox),
                        "針状三角形のヒット画素 ({ox}, {oy}) が scanline_span [{lo}..{hi}) から漏れた"
                    );
                    assert!(tri.hit_barycentric_row(ox_f, b1, b2).is_some());
                }
            }
        }
        assert!(hit_count > 0, "対角線上でヒット画素が存在すること");

        // 針状セルを含む 1×1 ワープ格子で fast == direct == brute 1 ビット完全一致
        let Value::Image(img) = (InputGen::Noise {
            w: 64,
            h: 64,
            fmt: PixelFormat::Rgba8,
            seed: 9202,
        })
        .generate()
        .unwrap() else {
            panic!();
        };
        let p = WarpParams {
            cols: 1,
            rows: 1,
            points: vec![[0.0, 0.0], [1.0, 1.0], [0.0, 0.0], [1.0, 1.0 + 1e-9]],
            canvas: TransformCanvas::Keep,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Bilinear,
            preview_bounds: None,
            preview_level: 0,
        };
        let mesh = Arc::new(
            WarpMesh::build(
                &p,
                Size { w: 64, h: 64 },
                IRect::new(0, 0, 64, 64),
                &NoMonitor,
            )
            .unwrap(),
        );
        let fast = warp_mesh_raster(
            &img.px,
            Arc::clone(&mesh),
            WarpFilter::Bilinear,
            OutsideFill::Transparent,
            PixelFormat::Rgba8,
            &NoMonitor,
            None,
            false,
            false,
        )
        .unwrap();
        let direct = warp_mesh_raster(
            &img.px,
            Arc::clone(&mesh),
            WarpFilter::Bilinear,
            OutsideFill::Transparent,
            PixelFormat::Rgba8,
            &NoMonitor,
            None,
            true,
            false,
        )
        .unwrap();
        let brute = warp_mesh_raster(
            &img.px,
            Arc::clone(&mesh),
            WarpFilter::Bilinear,
            OutsideFill::Transparent,
            PixelFormat::Rgba8,
            &NoMonitor,
            None,
            false,
            true,
        )
        .unwrap();
        assert_eq!(fast, direct);
        assert_eq!(fast, brute);
    }

    /// m1 回帰：未検証の不正 `WarpParams`（`cols = 0`・`rows = 9`・`points` 個数不足）を直接渡してもパニックしない。
    #[test]
    fn unvalidated_params_never_panic() {
        let shape = Shape::Image {
            w: Dim::Exact(64),
            h: Dim::Exact(64),
            fmt: PixelFormat::Rgba8,
        };
        let bad_cases = [
            WarpParams {
                cols: 0,
                rows: 3,
                points: vec![],
                canvas: TransformCanvas::Expand,
                ..WarpParams::default()
            },
            WarpParams {
                cols: 3,
                rows: 9,
                points: uniform_warp_grid(3, 3),
                canvas: TransformCanvas::Expand,
                ..WarpParams::default()
            },
            WarpParams {
                cols: 3,
                rows: 3,
                points: vec![[0.0, 0.0]],
                canvas: TransformCanvas::Expand,
                ..WarpParams::default()
            },
        ];
        for bad in &bad_cases {
            let _ = output_bounds_exact(bad, 64, 64);
            let _ = subdiv_params(bad.cols, bad.rows, bad.preview_level);
            assert!(
                WarpMesh::build(
                    bad,
                    Size { w: 64, h: 64 },
                    IRect::new(0, 0, 64, 64),
                    &NoMonitor
                )
                .is_err()
            );
            assert_eq!(Warp::reach(bad, &[shape]), Reach::Global);
            if !(WARP_GRID_MIN..=WARP_GRID_MAX).contains(&bad.cols)
                || !(WARP_GRID_MIN..=WARP_GRID_MAX).contains(&bad.rows)
            {
                assert_eq!(Warp::work_bytes(bad, &[shape], &shape), Work::ZERO);
            }
        }
    }
}
