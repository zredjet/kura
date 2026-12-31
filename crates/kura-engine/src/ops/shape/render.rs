//! `shape.render` v1：図形 7 種・自由 3 次ベジェパス描画操作（M25 段 2。docs/editing.md §25.3）。
//!
//! - 0 入力・`Lift::None`・`MetaAccess::Write`・`REGION = false`・`Preview::Scaled`・`Numeric::Float`。
//! - 7 プリミティブ（矩形・角丸矩形・楕円・多角形・星・線・矢印）と自由 3 次ベジェパスを共通の
//!   [`VectorPath`] パイプラインで描画するため、[`shape_to_vector_path`] によるベクターパス変換前後で
//!   1 ビット完全一致する。
//! - 内側ストロークは塗り描画後に閉パスの `tiny-skia::Mask` で `2 × width` をクリップ上塗り、
//!   外側ストロークは一時 `Pixmap` へ `2 × width` 描画→本体 `BlendMode::Clear` 抜き→
//!   `BlendMode::Plus` 合成で半透明塗りの内部透けゼロと不透明塗りの境界シームゼロを両立する。
//! - 超越関数はすべて [`crate::math`] を経由し、OS `libm`・`HashMap`・`unwrap`/`expect` を一切使わない。

use std::f64::consts::{PI, SQRT_2};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;
use tiny_skia::{
    BlendMode, FillRule as TsFillRule, LineCap, Mask, Paint, Path, PathBuilder, Pixmap,
    PixmapPaint, Stroke, StrokeDash, Transform,
};

use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::mapping::{SpaceMap, TimeMap};
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::util::param_issue;
use crate::ops::vector::{
    GradientStop, StrokeJoin, VectorFill, empty_transparent_raster, make_fill_paint,
    unpremultiply_rgba8_slice, validate_vector_fill, vector_fill_is_visible,
};
use crate::render::preview::{MAX_LEVEL, Preview, scale_len};
use crate::shape::{Dim, Shape};
use crate::value::{Image, ImageMeta, PixelFormat, Raster, TILE, Value};

/// 90° 円弧を 3 次ベジェ 1 セグメントで近似する凍結定数 $\kappa = 4(\sqrt{2} - 1) / 3$。
const KAPPA: f64 = 4.0 * (SQRT_2 - 1.0) / 3.0;

/// 図形幅・高さの下限（px）。
pub const MIN_SHAPE_DIM: f64 = 1.0;

/// 図形幅・高さ・座標絶対値の上限（px）。
pub const MAX_SHAPE_COORD: f64 = 32_768.0;

/// 多角形の辺数・星の頂点数の最小値。
pub const MIN_POLY_SIDES: u32 = 3;

/// 多角形の辺数・星の頂点数の最大値。
pub const MAX_POLY_SIDES: u32 = 64;

/// 星の内径比の最小値。
pub const MIN_STAR_RATIO: f64 = 0.05;

/// 星の内径比の最大値。
pub const MAX_STAR_RATIO: f64 = 0.95;

/// 回転角の絶対値上限（度）。
pub const MAX_ROTATION_DEG: f64 = 360.0;

/// 矢印の鏃長さ・幅の下限（px）。
pub const MIN_ARROW_HEAD: f64 = 2.0;

/// 矢印の鏃長さ・幅の上限（px）。
pub const MAX_ARROW_HEAD: f64 = 500.0;

/// 自由ベクターパスの合計ノード上限。
pub const MAX_VECTOR_NODES: usize = 16_384;

/// 自由ベクターパスのサブパス数上限（空サブパス大量送り DoS 防止）。
pub const MAX_VECTOR_SUBPATHS: usize = 4_096;

/// ストローク幅の上限（px）。
pub const MAX_STROKE_WIDTH: f64 = 500.0;

/// マイター限界の下限。
pub const MIN_MITER_LIMIT: f64 = 1.0;

/// マイター限界の上限。
pub const MAX_MITER_LIMIT: f64 = 100.0;

/// 破線パターンの要素数上限。
pub const MAX_DASH_LEN: usize = 16;

/// 破線パターンの 1 要素あたり上限（px）。
pub const MAX_DASH_ELEM: f64 = 32_768.0;

/// 非空破線パターンの最小合計長（極小総和での `tiny-skia` 破線爆発防止）。
pub const MIN_DASH_SUM: f64 = 1e-3;

/// 破線パターンの最大繰り返し回数（巨大パス × 極小破線での OOM/ハング防止）。
pub const MAX_DASH_CYCLES: f64 = 65_536.0;

/// 破線オフセットの絶対値上限（px）。
pub const MAX_DASH_OFFSET: f64 = 10_000.0;

/// 0 長さ線・矢印・退化開サブパスの判定しきい値（px）。
pub const ZERO_LEN_EPS: f64 = 1e-6;

fn default_true() -> bool {
    true
}

fn default_miter_limit() -> f64 {
    4.0
}

/// 自由ベクターパスの塗りつぶし規則。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VectorFillRule {
    /// 非ゼロワインディング規則（既定）。
    #[default]
    NonZero,
    /// 偶奇規則。
    EvenOdd,
}

impl VectorFillRule {
    #[inline]
    fn to_tiny_skia(self) -> TsFillRule {
        match self {
            Self::NonZero => TsFillRule::Winding,
            Self::EvenOdd => TsFillRule::EvenOdd,
        }
    }
}

/// 3 次ベジェパスの 1 アンカー点（接線ハンドルはアンカー基準相対オフセット）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BezierNode {
    /// アンカー座標 `[x, y]`（`[-32768, 32768]`）。
    pub anchor: [f64; 2],
    /// 入射側接線ハンドル `[dx, dy]`（アンカーからの相対オフセット）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle_in: Option<[f64; 2]>,
    /// 出射側接線ハンドル `[dx, dy]`（アンカーからの相対オフセット）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle_out: Option<[f64; 2]>,
}

/// 3 次ベジェパスの 1 サブパス（開パスまたは閉パス）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VectorSubpath {
    /// 閉じたサブパスなら `true`、開いたサブパスなら `false`。
    pub closed: bool,
    /// アンカー点列。
    pub nodes: Vec<BezierNode>,
}

/// 複数サブパスから成る自由 3 次ベジェパス。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VectorPath {
    /// サブパス列（最大 4,096 個、合計ノード最大 16,384 個）。
    pub subpaths: Vec<VectorSubpath>,
    /// 塗りつぶし規則（既定 `nonZero`）。
    #[serde(default)]
    pub fill_rule: VectorFillRule,
}

/// 図形 7 種および自由 3 次ベジェパス仕様（`shape.render` の `shape` 引数）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind",
    deny_unknown_fields
)]
pub enum ShapeKind {
    /// 矩形（`[0, width] × [0, height]`）。
    Rect { width: f64, height: f64 },
    /// 角丸矩形（4 隅対称、`radius` は `0..=min(width, height)/2` へクランプ）。
    RoundedRect {
        width: f64,
        height: f64,
        radius: f64,
    },
    /// 楕円（`[0, width] × [0, height]` に内接）。
    Ellipse { width: f64, height: f64 },
    /// 正多角形（`sides ∈ 3..=64`、`rotationDeg ∈ -360..=360`）。
    Polygon {
        width: f64,
        height: f64,
        sides: u32,
        #[serde(default)]
        rotation_deg: f64,
    },
    /// 星（`points ∈ 3..=64`、`innerRatio ∈ 0.05..=0.95`、`rotationDeg ∈ -360..=360`）。
    Star {
        width: f64,
        height: f64,
        points: u32,
        inner_ratio: f64,
        #[serde(default)]
        rotation_deg: f64,
    },
    /// 直線（開パス）。
    Line { x1: f64, y1: f64, x2: f64, y2: f64 },
    /// 矢印（軸線後退＋鏃三角形、0 長さ・短軸クランプ防御付き）。
    Arrow {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        head_length: f64,
        head_width: f64,
        #[serde(default)]
        start_head: bool,
        #[serde(default = "default_true")]
        end_head: bool,
    },
    /// 自由 3 次ベジェパス。
    Path { path: VectorPath },
}

impl Default for ShapeKind {
    fn default() -> Self {
        Self::Rect {
            width: 200.0,
            height: 120.0,
        }
    }
}

/// ストロークの配置位置（閉パス専用；開パスは `center` 扱い）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StrokeAlign {
    /// パス中央にまたがる（既定）。
    #[default]
    Center,
    /// 閉パスの内側のみ（外へ 0 px はみ出し）。
    Inside,
    /// 閉パスの外側のみ（本体内部への透けゼロ・境界シームゼロ）。
    Outside,
}

/// ストローク端点の形状。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StrokeCap {
    /// 切り落とし（既定）。
    #[default]
    Butt,
    /// 半円。
    Round,
    /// 半幅突出の矩形。
    Square,
}

impl StrokeCap {
    #[inline]
    fn to_tiny_skia(self) -> LineCap {
        match self {
            Self::Butt => LineCap::Butt,
            Self::Round => LineCap::Round,
            Self::Square => LineCap::Square,
        }
    }
}

/// 図形のストローク設定（`shape.render` の `stroke` 引数）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VectorStroke {
    /// ストレート RGBA8 色。
    pub color: [u8; 4],
    /// 線幅（`0.0..=500.0`、`0.0` はなし扱い）。
    pub width: f64,
    /// 線配置（`center` / `inside` / `outside`）。
    #[serde(default)]
    pub align: StrokeAlign,
    /// 端点形状（`butt` / `round` / `square`）。
    #[serde(default)]
    pub cap: StrokeCap,
    /// 角結合（`miter` / `round` / `bevel`）。
    #[serde(default)]
    pub join: StrokeJoin,
    /// マイター限界（`1.0..=100.0`、既定 `4.0`）。
    #[serde(default = "default_miter_limit")]
    pub miter_limit: f64,
    /// 破線パターン（最大 16 要素、非負・非空時総和 `>= 1e-3`、奇数長は 2 倍複製）。
    #[serde(default)]
    pub dash: Vec<f64>,
    /// 破線位相オフセット（`-10000.0..=10000.0`）。
    #[serde(default)]
    pub dash_offset: f64,
}

impl VectorStroke {
    #[inline]
    fn is_visible(&self) -> bool {
        self.width > 0.0 && self.color[3] > 0
    }
}

/// `shape.render` v1 の引数（全 4 キー・`schema().params` と 1:1 一致）。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct ShapeRenderParams {
    /// 図形またはベクターパス仕様。
    pub shape: ShapeKind,
    /// 塗り設定（`text.render` 共通）。
    pub fill: VectorFill,
    /// 線設定（`None` は線なし）。
    pub stroke: Option<VectorStroke>,
    /// 隠しプレビューレベル（`0..=3`、`Preview::Scaled` 用）。
    pub scale_level: u8,
}

/// `shape_bounds` が返す決定的な幾何切り出し矩形（段 4 `kura-core` 0 ドリフト配置・実寸解決共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapeBounds {
    /// レイアウト座標系における等倍出力左上の原点 X（整数 px）。
    pub origin_x: i64,
    /// レイアウト座標系における等倍出力左上の原点 Y（整数 px）。
    pub origin_y: i64,
    /// 等倍（`scaleLevel = 0`）切り出し幅（px、`>= 1`）。
    pub full_width: u32,
    /// 等倍（`scaleLevel = 0`）切り出し高さ（px、`>= 1`）。
    pub full_height: u32,
    /// 指定 `scaleLevel` での出力幅（px、`>= 1`）。
    pub width: u32,
    /// 指定 `scaleLevel` での出力高さ（px、`>= 1`）。
    pub height: u32,
    /// 実効描画ゼロ（`1×1` 完全透明 `Tile::Zero`）なら `true`。
    pub empty: bool,
}

// ── 引数検証 ──────────────────────────────────────────────────────────────────

#[inline]
fn dim_ok(v: f64) -> bool {
    v.is_finite() && (MIN_SHAPE_DIM..=MAX_SHAPE_COORD).contains(&v)
}

#[inline]
fn coord_ok(v: f64) -> bool {
    v.is_finite() && (-MAX_SHAPE_COORD..=MAX_SHAPE_COORD).contains(&v)
}

#[inline]
fn pt_ok(p: [f64; 2]) -> bool {
    coord_ok(p[0]) && coord_ok(p[1])
}

/// [`ShapeKind`] の値域・ノード上限・サブパス数上限を検証する。
pub fn validate_shape_kind(shape: &ShapeKind) -> Result<(), Issues> {
    match shape {
        ShapeKind::Rect { width, height } | ShapeKind::Ellipse { width, height } => {
            if !dim_ok(*width) || !dim_ok(*height) {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "図形の幅・高さは 1〜32768 の有限値で指定します",
                ));
            }
            Ok(())
        }
        ShapeKind::RoundedRect {
            width,
            height,
            radius,
        } => {
            if !dim_ok(*width) || !dim_ok(*height) {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "角丸矩形の幅・高さは 1〜32768 の有限値で指定します",
                ));
            }
            if !radius.is_finite() || !(0.0..=MAX_SHAPE_COORD).contains(radius) {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "角丸半径は 0〜32768 の有限値で指定します",
                ));
            }
            Ok(())
        }
        ShapeKind::Polygon {
            width,
            height,
            sides,
            rotation_deg,
        } => {
            if !dim_ok(*width) || !dim_ok(*height) {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "多角形の幅・高さは 1〜32768 の有限値で指定します",
                ));
            }
            if !(MIN_POLY_SIDES..=MAX_POLY_SIDES).contains(sides) {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "多角形の辺数は 3〜64 で指定します",
                ));
            }
            if !rotation_deg.is_finite()
                || !(-MAX_ROTATION_DEG..=MAX_ROTATION_DEG).contains(rotation_deg)
            {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "回転角は -360〜360 の有限値で指定します",
                ));
            }
            Ok(())
        }
        ShapeKind::Star {
            width,
            height,
            points,
            inner_ratio,
            rotation_deg,
        } => {
            if !dim_ok(*width) || !dim_ok(*height) {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "星の幅・高さは 1〜32768 の有限値で指定します",
                ));
            }
            if !(MIN_POLY_SIDES..=MAX_POLY_SIDES).contains(points) {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "星の頂点数は 3〜64 で指定します",
                ));
            }
            if !inner_ratio.is_finite() || !(MIN_STAR_RATIO..=MAX_STAR_RATIO).contains(inner_ratio)
            {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "星の内径比は 0.05〜0.95 の有限値で指定します",
                ));
            }
            if !rotation_deg.is_finite()
                || !(-MAX_ROTATION_DEG..=MAX_ROTATION_DEG).contains(rotation_deg)
            {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "回転角は -360〜360 の有限値で指定します",
                ));
            }
            Ok(())
        }
        ShapeKind::Line { x1, y1, x2, y2 } => {
            if !coord_ok(*x1) || !coord_ok(*y1) || !coord_ok(*x2) || !coord_ok(*y2) {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "線の座標は -32768〜32768 の有限値で指定します",
                ));
            }
            Ok(())
        }
        ShapeKind::Arrow {
            x1,
            y1,
            x2,
            y2,
            head_length,
            head_width,
            start_head,
            end_head,
        } => {
            if !coord_ok(*x1) || !coord_ok(*y1) || !coord_ok(*x2) || !coord_ok(*y2) {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "矢印の座標は -32768〜32768 の有限値で指定します",
                ));
            }
            if !head_length.is_finite()
                || !(MIN_ARROW_HEAD..=MAX_ARROW_HEAD).contains(head_length)
                || !head_width.is_finite()
                || !(MIN_ARROW_HEAD..=MAX_ARROW_HEAD).contains(head_width)
            {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "矢印の鏃の長さ・幅は 2〜500 の有限値で指定します",
                ));
            }
            // 非退化矢印の鏃翼頂点も [-32768, 32768] に収まることを検証し、
            // shape_to_vector_path -> ShapeKind::Path ラウンドトリップ不変条件を保証する
            if *start_head || *end_head {
                let vp = shape_to_vector_path(shape);
                for sp in &vp.subpaths {
                    for n in &sp.nodes {
                        if !pt_ok(n.anchor) {
                            return Err(param_issue(
                                "shape",
                                IssueCode::OutOfRange,
                                "矢印の鏃頂点が許容座標範囲（-32768〜32768）を超えています",
                            ));
                        }
                    }
                }
            }
            Ok(())
        }
        ShapeKind::Path { path } => validate_vector_path(path),
    }
}

fn validate_vector_path(path: &VectorPath) -> Result<(), Issues> {
    if path.subpaths.len() > MAX_VECTOR_SUBPATHS {
        return Err(param_issue(
            "shape",
            IssueCode::OutOfRange,
            format!("ベクターパスのサブパス数は {MAX_VECTOR_SUBPATHS} 以下にしてください"),
        ));
    }
    let mut total_nodes = 0usize;
    for sp in &path.subpaths {
        total_nodes = total_nodes.saturating_add(sp.nodes.len());
        if total_nodes > MAX_VECTOR_NODES {
            return Err(param_issue(
                "shape",
                IssueCode::OutOfRange,
                format!("ベクターパスの合計ノード数は {MAX_VECTOR_NODES} 以下にしてください"),
            ));
        }
        for n in &sp.nodes {
            if !pt_ok(n.anchor) {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "パスのアンカー座標は -32768〜32768 の有限値で指定します",
                ));
            }
            if let Some(h) = n.handle_in
                && !pt_ok(h)
            {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "パスの入射ハンドルは -32768〜32768 の有限値で指定します",
                ));
            }
            if let Some(h) = n.handle_out
                && !pt_ok(h)
            {
                return Err(param_issue(
                    "shape",
                    IssueCode::OutOfRange,
                    "パスの出射ハンドルは -32768〜32768 の有限値で指定します",
                ));
            }
        }
    }
    Ok(())
}

/// [`VectorStroke`] の値域・破線規則を検証する。
pub fn validate_vector_stroke(st: &VectorStroke) -> Result<(), Issues> {
    if !st.width.is_finite() || !(0.0..=MAX_STROKE_WIDTH).contains(&st.width) {
        return Err(param_issue(
            "stroke",
            IssueCode::OutOfRange,
            "線の太さは 0〜500 の有限値で指定します",
        ));
    }
    if !st.miter_limit.is_finite() || !(MIN_MITER_LIMIT..=MAX_MITER_LIMIT).contains(&st.miter_limit)
    {
        return Err(param_issue(
            "stroke",
            IssueCode::OutOfRange,
            "マイター限界は 1〜100 の有限値で指定します",
        ));
    }
    if st.dash.len() > MAX_DASH_LEN {
        return Err(param_issue(
            "stroke",
            IssueCode::OutOfRange,
            format!("破線パターンは最大 {MAX_DASH_LEN} 要素までです"),
        ));
    }
    if !st.dash.is_empty() {
        let mut sum = 0.0f64;
        for &d in &st.dash {
            if !d.is_finite() || !(0.0..=MAX_DASH_ELEM).contains(&d) {
                return Err(param_issue(
                    "stroke",
                    IssueCode::OutOfRange,
                    "破線の各要素は 0〜32768 の有限値で指定します",
                ));
            }
            sum += d;
        }
        if !sum.is_finite() || sum < MIN_DASH_SUM {
            return Err(param_issue(
                "stroke",
                IssueCode::OutOfRange,
                "非空の破線パターンは合計長 0.001 以上にしてください",
            ));
        }
    }
    if !st.dash_offset.is_finite()
        || !(-MAX_DASH_OFFSET..=MAX_DASH_OFFSET).contains(&st.dash_offset)
    {
        return Err(param_issue(
            "stroke",
            IssueCode::OutOfRange,
            "破線オフセットは -10000〜10000 の有限値で指定します",
        ));
    }
    Ok(())
}

/// `ParamSchema::check_ranges` 用の `ParamKind::ShapeSpec` 軽量 JSON 範囲検査。
pub fn shape_spec_out_of_range(v: &serde_json::Value) -> bool {
    let Ok(sk) = serde_json::from_value::<ShapeKind>(v.clone()) else {
        return false;
    };
    validate_shape_kind(&sk).is_err()
}

/// `ParamSchema::check_ranges` 用の `ParamKind::VectorStroke` 軽量 JSON 範囲検査。
pub fn vector_stroke_out_of_range(v: &serde_json::Value) -> bool {
    if v.is_null() {
        return false;
    }
    let Ok(st) = serde_json::from_value::<VectorStroke>(v.clone()) else {
        return false;
    };
    validate_vector_stroke(&st).is_err()
}

impl ShapeRenderParams {
    /// 全引数の意味・値域を検証する。
    pub fn validate(&self) -> Result<(), Issues> {
        validate_shape_kind(&self.shape)?;
        validate_vector_fill(&self.fill, "fill")?;
        if let Some(st) = &self.stroke {
            validate_vector_stroke(st)?;
        }
        if self.scale_level > MAX_LEVEL {
            return Err(param_issue(
                "scaleLevel",
                IssueCode::OutOfRange,
                format!("scaleLevel は 0..={MAX_LEVEL} の範囲で指定します"),
            ));
        }
        Ok(())
    }
}

// ── 純粋決定変換：`shape_to_vector_path` ──────────────────────────────────────

#[inline]
fn corner_node(x: f64, y: f64) -> BezierNode {
    BezierNode {
        anchor: [x, y],
        handle_in: None,
        handle_out: None,
    }
}

#[inline]
fn euclid_dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    (dx * dx + dy * dy).sqrt()
}

/// 楕円（または円）の 4 弧 3 次ベジェ閉サブパスを作る。
fn ellipse_subpath(cx: f64, cy: f64, rx: f64, ry: f64) -> VectorSubpath {
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    VectorSubpath {
        closed: true,
        nodes: vec![
            BezierNode {
                anchor: [cx, cy - ry],
                handle_in: Some([-kx, 0.0]),
                handle_out: Some([kx, 0.0]),
            },
            BezierNode {
                anchor: [cx + rx, cy],
                handle_in: Some([0.0, -ky]),
                handle_out: Some([0.0, ky]),
            },
            BezierNode {
                anchor: [cx, cy + ry],
                handle_in: Some([kx, 0.0]),
                handle_out: Some([-kx, 0.0]),
            },
            BezierNode {
                anchor: [cx - rx, cy],
                handle_in: Some([0.0, ky]),
                handle_out: Some([0.0, -ky]),
            },
        ],
    }
}

/// 図形 7 種を等価な 3 次ベジェパス [`VectorPath`] へ純粋決定的に変換する（docs/editing.md §25.3）。
///
/// すでに [`ShapeKind::Path`] の場合はそのまま複製して返す。
pub fn shape_to_vector_path(shape: &ShapeKind) -> VectorPath {
    match shape {
        ShapeKind::Rect { width, height } => VectorPath {
            subpaths: vec![VectorSubpath {
                closed: true,
                nodes: vec![
                    corner_node(0.0, 0.0),
                    corner_node(*width, 0.0),
                    corner_node(*width, *height),
                    corner_node(0.0, *height),
                ],
            }],
            fill_rule: VectorFillRule::NonZero,
        },
        ShapeKind::RoundedRect {
            width,
            height,
            radius,
        } => {
            let w = *width;
            let h = *height;
            let max_r = crate::math::min(w, h) * 0.5;
            let r = crate::math::min(crate::math::max(*radius, 0.0), max_r);
            if r <= ZERO_LEN_EPS {
                return shape_to_vector_path(&ShapeKind::Rect {
                    width: w,
                    height: h,
                });
            }
            let flat_h = w - 2.0 * r > ZERO_LEN_EPS;
            let flat_v = h - 2.0 * r > ZERO_LEN_EPS;
            if !flat_h && !flat_v {
                return VectorPath {
                    subpaths: vec![ellipse_subpath(w * 0.5, h * 0.5, r, r)],
                    fill_rule: VectorFillRule::NonZero,
                };
            }
            let k = r * KAPPA;
            let mut nodes = Vec::with_capacity(8);
            // 上辺
            if flat_h {
                nodes.push(BezierNode {
                    anchor: [r, 0.0],
                    handle_in: Some([-k, 0.0]),
                    handle_out: None,
                });
                nodes.push(BezierNode {
                    anchor: [w - r, 0.0],
                    handle_in: None,
                    handle_out: Some([k, 0.0]),
                });
            } else {
                nodes.push(BezierNode {
                    anchor: [w * 0.5, 0.0],
                    handle_in: Some([-k, 0.0]),
                    handle_out: Some([k, 0.0]),
                });
            }
            // 右辺
            if flat_v {
                nodes.push(BezierNode {
                    anchor: [w, r],
                    handle_in: Some([0.0, -k]),
                    handle_out: None,
                });
                nodes.push(BezierNode {
                    anchor: [w, h - r],
                    handle_in: None,
                    handle_out: Some([0.0, k]),
                });
            } else {
                nodes.push(BezierNode {
                    anchor: [w, h * 0.5],
                    handle_in: Some([0.0, -k]),
                    handle_out: Some([0.0, k]),
                });
            }
            // 下辺
            if flat_h {
                nodes.push(BezierNode {
                    anchor: [w - r, h],
                    handle_in: Some([k, 0.0]),
                    handle_out: None,
                });
                nodes.push(BezierNode {
                    anchor: [r, h],
                    handle_in: None,
                    handle_out: Some([-k, 0.0]),
                });
            } else {
                nodes.push(BezierNode {
                    anchor: [w * 0.5, h],
                    handle_in: Some([k, 0.0]),
                    handle_out: Some([-k, 0.0]),
                });
            }
            // 左辺
            if flat_v {
                nodes.push(BezierNode {
                    anchor: [0.0, h - r],
                    handle_in: Some([0.0, k]),
                    handle_out: None,
                });
                nodes.push(BezierNode {
                    anchor: [0.0, r],
                    handle_in: None,
                    handle_out: Some([0.0, -k]),
                });
            } else {
                nodes.push(BezierNode {
                    anchor: [0.0, h * 0.5],
                    handle_in: Some([0.0, k]),
                    handle_out: Some([0.0, -k]),
                });
            }
            VectorPath {
                subpaths: vec![VectorSubpath {
                    closed: true,
                    nodes,
                }],
                fill_rule: VectorFillRule::NonZero,
            }
        }
        ShapeKind::Ellipse { width, height } => VectorPath {
            subpaths: vec![ellipse_subpath(
                *width * 0.5,
                *height * 0.5,
                *width * 0.5,
                *height * 0.5,
            )],
            fill_rule: VectorFillRule::NonZero,
        },
        ShapeKind::Polygon {
            width,
            height,
            sides,
            rotation_deg,
        } => {
            let n = (*sides).clamp(MIN_POLY_SIDES, MAX_POLY_SIDES);
            let cx = *width * 0.5;
            let cy = *height * 0.5;
            let rx = cx;
            let ry = cy;
            let mut nodes = Vec::with_capacity(n as usize);
            for i in 0..n {
                let deg = -90.0 + *rotation_deg + 360.0 * f64::from(i) / f64::from(n);
                let rad = deg * (PI / 180.0);
                let x = cx + rx * crate::math::cos(rad);
                let y = cy + ry * crate::math::sin(rad);
                nodes.push(corner_node(x, y));
            }
            VectorPath {
                subpaths: vec![VectorSubpath {
                    closed: true,
                    nodes,
                }],
                fill_rule: VectorFillRule::NonZero,
            }
        }
        ShapeKind::Star {
            width,
            height,
            points,
            inner_ratio,
            rotation_deg,
        } => {
            let n = (*points).clamp(MIN_POLY_SIDES, MAX_POLY_SIDES);
            let cx = *width * 0.5;
            let cy = *height * 0.5;
            let rx = cx;
            let ry = cy;
            let irx = rx * *inner_ratio;
            let iry = ry * *inner_ratio;
            let total = n * 2;
            let mut nodes = Vec::with_capacity(total as usize);
            for i in 0..total {
                let deg = -90.0 + *rotation_deg + 180.0 * f64::from(i) / f64::from(n);
                let rad = deg * (PI / 180.0);
                let (ax, ay) = if i % 2 == 0 { (rx, ry) } else { (irx, iry) };
                let x = cx + ax * crate::math::cos(rad);
                let y = cy + ay * crate::math::sin(rad);
                nodes.push(corner_node(x, y));
            }
            VectorPath {
                subpaths: vec![VectorSubpath {
                    closed: true,
                    nodes,
                }],
                fill_rule: VectorFillRule::NonZero,
            }
        }
        ShapeKind::Line { x1, y1, x2, y2 } => VectorPath {
            subpaths: vec![VectorSubpath {
                closed: false,
                nodes: vec![corner_node(*x1, *y1), corner_node(*x2, *y2)],
            }],
            fill_rule: VectorFillRule::NonZero,
        },
        ShapeKind::Arrow {
            x1,
            y1,
            x2,
            y2,
            head_length,
            head_width,
            start_head,
            end_head,
        } => {
            let dx = *x2 - *x1;
            let dy = *y2 - *y1;
            let len = (dx * dx + dy * dy).sqrt();
            // 0 長さ防御：鏃を描かず Line の退化規則へ落とす
            if !len.is_finite() || len < ZERO_LEN_EPS {
                return VectorPath {
                    subpaths: vec![VectorSubpath {
                        closed: false,
                        nodes: vec![corner_node(*x1, *y1), corner_node(*x2, *y2)],
                    }],
                    fill_rule: VectorFillRule::NonZero,
                };
            }
            let ux = dx / len;
            let uy = dy / len;
            let nx = -uy;
            let ny = ux;

            let raw_start = if *start_head { *head_length } else { 0.0 };
            let raw_end = if *end_head { *head_length } else { 0.0 };
            let total_retract = raw_start + raw_end;
            // 短軸防御：合計後退長が軸長を超えるときは比例クランプして軸の反転・NaN を防ぐ
            let (start_hl, end_hl) = if total_retract > len && total_retract > 0.0 {
                let s = len / total_retract;
                (raw_start * s, raw_end * s)
            } else {
                (raw_start, raw_end)
            };

            let mut subpaths = Vec::with_capacity(3);
            let shaft_len = len - start_hl - end_hl;
            if shaft_len > ZERO_LEN_EPS {
                let sx = *x1 + ux * start_hl;
                let sy = *y1 + uy * start_hl;
                let ex = *x2 - ux * end_hl;
                let ey = *y2 - uy * end_hl;
                subpaths.push(VectorSubpath {
                    closed: false,
                    nodes: vec![corner_node(sx, sy), corner_node(ex, ey)],
                });
            }
            let hhw = *head_width * 0.5;
            if *end_head && end_hl > ZERO_LEN_EPS {
                let bx = *x2 - ux * end_hl;
                let by = *y2 - uy * end_hl;
                subpaths.push(VectorSubpath {
                    closed: true,
                    nodes: vec![
                        corner_node(*x2, *y2),
                        corner_node(bx + nx * hhw, by + ny * hhw),
                        corner_node(bx - nx * hhw, by - ny * hhw),
                    ],
                });
            }
            if *start_head && start_hl > ZERO_LEN_EPS {
                let bx = *x1 + ux * start_hl;
                let by = *y1 + uy * start_hl;
                subpaths.push(VectorSubpath {
                    closed: true,
                    nodes: vec![
                        corner_node(*x1, *y1),
                        corner_node(bx - nx * hhw, by - ny * hhw),
                        corner_node(bx + nx * hhw, by + ny * hhw),
                    ],
                });
            }
            VectorPath {
                subpaths,
                fill_rule: VectorFillRule::NonZero,
            }
        }
        ShapeKind::Path { path } => path.clone(),
    }
}

// ── パス分解・幾何境界・破線構築 ───────────────────────────────────────────────

/// [`VectorPath`] を閉サブパス・非退化開サブパス・退化開キャップ点列へ分解した中間表現。
struct CompiledGeometry {
    closed_path: Option<Path>,
    open_path: Option<Path>,
    degenerate_caps: Option<Path>,
    fill_rule: TsFillRule,
    /// ストローク対象パスの制御ポリゴン長上界（破線回数上限の安全検査用）。
    stroke_poly_len: f64,
    /// `compile_and_measure` が `Miter` 外接矩形計算で作った等倍・非破線ストローク輪郭の再利用キャッシュ。
    cached_miter_closed: Option<Path>,
    cached_miter_open: Option<Path>,
}

fn segment_poly_len(a: &BezierNode, b: &BezierNode) -> f64 {
    let p0 = a.anchor;
    let p3 = b.anchor;
    let h1 = a.handle_out.unwrap_or([0.0, 0.0]);
    let h2 = b.handle_in.unwrap_or([0.0, 0.0]);
    if h1[0] == 0.0 && h1[1] == 0.0 && h2[0] == 0.0 && h2[1] == 0.0 {
        euclid_dist(p0, p3)
    } else {
        let c1 = [p0[0] + h1[0], p0[1] + h1[1]];
        let c2 = [p3[0] + h2[0], p3[1] + h2[1]];
        euclid_dist(p0, c1) + euclid_dist(c1, c2) + euclid_dist(c2, p3)
    }
}

fn push_segment(pb: &mut PathBuilder, a: &BezierNode, b: &BezierNode) {
    let p0 = a.anchor;
    let p3 = b.anchor;
    let h1 = a.handle_out.unwrap_or([0.0, 0.0]);
    let h2 = b.handle_in.unwrap_or([0.0, 0.0]);
    if h1[0] == 0.0 && h1[1] == 0.0 && h2[0] == 0.0 && h2[1] == 0.0 {
        pb.line_to(p3[0] as f32, p3[1] as f32);
    } else {
        let c1 = [p0[0] + h1[0], p0[1] + h1[1]];
        let c2 = [p3[0] + h2[0], p3[1] + h2[1]];
        pb.cubic_to(
            c1[0] as f32,
            c1[1] as f32,
            c2[0] as f32,
            c2[1] as f32,
            p3[0] as f32,
            p3[1] as f32,
        );
    }
}

fn push_subpath(pb: &mut PathBuilder, sp: &VectorSubpath) {
    if sp.nodes.is_empty() {
        return;
    }
    let first = &sp.nodes[0];
    pb.move_to(first.anchor[0] as f32, first.anchor[1] as f32);
    for pair in sp.nodes.windows(2) {
        push_segment(pb, &pair[0], &pair[1]);
    }
    if sp.closed && sp.nodes.len() >= 2 {
        push_segment(pb, &sp.nodes[sp.nodes.len() - 1], first);
        pb.close();
    }
}

fn subpath_poly_len(sp: &VectorSubpath) -> f64 {
    if sp.nodes.len() < 2 {
        return 0.0;
    }
    let mut len = 0.0f64;
    for pair in sp.nodes.windows(2) {
        len += segment_poly_len(&pair[0], &pair[1]);
    }
    if sp.closed {
        len += segment_poly_len(&sp.nodes[sp.nodes.len() - 1], &sp.nodes[0]);
    }
    len
}

fn compile_geometry(p: &ShapeRenderParams) -> CompiledGeometry {
    let vp = shape_to_vector_path(&p.shape);
    let stroke_vis = p.stroke.as_ref().filter(|s| s.is_visible());

    let mut closed_pb = PathBuilder::new();
    let mut open_pb = PathBuilder::new();
    let mut cap_pb = PathBuilder::new();
    let mut has_closed = false;
    let mut has_open = false;
    let mut has_caps = false;
    let mut stroke_poly_len = 0.0f64;

    for sp in &vp.subpaths {
        if sp.nodes.is_empty() {
            continue;
        }
        let plen = subpath_poly_len(sp);
        if sp.closed {
            if sp.nodes.len() >= 2 && plen >= ZERO_LEN_EPS {
                push_subpath(&mut closed_pb, sp);
                has_closed = true;
                stroke_poly_len += plen;
            }
        } else if sp.nodes.len() >= 2 && plen >= ZERO_LEN_EPS {
            push_subpath(&mut open_pb, sp);
            has_open = true;
            stroke_poly_len += plen;
        } else if let Some(st) = stroke_vis {
            // 0 長さ開サブパス／1 点開サブパス：cap ∈ {round, square} のみ決定的退化キャップを描画
            let [px, py] = sp.nodes[0].anchor;
            let half = st.width * 0.5;
            match st.cap {
                StrokeCap::Butt => {}
                StrokeCap::Round => {
                    let circle = ellipse_subpath(px, py, half, half);
                    push_subpath(&mut cap_pb, &circle);
                    has_caps = true;
                }
                StrokeCap::Square => {
                    let sq = VectorSubpath {
                        closed: true,
                        nodes: vec![
                            corner_node(px - half, py - half),
                            corner_node(px + half, py - half),
                            corner_node(px + half, py + half),
                            corner_node(px - half, py + half),
                        ],
                    };
                    push_subpath(&mut cap_pb, &sq);
                    has_caps = true;
                }
            }
        }
    }

    CompiledGeometry {
        closed_path: if has_closed { closed_pb.finish() } else { None },
        open_path: if has_open { open_pb.finish() } else { None },
        degenerate_caps: if has_caps { cap_pb.finish() } else { None },
        fill_rule: vp.fill_rule.to_tiny_skia(),
        stroke_poly_len,
        cached_miter_closed: None,
        cached_miter_open: None,
    }
}

/// 奇数長複製・位相正規化・繰り返し回数上限検査つきの `StrokeDash` を構築する。
fn build_stroke_dash(st: &VectorStroke, poly_len: f64) -> Result<Option<StrokeDash>, EngineError> {
    if st.dash.is_empty() {
        return Ok(None);
    }
    let mut doubled: Vec<f64> = Vec::with_capacity(st.dash.len() * 2);
    doubled.extend_from_slice(&st.dash);
    if st.dash.len() % 2 == 1 {
        doubled.extend_from_slice(&st.dash);
    }
    let period: f64 = doubled.iter().sum();
    if !period.is_finite() || period < MIN_DASH_SUM {
        return Err(EngineError::Limit(
            "破線パターンの周期が小さすぎます".into(),
        ));
    }
    if poly_len / period > MAX_DASH_CYCLES {
        return Err(EngineError::Limit(format!(
            "破線の繰り返し回数が上限（{MAX_DASH_CYCLES:.0}）を超えました"
        )));
    }
    let norm_offset = st.dash_offset.rem_euclid(period);
    let intervals_f32: Vec<f32> = doubled.iter().map(|&d| d as f32).collect();
    Ok(StrokeDash::new(intervals_f32, norm_offset as f32))
}

fn make_ts_stroke(st: &VectorStroke, width: f64, dash: Option<StrokeDash>) -> Stroke {
    Stroke {
        width: width as f32,
        miter_limit: st.miter_limit as f32,
        line_cap: st.cap.to_tiny_skia(),
        line_join: st.join.to_tiny_skia(),
        dash,
    }
}

fn union_box(
    acc: &mut Option<(f64, f64, f64, f64)>,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
) {
    if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
        return;
    }
    match acc {
        Some((ax0, ay0, ax1, ay1)) => {
            *ax0 = crate::math::min(*ax0, min_x);
            *ay0 = crate::math::min(*ay0, min_y);
            *ax1 = crate::math::max(*ax1, max_x);
            *ay1 = crate::math::max(*ay1, max_y);
        }
        None => *acc = Some((min_x, min_y, max_x, max_y)),
    }
}

fn expand_stroked_bounds(
    acc: &mut Option<(f64, f64, f64, f64)>,
    path: &Path,
    st: &VectorStroke,
    eff_width: f64,
    is_open: bool,
) -> Result<Option<Path>, EngineError> {
    let b = path.bounds();
    let half_w = eff_width * 0.5;
    // 破線の途中カットまたは開パス端点の Square キャップは 45° 方向へ half_w * sqrt(2) 突出する
    let sq_cap_active = st.cap == StrokeCap::Square && (is_open || !st.dash.is_empty());
    let pad = if sq_cap_active {
        half_w * SQRT_2
    } else {
        half_w
    };
    // まずキャップ・曲線太さの数学的上界 `b ± pad` を必ず合併する（鋭角ベベル折り返し頂点付近での
    // 破線 Round/Square キャップ突出が Miter 切り落とし外接矩形より外へ出る欠けを原理的に防ぐ）
    union_box(
        acc,
        f64::from(b.left()) - pad,
        f64::from(b.top()) - pad,
        f64::from(b.right()) + pad,
        f64::from(b.bottom()) + pad,
    );
    match st.join {
        StrokeJoin::Miter => {
            let ts = make_ts_stroke(st, eff_width, None);
            let stroked =
                catch_unwind(AssertUnwindSafe(|| path.stroke(&ts, 1.0))).map_err(|_| {
                    EngineError::Internal("図形ストローク外接矩形の計算中に異常が起きました".into())
                })?;
            if let Some(sp) = &stroked {
                let sb = sp.bounds();
                union_box(
                    acc,
                    f64::from(sb.left()),
                    f64::from(sb.top()),
                    f64::from(sb.right()),
                    f64::from(sb.bottom()),
                );
            }
            Ok(stroked)
        }
        StrokeJoin::Round | StrokeJoin::Bevel => Ok(None),
    }
}

/// 幾何構築＋決定的な外接矩形計算の共通核（`shape_bounds`・`infer`・`apply` の単一ソース）。
fn compile_and_measure(
    p: &ShapeRenderParams,
) -> Result<(CompiledGeometry, ShapeBounds), EngineError> {
    let mut geom = compile_geometry(p);
    let fill_vis = vector_fill_is_visible(&p.fill);
    let stroke_vis = p.stroke.as_ref().filter(|s| s.is_visible());

    // 破線回数上限は infer と apply の両方で同一に検査する
    if let Some(st) = stroke_vis
        && (geom.closed_path.is_some() || geom.open_path.is_some())
    {
        let _ = build_stroke_dash(st, geom.stroke_poly_len)?;
    }

    let mut acc: Option<(f64, f64, f64, f64)> = None;

    // 1) 閉パス
    if let Some(cp) = &geom.closed_path {
        let cb = cp.bounds();
        let has_area = cb.width() > 0.0 && cb.height() > 0.0;
        if fill_vis && has_area {
            union_box(
                &mut acc,
                f64::from(cb.left()),
                f64::from(cb.top()),
                f64::from(cb.right()),
                f64::from(cb.bottom()),
            );
        }
        if let Some(st) = stroke_vis {
            match st.align {
                StrokeAlign::Inside => {
                    // 閉パス内側クリップのため外へ 0 px はみ出し（面積 0 なら描画なし）
                    if has_area {
                        union_box(
                            &mut acc,
                            f64::from(cb.left()),
                            f64::from(cb.top()),
                            f64::from(cb.right()),
                            f64::from(cb.bottom()),
                        );
                    }
                }
                StrokeAlign::Center => {
                    geom.cached_miter_closed =
                        expand_stroked_bounds(&mut acc, cp, st, st.width, false)?;
                }
                StrokeAlign::Outside => {
                    geom.cached_miter_closed =
                        expand_stroked_bounds(&mut acc, cp, st, st.width * 2.0, false)?;
                }
            }
        }
    }

    // 2) 非退化開パス（線配置によらず常に center 扱い）
    if let Some(op) = &geom.open_path
        && let Some(st) = stroke_vis
    {
        geom.cached_miter_open = expand_stroked_bounds(&mut acc, op, st, st.width, true)?;
    }

    // 3) 0 長さ退化キャップ
    if let Some(caps) = &geom.degenerate_caps {
        let b = caps.bounds();
        if b.width() > 0.0 && b.height() > 0.0 {
            union_box(
                &mut acc,
                f64::from(b.left()),
                f64::from(b.top()),
                f64::from(b.right()),
                f64::from(b.bottom()),
            );
        }
    }

    let Some((min_x, min_y, max_x, max_y)) = acc else {
        return Ok((
            geom,
            ShapeBounds {
                origin_x: 0,
                origin_y: 0,
                full_width: 1,
                full_height: 1,
                width: 1,
                height: 1,
                empty: true,
            },
        ));
    };

    let origin_x = (min_x.floor() as i64).saturating_sub(1);
    let origin_y = (min_y.floor() as i64).saturating_sub(1);
    let full_w_i64 = (max_x.ceil() as i64)
        .saturating_add(1)
        .saturating_sub(origin_x)
        .max(1);
    let full_h_i64 = (max_y.ceil() as i64)
        .saturating_add(1)
        .saturating_sub(origin_y)
        .max(1);

    let full_width = u32::try_from(full_w_i64)
        .map_err(|_| EngineError::Limit("図形の出力幅が上限を超えました".into()))?;
    let full_height = u32::try_from(full_h_i64)
        .map_err(|_| EngineError::Limit("図形の出力高さが上限を超えました".into()))?;
    let width = scale_len(full_width, p.scale_level);
    let height = scale_len(full_height, p.scale_level);

    Ok((
        geom,
        ShapeBounds {
            origin_x,
            origin_y,
            full_width,
            full_height,
            width,
            height,
            empty: false,
        },
    ))
}

/// [`ShapeRenderParams`] から決定的な切り出し原点・寸法 [`ShapeBounds`] を一意算出する（docs/editing.md §25.3）。
///
/// 事前に [`ShapeRenderParams::validate`] を通して不正引数を拒否した上で、等倍・縮小レベルの両方の寸法を返す。
pub fn shape_bounds(params: &ShapeRenderParams) -> Result<ShapeBounds, EngineError> {
    params.validate().map_err(EngineError::Invalid)?;
    let (_, bounds) = compile_and_measure(params)?;
    Ok(bounds)
}

// ── Op 実装：`shape.render` v1 ────────────────────────────────────────────────

impl OpParams for ShapeRenderParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "shape",
                    ParamKind::ShapeSpec,
                    Unit::None,
                    json!({ "kind": "rect", "width": 200.0, "height": 120.0 }),
                ),
                spec(
                    "fill",
                    ParamKind::VectorFill,
                    Unit::None,
                    json!({ "kind": "solid", "color": [255, 255, 255, 255] }),
                ),
                spec("stroke", ParamKind::VectorStroke, Unit::None, json!(null)),
                spec(
                    "scaleLevel",
                    ParamKind::Int {
                        min: 0,
                        max: i64::from(MAX_LEVEL),
                        step: 1,
                    },
                    Unit::None,
                    json!(0),
                )
                .hidden()
                .source()
                .advanced(),
            ],
        }
    }
}

/// `shape.render` v1 操作（図形 7 種＋自由 3 次ベジェパス生成）。
pub struct ShapeRender;

impl Op for ShapeRender {
    const ID: &'static str = "shape.render";
    const VERSION: u16 = 1;
    type Params = ShapeRenderParams;

    fn signature() -> Signature {
        Signature {
            inputs: &[],
            lift: Lift::None,
            meta: MetaAccess::Write,
            numeric: Numeric::Float,
        }
    }

    fn preview(_p: &ShapeRenderParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &ShapeRenderParams,
        level: u8,
        _inputs: &[Shape],
        _full_inputs: &[Shape],
    ) -> ShapeRenderParams {
        let mut out = p.clone();
        out.scale_level = p.scale_level.saturating_add(level).min(MAX_LEVEL);
        out
    }

    fn infer(
        p: &ShapeRenderParams,
        inputs: &[Shape],
        cx: &InferCx<'_>,
    ) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        p.validate()?;
        let (_, bounds) = compile_and_measure(p).map_err(|e| match e {
            EngineError::Invalid(i) => i,
            other => Issues::one(Issue::error(IssueCode::TooLarge, other.to_string())),
        })?;
        // 等倍・縮小レベルとも Limits::check を通し、レベル 0 とレベル k の上限判定を完全対称にする
        let full_shape = Shape::Image {
            w: Dim::Exact(u64::from(bounds.full_width)),
            h: Dim::Exact(u64::from(bounds.full_height)),
            fmt: PixelFormat::Rgba8,
        };
        if let Err(msg) = cx.limits.check(&full_shape) {
            return Err(param_issue("shape", IssueCode::TooLarge, msg));
        }
        let shape = Shape::Image {
            w: Dim::Exact(u64::from(bounds.width)),
            h: Dim::Exact(u64::from(bounds.height)),
            fmt: PixelFormat::Rgba8,
        };
        if let Err(msg) = cx.limits.check(&shape) {
            return Err(param_issue("shape", IssueCode::TooLarge, msg));
        }
        let cost = u64::from(bounds.width)
            .saturating_mul(u64::from(bounds.height))
            .max(1);
        Ok(Inferred {
            shape,
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost,
        })
    }

    fn work_bytes(p: &ShapeRenderParams, _inputs: &[Shape], out: &Shape) -> Work {
        let Shape::Image { w, h, .. } = *out else {
            return Work::ZERO;
        };
        let fill_vis = vector_fill_is_visible(&p.fill);
        let stroke_vis = p.stroke.as_ref().filter(|s| s.is_visible());
        if !fill_vis && stroke_vis.is_none() {
            return Work::ZERO;
        }

        // サブパス群から基底パス・破線展開・PathStroker ピーク・タイル毎 Path::clone を保守見積もりする
        let vp = shape_to_vector_path(&p.shape);
        let mut closed_nodes = 0u64;
        let mut closed_straight = 0u64;
        let mut closed_cubics = 0u64;
        let mut closed_poly_len = 0.0f64;
        let mut open_nodes = 0u64;
        let mut open_straight = 0u64;
        let mut open_cubics = 0u64;
        let mut open_poly_len = 0.0f64;
        let mut deg_caps = 0u64;

        let count_segs = |sp: &VectorSubpath, straight: &mut u64, cubics: &mut u64| {
            let mut tally = |a: &BezierNode, b: &BezierNode| {
                let h1 = a.handle_out.unwrap_or([0.0, 0.0]);
                let h2 = b.handle_in.unwrap_or([0.0, 0.0]);
                if h1[0] == 0.0 && h1[1] == 0.0 && h2[0] == 0.0 && h2[1] == 0.0 {
                    *straight = straight.saturating_add(1);
                } else {
                    *cubics = cubics.saturating_add(1);
                }
            };
            for pair in sp.nodes.windows(2) {
                tally(&pair[0], &pair[1]);
            }
            if sp.closed && sp.nodes.len() >= 2 {
                tally(&sp.nodes[sp.nodes.len() - 1], &sp.nodes[0]);
            }
        };

        for sp in &vp.subpaths {
            if sp.nodes.is_empty() {
                continue;
            }
            let plen = subpath_poly_len(sp);
            if sp.closed {
                if sp.nodes.len() >= 2 && plen >= ZERO_LEN_EPS {
                    closed_nodes = closed_nodes.saturating_add(sp.nodes.len() as u64);
                    count_segs(sp, &mut closed_straight, &mut closed_cubics);
                    closed_poly_len += plen;
                }
            } else if sp.nodes.len() >= 2 && plen >= ZERO_LEN_EPS {
                open_nodes = open_nodes.saturating_add(sp.nodes.len() as u64);
                count_segs(sp, &mut open_straight, &mut open_cubics);
                open_poly_len += plen;
            } else if let Some(st) = stroke_vis
                && matches!(st.cap, StrokeCap::Round | StrokeCap::Square)
            {
                deg_caps = deg_caps.saturating_add(1);
            }
        }

        let has_closed = closed_nodes >= 2;
        let has_open = open_nodes >= 2;
        if !has_closed && stroke_vis.is_none() {
            return Work::ZERO;
        }
        if !has_closed && !has_open && deg_caps == 0 {
            return Work::ZERO;
        }

        // 基底 Path 保持サイズ（Verb + Point + Vec 余裕）
        let closed_bytes = closed_nodes
            .saturating_mul(32)
            .saturating_add(closed_cubics.saturating_mul(32));
        let open_bytes = open_nodes
            .saturating_mul(32)
            .saturating_add(open_cubics.saturating_mul(32));
        let caps_bytes = deg_caps.saturating_mul(256);
        let base_bytes = closed_bytes
            .saturating_add(open_bytes)
            .saturating_add(caps_bytes);

        let mut stroked_closed_bytes = 0u64;
        let mut stroked_open_bytes = 0u64;
        let mut dash_tmp_bytes = 0u64;
        let mut stroker_peak_bytes = 0u64;

        if let Some(st) = stroke_vis {
            let (dash_closed_segs, dash_open_segs) = if !st.dash.is_empty() {
                let odd = st.dash.len() % 2 == 1;
                let doubled_len = if odd {
                    st.dash.len() * 2
                } else {
                    st.dash.len()
                };
                let raw_sum: f64 = st.dash.iter().copied().sum();
                let period = if odd { raw_sum * 2.0 } else { raw_sum };
                let on_dashes = (doubled_len / 2) as u64;
                if period.is_finite() && period >= MIN_DASH_SUM {
                    let c_cyc = if has_closed {
                        crate::math::min((closed_poly_len / period).ceil(), 1e12) as u64
                    } else {
                        0
                    };
                    let o_cyc = if has_open {
                        crate::math::min((open_poly_len / period).ceil(), 1e12) as u64
                    } else {
                        0
                    };
                    (
                        c_cyc.saturating_mul(on_dashes),
                        o_cyc.saturating_mul(on_dashes),
                    )
                } else {
                    (0, 0)
                }
            } else {
                (0, 0)
            };

            let per_seg_bytes = if st.cap == StrokeCap::Round || st.join == StrokeJoin::Round {
                256u64
            } else {
                128u64
            };
            if has_closed {
                let segs = dash_closed_segs
                    .saturating_add(closed_straight)
                    .saturating_add(closed_cubics.saturating_mul(8));
                stroked_closed_bytes = segs.saturating_mul(per_seg_bytes);
            }
            if has_open {
                let segs = dash_open_segs
                    .saturating_add(open_straight)
                    .saturating_add(open_cubics.saturating_mul(8));
                stroked_open_bytes = segs.saturating_mul(per_seg_bytes);
            }
            dash_tmp_bytes = dash_closed_segs
                .saturating_add(dash_open_segs)
                .saturating_mul(48);
            // PathStroker 構築中の一時 inner + outer ビルダー分（構築対象パスの最大 × 2）
            stroker_peak_bytes = stroked_closed_bytes
                .max(stroked_open_bytes)
                .saturating_mul(2);
        }

        let shared = base_bytes
            .saturating_add(dash_tmp_bytes)
            .saturating_add(stroked_closed_bytes)
            .saturating_add(stroked_open_bytes)
            .saturating_add(stroker_peak_bytes);

        let tile_w = w.max().min(u64::from(TILE));
        let tile_h = h.max().min(u64::from(TILE));
        let tile_pixels = tile_w.saturating_mul(tile_h);
        let tile_pm_bytes = tile_pixels.saturating_mul(4);
        let tile_buf_bytes = match stroke_vis {
            Some(st) if has_closed => match st.align {
                StrokeAlign::Outside => tile_pm_bytes.saturating_mul(2),
                StrokeAlign::Inside => tile_pm_bytes.saturating_add(tile_pixels),
                StrokeAlign::Center => tile_pm_bytes,
            },
            _ => tile_pm_bytes,
        };
        // `tiny-skia::Pixmap::fill_path` は非恒等 tile_xform ごとに `path.clone().transform(...)` を
        // 実行するため、1 呼び出しで一時複製される最大 Path バイト数を per_task へ計上する
        let max_fill_path_clone = closed_bytes
            .max(caps_bytes)
            .max(stroked_closed_bytes)
            .max(stroked_open_bytes);
        let per_task = tile_buf_bytes.saturating_add(max_fill_path_clone);
        Work { shared, per_task }
    }

    fn apply(
        p: &ShapeRenderParams,
        _inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let (mut geom, bounds) = compile_and_measure(p)?;
        // infer と同一の Limits 対称検証（直接呼び出し防御）
        let full_shape = Shape::Image {
            w: Dim::Exact(u64::from(bounds.full_width)),
            h: Dim::Exact(u64::from(bounds.full_height)),
            fmt: PixelFormat::Rgba8,
        };
        cx.limits.check(&full_shape).map_err(EngineError::Limit)?;
        let out_shape = Shape::Image {
            w: Dim::Exact(u64::from(bounds.width)),
            h: Dim::Exact(u64::from(bounds.height)),
            fmt: PixelFormat::Rgba8,
        };
        cx.limits.check(&out_shape).map_err(EngineError::Limit)?;

        if bounds.empty {
            cx.check()?;
            let px = empty_transparent_raster(cx.mon)?;
            return Ok(Applied::value(Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }))));
        }
        cx.check()?;

        let out_w = bounds.width;
        let out_h = bounds.height;
        let inv_scale = 1.0f32 / (1u32 << p.scale_level) as f32;
        let xform = Transform::from_translate(-(bounds.origin_x as f32), -(bounds.origin_y as f32))
            .post_scale(inv_scale, inv_scale);

        let stroke_vis = p.stroke.as_ref().filter(|s| s.is_visible());
        let dash = if let Some(st) = stroke_vis
            && (geom.closed_path.is_some() || geom.open_path.is_some())
        {
            build_stroke_dash(st, geom.stroke_poly_len)?
        } else {
            None
        };

        // ストローク輪郭（破線展開込み）は par_blocks の前に 1 回だけ構築し、全タイルで共有する
        // （等倍・非破線・Miter のときは compile_and_measure の構築結果を再利用し二重実行を防ぐ）
        let stroke_with_dash = |path: &Path, st: &VectorStroke, eff_w: f64| -> Option<Path> {
            let ts = make_ts_stroke(st, eff_w, None);
            if let Some(d) = &dash {
                path.dash(d, inv_scale)?.stroke(&ts, inv_scale)
            } else {
                path.stroke(&ts, inv_scale)
            }
        };
        let reuse_miter_closed = p.scale_level == 0
            && dash.is_none()
            && stroke_vis
                .is_some_and(|st| st.join == StrokeJoin::Miter && st.align != StrokeAlign::Inside);
        let reuse_miter_open = p.scale_level == 0
            && dash.is_none()
            && stroke_vis.is_some_and(|st| st.join == StrokeJoin::Miter);
        let cached_closed = geom
            .cached_miter_closed
            .take()
            .filter(|_| reuse_miter_closed);
        let cached_open = geom.cached_miter_open.take().filter(|_| reuse_miter_open);
        let (stroked_closed, stroked_open) = catch_unwind(AssertUnwindSafe(|| {
            let sc = if cached_closed.is_some() {
                cached_closed
            } else {
                match (&geom.closed_path, stroke_vis) {
                    (Some(cp), Some(st)) => {
                        let eff_w = match st.align {
                            StrokeAlign::Center => st.width,
                            StrokeAlign::Inside | StrokeAlign::Outside => st.width * 2.0,
                        };
                        stroke_with_dash(cp, st, eff_w)
                    }
                    _ => None,
                }
            };
            let so = if cached_open.is_some() {
                cached_open
            } else {
                match (&geom.open_path, stroke_vis) {
                    (Some(op), Some(st)) => stroke_with_dash(op, st, st.width),
                    _ => None,
                }
            };
            (sc, so)
        }))
        .map_err(|_| {
            EngineError::Internal("図形ストローク輪郭の構築中に異常が起きました".into())
        })?;

        let fill_bbox = geom.closed_path.as_ref().and_then(|cp| {
            let b = cp.bounds();
            (b.width() > 0.0 && b.height() > 0.0).then_some(b)
        });
        let stroke_color = stroke_vis.map(|st| st.color);
        let stroke_align = stroke_vis.map(|st| st.align);

        // 256×256 固定タイル単位で par_blocks 並列ラスタライズ（L2 キャッシュ常駐・1/3/16T 完全決定）
        let px = Raster::from_tile_fn(
            out_w,
            out_h,
            PixelFormat::Rgba8,
            None,
            cx.mon,
            |rect, out| {
                let tw = rect.w;
                let th = rect.h;
                let tile_xform = xform.post_translate(-(rect.x as f32), -(rect.y as f32));

                let fill_paint = fill_bbox.and_then(|b| make_fill_paint(&p.fill, b));
                let stroke_paint = stroke_color.map(|c| {
                    let mut sp = Paint {
                        anti_alias: true,
                        ..Paint::default()
                    };
                    sp.set_color_rgba8(c[0], c[1], c[2], c[3]);
                    sp
                });

                let mut tile_pm = Pixmap::new(tw, th).ok_or_else(|| {
                    EngineError::Limit(format!(
                        "図形タイル Pixmap（{tw}×{th}）の確保に失敗しました"
                    ))
                })?;

                let draw_open_and_caps = |target: &mut Pixmap| {
                    if let Some(sp) = &stroke_paint {
                        if let Some(so) = &stroked_open {
                            target.fill_path(so, sp, TsFillRule::Winding, tile_xform, None);
                        }
                        if let Some(caps) = &geom.degenerate_caps {
                            target.fill_path(caps, sp, TsFillRule::Winding, tile_xform, None);
                        }
                    }
                };

                catch_unwind(AssertUnwindSafe(|| -> Result<(), EngineError> {
                    // 1) 閉パスの塗り＋閉パス線（Outside / Inside / Center）
                    match (&geom.closed_path, stroke_align) {
                        (Some(cp), Some(StrokeAlign::Outside)) => {
                            let mut stroke_pm = Pixmap::new(tw, th).ok_or_else(|| {
                                EngineError::Limit(format!(
                                    "外側線タイル Pixmap（{tw}×{th}）の確保に失敗しました"
                                ))
                            })?;
                            if let (Some(sc), Some(sp)) = (&stroked_closed, &stroke_paint) {
                                stroke_pm.fill_path(sc, sp, TsFillRule::Winding, tile_xform, None);
                            }
                            let stroke_has_ink = stroke_pm.data().iter().any(|&b| b != 0);
                            if let Some(fp) = &fill_paint {
                                tile_pm.fill_path(cp, fp, geom.fill_rule, tile_xform, None);
                            }
                            if stroke_has_ink {
                                let clear_paint = Paint {
                                    blend_mode: BlendMode::Clear,
                                    anti_alias: true,
                                    ..Paint::default()
                                };
                                stroke_pm.fill_path(
                                    cp,
                                    &clear_paint,
                                    geom.fill_rule,
                                    tile_xform,
                                    None,
                                );
                                let plus_paint = PixmapPaint {
                                    opacity: 1.0,
                                    blend_mode: BlendMode::Plus,
                                    quality: tiny_skia::FilterQuality::Nearest,
                                };
                                tile_pm.draw_pixmap(
                                    0,
                                    0,
                                    stroke_pm.as_ref(),
                                    &plus_paint,
                                    Transform::identity(),
                                    None,
                                );
                            }
                        }
                        (Some(cp), Some(StrokeAlign::Inside)) => {
                            if let Some(fp) = &fill_paint {
                                tile_pm.fill_path(cp, fp, geom.fill_rule, tile_xform, None);
                            }
                            let cb = cp.bounds();
                            if cb.width() > 0.0
                                && cb.height() > 0.0
                                && let (Some(sc), Some(sp)) = (&stroked_closed, &stroke_paint)
                            {
                                let mut mask = Mask::new(tw, th).ok_or_else(|| {
                                    EngineError::Limit(format!(
                                        "内側線タイル Mask（{tw}×{th}）の確保に失敗しました"
                                    ))
                                })?;
                                mask.fill_path(cp, geom.fill_rule, true, tile_xform);
                                if mask.data().iter().any(|&b| b != 0) {
                                    tile_pm.fill_path(
                                        sc,
                                        sp,
                                        TsFillRule::Winding,
                                        tile_xform,
                                        Some(&mask),
                                    );
                                }
                            }
                        }
                        (Some(cp), Some(StrokeAlign::Center)) => {
                            if let Some(fp) = &fill_paint {
                                tile_pm.fill_path(cp, fp, geom.fill_rule, tile_xform, None);
                            }
                            if let (Some(sc), Some(sp)) = (&stroked_closed, &stroke_paint) {
                                tile_pm.fill_path(sc, sp, TsFillRule::Winding, tile_xform, None);
                            }
                        }
                        (Some(cp), None) => {
                            if let Some(fp) = &fill_paint {
                                tile_pm.fill_path(cp, fp, geom.fill_rule, tile_xform, None);
                            }
                        }
                        (None, _) => {}
                    }
                    // 2) 開パス・退化キャップは全配置とも閉パス塗り／線の後に SourceOver 描画（docs/editing.md §25.3）
                    draw_open_and_caps(&mut tile_pm);
                    Ok(())
                }))
                .map_err(|_| {
                    EngineError::Internal("図形ラスタライズ中に異常が起きました".into())
                })??;

                unpremultiply_rgba8_slice(tile_pm.data(), out);
                Ok(())
            },
        )?;

        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }))))
    }

    fn examples() -> Vec<Example<ShapeRenderParams>> {
        vec![
            Example {
                name: "empty-none",
                inputs: vec![],
                params: ShapeRenderParams {
                    shape: ShapeKind::Rect {
                        width: 100.0,
                        height: 80.0,
                    },
                    fill: VectorFill::None,
                    stroke: None,
                    scale_level: 0,
                },
            },
            Example {
                name: "rect-solid",
                inputs: vec![],
                params: ShapeRenderParams::default(),
            },
            Example {
                name: "rounded-rect-linear-gradient",
                inputs: vec![],
                params: ShapeRenderParams {
                    shape: ShapeKind::RoundedRect {
                        width: 180.0,
                        height: 100.0,
                        radius: 24.0,
                    },
                    fill: VectorFill::LinearGradient {
                        start: [0.0, 0.0],
                        end: [1.0, 1.0],
                        stops: vec![
                            GradientStop {
                                offset: 0.0,
                                color: [255, 110, 80, 255],
                            },
                            GradientStop {
                                offset: 0.5,
                                color: [255, 220, 90, 255],
                            },
                            GradientStop {
                                offset: 1.0,
                                color: [60, 170, 255, 255],
                            },
                        ],
                    },
                    stroke: None,
                    scale_level: 0,
                },
            },
            Example {
                name: "ellipse-radial-outside-semi",
                inputs: vec![],
                params: ShapeRenderParams {
                    shape: ShapeKind::Ellipse {
                        width: 160.0,
                        height: 120.0,
                    },
                    fill: VectorFill::RadialGradient {
                        center: [0.5, 0.5],
                        edge: [1.0, 0.5],
                        stops: vec![
                            GradientStop {
                                offset: 0.0,
                                color: [100, 220, 160, 140],
                            },
                            GradientStop {
                                offset: 1.0,
                                color: [40, 90, 220, 140],
                            },
                        ],
                    },
                    stroke: Some(VectorStroke {
                        color: [255, 70, 70, 255],
                        width: 10.0,
                        align: StrokeAlign::Outside,
                        cap: StrokeCap::Round,
                        join: StrokeJoin::Round,
                        miter_limit: 4.0,
                        dash: vec![],
                        dash_offset: 0.0,
                    }),
                    scale_level: 0,
                },
            },
            Example {
                name: "polygon-inside-stroke",
                inputs: vec![],
                params: ShapeRenderParams {
                    shape: ShapeKind::Polygon {
                        width: 140.0,
                        height: 140.0,
                        sides: 6,
                        rotation_deg: 15.0,
                    },
                    fill: VectorFill::Solid {
                        color: [70, 140, 240, 255],
                    },
                    stroke: Some(VectorStroke {
                        color: [250, 230, 80, 255],
                        width: 12.0,
                        align: StrokeAlign::Inside,
                        cap: StrokeCap::Butt,
                        join: StrokeJoin::Miter,
                        miter_limit: 10.0,
                        dash: vec![],
                        dash_offset: 0.0,
                    }),
                    scale_level: 0,
                },
            },
            Example {
                name: "star-center-miter",
                inputs: vec![],
                params: ShapeRenderParams {
                    shape: ShapeKind::Star {
                        width: 150.0,
                        height: 150.0,
                        points: 5,
                        inner_ratio: 0.42,
                        rotation_deg: 0.0,
                    },
                    fill: VectorFill::Solid {
                        color: [255, 200, 50, 255],
                    },
                    stroke: Some(VectorStroke {
                        color: [40, 30, 20, 255],
                        width: 6.0,
                        align: StrokeAlign::Center,
                        cap: StrokeCap::Butt,
                        join: StrokeJoin::Miter,
                        miter_limit: 10.0,
                        dash: vec![],
                        dash_offset: 0.0,
                    }),
                    scale_level: 0,
                },
            },
            Example {
                name: "line-dashed-odd",
                inputs: vec![],
                params: ShapeRenderParams {
                    shape: ShapeKind::Line {
                        x1: 10.0,
                        y1: 20.0,
                        x2: 190.0,
                        y2: 80.0,
                    },
                    fill: VectorFill::None,
                    stroke: Some(VectorStroke {
                        color: [240, 245, 255, 255],
                        width: 6.0,
                        align: StrokeAlign::Center,
                        cap: StrokeCap::Round,
                        join: StrokeJoin::Round,
                        miter_limit: 4.0,
                        dash: vec![14.0, 6.0, 4.0],
                        dash_offset: 3.0,
                    }),
                    scale_level: 0,
                },
            },
            Example {
                name: "arrow-double-head",
                inputs: vec![],
                params: ShapeRenderParams {
                    shape: ShapeKind::Arrow {
                        x1: 20.0,
                        y1: 60.0,
                        x2: 200.0,
                        y2: 60.0,
                        head_length: 24.0,
                        head_width: 22.0,
                        start_head: true,
                        end_head: true,
                    },
                    fill: VectorFill::Solid {
                        color: [80, 210, 140, 255],
                    },
                    stroke: Some(VectorStroke {
                        color: [25, 45, 35, 255],
                        width: 6.0,
                        align: StrokeAlign::Center,
                        cap: StrokeCap::Butt,
                        join: StrokeJoin::Miter,
                        miter_limit: 6.0,
                        dash: vec![],
                        dash_offset: 0.0,
                    }),
                    scale_level: 0,
                },
            },
            Example {
                name: "path-evenodd-compound",
                inputs: vec![],
                params: ShapeRenderParams {
                    shape: ShapeKind::Path {
                        path: VectorPath {
                            subpaths: vec![
                                VectorSubpath {
                                    closed: true,
                                    nodes: vec![
                                        BezierNode {
                                            anchor: [80.0, 10.0],
                                            handle_in: Some([-38.0, 0.0]),
                                            handle_out: Some([38.0, 0.0]),
                                        },
                                        BezierNode {
                                            anchor: [150.0, 80.0],
                                            handle_in: Some([0.0, -38.0]),
                                            handle_out: Some([0.0, 38.0]),
                                        },
                                        BezierNode {
                                            anchor: [80.0, 150.0],
                                            handle_in: Some([38.0, 0.0]),
                                            handle_out: Some([-38.0, 0.0]),
                                        },
                                        BezierNode {
                                            anchor: [10.0, 80.0],
                                            handle_in: Some([0.0, 38.0]),
                                            handle_out: Some([0.0, -38.0]),
                                        },
                                    ],
                                },
                                VectorSubpath {
                                    closed: true,
                                    nodes: vec![
                                        corner_node(55.0, 55.0),
                                        corner_node(105.0, 55.0),
                                        corner_node(105.0, 105.0),
                                        corner_node(55.0, 105.0),
                                    ],
                                },
                            ],
                            fill_rule: VectorFillRule::EvenOdd,
                        },
                    },
                    fill: VectorFill::Solid {
                        color: [160, 110, 255, 255],
                    },
                    stroke: Some(VectorStroke {
                        color: [255, 255, 255, 255],
                        width: 4.0,
                        align: StrokeAlign::Outside,
                        cap: StrokeCap::Round,
                        join: StrokeJoin::Round,
                        miter_limit: 4.0,
                        dash: vec![],
                        dash_offset: 0.0,
                    }),
                    scale_level: 0,
                },
            },
            Example {
                name: "line-zero-round-cap",
                inputs: vec![],
                params: ShapeRenderParams {
                    shape: ShapeKind::Line {
                        x1: 50.0,
                        y1: 50.0,
                        x2: 50.0,
                        y2: 50.0,
                    },
                    fill: VectorFill::None,
                    stroke: Some(VectorStroke {
                        color: [255, 130, 60, 255],
                        width: 20.0,
                        align: StrokeAlign::Center,
                        cap: StrokeCap::Round,
                        join: StrokeJoin::Round,
                        miter_limit: 4.0,
                        dash: vec![],
                        dash_offset: 0.0,
                    }),
                    scale_level: 0,
                },
            },
        ]
    }
}

/// 推論・保存・プレビューの境界値単体テスト。
#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::Limits;
    use crate::render::preview::level_size;

    #[test]
    fn shape_bounds_matches_level_size_across_all_levels() {
        let p = ShapeRenderParams {
            shape: ShapeKind::RoundedRect {
                width: 251.0,
                height: 173.0,
                radius: 20.0,
            },
            fill: VectorFill::default(),
            stroke: Some(VectorStroke {
                color: [0, 0, 0, 255],
                width: 7.0,
                align: StrokeAlign::Outside,
                cap: StrokeCap::Round,
                join: StrokeJoin::Round,
                miter_limit: 4.0,
                dash: vec![],
                dash_offset: 0.0,
            }),
            scale_level: 0,
        };
        let b0 = shape_bounds(&p).unwrap();
        assert!(!b0.empty);
        for lvl in 1..=MAX_LEVEL {
            let mut pl = p.clone();
            pl.scale_level = lvl;
            let bl = shape_bounds(&pl).unwrap();
            assert_eq!(bl.width as u64, level_size(u64::from(b0.full_width), lvl));
            assert_eq!(bl.height as u64, level_size(u64::from(b0.full_height), lvl));
            assert_eq!((bl.origin_x, bl.origin_y), (b0.origin_x, b0.origin_y));
        }
    }

    #[test]
    fn limits_default_accepts_default_params() {
        let p = ShapeRenderParams::default();
        let lim = Limits::default();
        let cx = InferCx { limits: &lim };
        let inf = ShapeRender::infer(&p, &[], &cx).unwrap();
        assert!(matches!(
            inf.shape,
            Shape::Image {
                w: Dim::Exact(202),
                h: Dim::Exact(122),
                fmt: PixelFormat::Rgba8,
            }
        ));
    }
}
