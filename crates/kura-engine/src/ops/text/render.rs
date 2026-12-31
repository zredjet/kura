//! `text.render` v1：OS フォント DB 非依存の文字組版・描画操作（M25 段 1。docs/editing.md §25.2）。
//!
//! - `skrifa`・`harfrust`・`tiny-skia`・`unicode-bidi`・`unicode-vo` を直接駆動し、
//!   `port 0`（必須 `font`）および `port 1..=7`（任意 `fallback1..fallback7`）の固定フォント値のみから
//!   1 ビット決定的に組版・ラスタライズする。
//! - 推論形は空文字のみ `1×1` `Dim::Exact`、非空は `TextRenderParams` のみからタイトな保守的上界
//!   `Dim::AtMost(bound_w) × Dim::AtMost(bound_h)` を算出し、実行時に上界超過なら `EngineError::Limit`
//!   を返して E9 を数学的に保証する。

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use harfrust::{
    Direction, Feature, ShapeOptions, ShaperData, ShaperInstance, Tag as HfTag, UnicodeBuffer,
    Variation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use skrifa::instance::{Location, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::types::Tag as SkTag;
use skrifa::{FontRef, GlyphId, MetadataProvider};
use tiny_skia::{
    BlendMode, FillRule, Paint, Path, PathBuilder, Pixmap, PixmapPaint, Rect, Stroke, Transform,
};
use unicode_bidi::BidiInfo;
use unicode_vo::{Orientation, char_orientation};

use crate::error::{EngineError, IssueCode, Issues};
use crate::limits::Limits;
use crate::mapping::{SpaceMap, TimeMap};
use crate::monitor::{Monitor, NoMonitor};
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::util::{bad_param, param_issue};
use crate::ops::vector::{
    GradientStop, StrokeJoin, VectorFill, empty_transparent_raster, make_fill_paint,
    pixmap_to_raster, validate_vector_fill, vector_fill_is_opaque_solid, vector_fill_is_visible,
};
use crate::render::preview::{MAX_LEVEL, Preview, level_size, scale_len};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::InputGen;
use crate::testing::font_gen::FontPreset;
use crate::value::{FontData, Image, ImageMeta, PixelFormat, Value};

/// `text` の UTF-8 最大バイト数（65,536 B）。
pub const MAX_TEXT_BYTES: usize = 65_536;
/// `text` の最大 Unicode スカラー数（16,384）。
pub const MAX_TEXT_SCALARS: usize = 16_384;
/// `faceIndex` / `fallbackFaceIndices` の最大値。
pub const MAX_FACE_INDEX: u32 = 65_535;
/// 補助フォントの最大数（`fallback1..=7`）。
pub const MAX_FALLBACK_FONTS: usize = 7;
/// 可変フォント軸の最大指定数。
pub const MAX_VARIATIONS: usize = 16;
/// 縁取り幅の上限（px）。
pub const MAX_TEXT_STROKE_WIDTH: f64 = 200.0;
/// 縁取り `Miter` のマイター比上限（鋭角での異常スパイクを抑えつつ 60° 以上の角を尖らせる）。
const TEXT_MITER_LIMIT: f32 = 2.0;

/// 書字方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WritingMode {
    /// 横書き（左→右、行は上→下）。
    #[default]
    Horizontal,
    /// 縦書き（上→下、列は右→左）。
    Vertical,
}

/// テキスト配置モード。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextLayoutMode {
    /// ポイントテキスト（明示改行のみ）。
    #[default]
    Point,
    /// ボックステキスト（`boxExtent` で自動折り返し）。
    Box,
}

/// 揃え方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextAlign {
    /// 始端揃え（横＝左、縦＝上）。
    #[default]
    Start,
    /// 中央揃え。
    Center,
    /// 終端揃え（横＝右、縦＝下）。
    End,
}

/// 可変フォント軸の 1 設定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FontVariation {
    /// 4 文字の印字可能 ASCII OpenType タグ（例 `"wght"`, `"wdth"`）。
    pub tag: String,
    /// 軸の値（有限実数）。
    pub value: f64,
}

/// 文字の縁取り設定（文字本体を潰さないよう `2 × width` を外側縁取りとして描画）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TextStroke {
    /// ストレート RGBA8 色。
    pub color: [u8; 4],
    /// 外側への縁取り幅（`0.0..=200.0`、`0.0` はなし扱い）。
    pub width: f64,
    /// 角の結合方式（既定 `round`）。
    #[serde(default)]
    pub join: StrokeJoin,
}

fn default_font_size() -> f64 {
    48.0
}

fn default_line_height() -> f64 {
    1.3
}

/// `text.render` v1 の引数（全 16 キー・`schema().params` と 1:1 一致）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TextRenderParams {
    /// 描画する文字列（UTF-8 最大 65,536 B・最大 16,384 スカラー）。
    #[serde(default)]
    pub text: String,
    /// 主フォント内の face 番号（TTC 用、`0..=65535`）。
    #[serde(default)]
    pub face_index: u32,
    /// 補助フォント `fallback1..=7` ごとの face 番号。
    #[serde(default)]
    pub fallback_face_indices: Vec<u32>,
    /// フォントサイズ（px、`1.0..=2000.0`）。
    #[serde(default = "default_font_size")]
    pub font_size: f64,
    /// 書字方向（`horizontal` / `vertical`）。
    #[serde(default)]
    pub writing_mode: WritingMode,
    /// 配置モード（`point` / `box`）。
    #[serde(default)]
    pub layout: TextLayoutMode,
    /// ボックス配置時の折り返し幅／高さ（px、`1.0..=32768.0`）。`layout == Box` 時は必須。
    #[serde(default)]
    pub box_extent: Option<f64>,
    /// 揃え（`start` / `center` / `end`）。
    #[serde(default)]
    pub align: TextAlign,
    /// 行送り倍率（`0.5..=4.0`）。
    #[serde(default = "default_line_height")]
    pub line_height: f64,
    /// 字間追加量（px、`-500.0..=500.0`）。
    #[serde(default)]
    pub letter_spacing: f64,
    /// 下線（縦書きは右側傍線）。
    #[serde(default)]
    pub underline: bool,
    /// 打消し線。
    #[serde(default)]
    pub strikethrough: bool,
    /// 可変フォント軸設定（最大 16 軸、重複タグ不可）。
    #[serde(default)]
    pub variations: Vec<FontVariation>,
    /// 塗り（なし／単色／線形・円形グラデーション）。
    #[serde(default)]
    pub fill: VectorFill,
    /// 縁取り（任意）。
    #[serde(default)]
    pub stroke: Option<TextStroke>,
    /// プレビュー縮小レベル（隠し引数、`0..=3`、`Preview::Scaled` 用）。
    #[serde(default)]
    pub scale_level: u8,
}

impl Default for TextRenderParams {
    fn default() -> Self {
        Self {
            text: String::new(),
            face_index: 0,
            fallback_face_indices: Vec::new(),
            font_size: default_font_size(),
            writing_mode: WritingMode::Horizontal,
            layout: TextLayoutMode::Point,
            box_extent: None,
            align: TextAlign::Start,
            line_height: default_line_height(),
            letter_spacing: 0.0,
            underline: false,
            strikethrough: false,
            variations: Vec::new(),
            fill: VectorFill::default(),
            stroke: None,
            scale_level: 0,
        }
    }
}

/// 決定的なアンカー基準の切り出し矩形（段 4 の実寸解決・`blend.offset` 0 ドリフト同期用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextLayoutMetrics {
    /// アンカー原点 `(0, 0)` に対する切り出し左上 X（等倍整数 px）。
    pub origin_x: i64,
    /// アンカー原点 `(0, 0)` に対する切り出し左上 Y（等倍整数 px）。
    pub origin_y: i64,
    /// 出力画像の幅（`scale_level` 適用後、最小 1）。
    pub width: u32,
    /// 出力画像の高さ（`scale_level` 適用後、最小 1）。
    pub height: u32,
    /// 可視インクが 0 個で `1×1` 透明ガードに落ちたか。
    pub empty: bool,
}

/// `ParamSchema::check_ranges` 用：`variations` の軽量範囲検査。
pub(crate) fn variations_out_of_range(v: &serde_json::Value) -> bool {
    let Ok(vars) = serde_json::from_value::<Vec<FontVariation>>(v.clone()) else {
        return false;
    };
    validate_variations(&vars).is_err()
}

/// `ParamSchema::check_ranges` 用：`stroke` の軽量範囲検査。
pub(crate) fn text_stroke_out_of_range(v: &serde_json::Value) -> bool {
    if v.is_null() {
        return false;
    }
    let Ok(st) = serde_json::from_value::<TextStroke>(v.clone()) else {
        return false;
    };
    validate_text_stroke(&st).is_err()
}

fn validate_variations(vars: &[FontVariation]) -> Result<(), Issues> {
    if vars.len() > MAX_VARIATIONS {
        return Err(param_issue(
            "variations",
            IssueCode::OutOfRange,
            format!("可変フォント軸は最大 {MAX_VARIATIONS} 個までです"),
        ));
    }
    let mut seen: BTreeSet<[u8; 4]> = BTreeSet::new();
    for v in vars {
        let bytes = v.tag.as_bytes();
        if bytes.len() != 4 || !bytes.iter().all(|b| (0x20..=0x7E).contains(b)) {
            return Err(param_issue(
                "variations",
                IssueCode::OutOfRange,
                "可変フォント軸のタグは 4 文字の ASCII で指定します",
            ));
        }
        let tag = [bytes[0], bytes[1], bytes[2], bytes[3]];
        if !seen.insert(tag) {
            return Err(param_issue(
                "variations",
                IssueCode::OutOfRange,
                format!("可変フォント軸のタグ '{}' が重複しています", v.tag),
            ));
        }
        if !v.value.is_finite() || !(-1_000_000.0..=1_000_000.0).contains(&v.value) {
            return Err(param_issue(
                "variations",
                IssueCode::OutOfRange,
                "可変フォント軸の値が範囲の外です",
            ));
        }
    }
    Ok(())
}

fn validate_text_stroke(st: &TextStroke) -> Result<(), Issues> {
    if !st.width.is_finite() || !(0.0..=MAX_TEXT_STROKE_WIDTH).contains(&st.width) {
        return Err(param_issue(
            "stroke",
            IssueCode::OutOfRange,
            format!("縁取りの幅は 0..={MAX_TEXT_STROKE_WIDTH} px の範囲で指定します"),
        ));
    }
    Ok(())
}

impl OpParams for TextRenderParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "text",
                    ParamKind::Text {
                        max_bytes: MAX_TEXT_BYTES as u32,
                    },
                    Unit::None,
                    json!(""),
                ),
                spec(
                    "faceIndex",
                    ParamKind::Int {
                        min: 0,
                        max: i64::from(MAX_FACE_INDEX),
                        step: 1,
                    },
                    Unit::None,
                    json!(0),
                ),
                spec(
                    "fallbackFaceIndices",
                    ParamKind::IntList {
                        min: 0,
                        max: i64::from(MAX_FACE_INDEX),
                        max_len: MAX_FALLBACK_FONTS as u32,
                    },
                    Unit::None,
                    json!([]),
                ),
                spec(
                    "fontSize",
                    ParamKind::Float {
                        min: 1.0,
                        max: 2000.0,
                        step: 1.0,
                    },
                    Unit::Px,
                    json!(48.0),
                ),
                spec(
                    "writingMode",
                    ParamKind::Enum {
                        values: &["horizontal", "vertical"],
                    },
                    Unit::None,
                    json!("horizontal"),
                ),
                spec(
                    "layout",
                    ParamKind::Enum {
                        values: &["point", "box"],
                    },
                    Unit::None,
                    json!("point"),
                ),
                spec(
                    "boxExtent",
                    ParamKind::Float {
                        min: 1.0,
                        max: 32_768.0,
                        step: 1.0,
                    },
                    Unit::Px,
                    json!(null),
                )
                .when("layout", &["box"]),
                spec(
                    "align",
                    ParamKind::Enum {
                        values: &["start", "center", "end"],
                    },
                    Unit::None,
                    json!("start"),
                ),
                spec(
                    "lineHeight",
                    ParamKind::Float {
                        min: 0.5,
                        max: 4.0,
                        step: 0.05,
                    },
                    Unit::Times,
                    json!(1.3),
                ),
                spec(
                    "letterSpacing",
                    ParamKind::Float {
                        min: -500.0,
                        max: 500.0,
                        step: 0.5,
                    },
                    Unit::Px,
                    json!(0.0),
                ),
                spec("underline", ParamKind::Bool, Unit::None, json!(false)),
                spec("strikethrough", ParamKind::Bool, Unit::None, json!(false)),
                spec(
                    "variations",
                    ParamKind::FontVariations,
                    Unit::None,
                    json!([]),
                ),
                spec(
                    "fill",
                    ParamKind::VectorFill,
                    Unit::None,
                    json!({ "kind": "solid", "color": [255, 255, 255, 255] }),
                ),
                spec("stroke", ParamKind::TextStroke, Unit::None, json!(null)),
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

impl TextRenderParams {
    /// 全引数の意味・値域を検証する（`TextRender::infer` および直接呼び出し用）。
    pub fn validate(&self) -> Result<(), Issues> {
        if self.text.len() > MAX_TEXT_BYTES {
            return Err(param_issue(
                "text",
                IssueCode::OutOfRange,
                format!("文字列は最大 {MAX_TEXT_BYTES} バイトまでです"),
            ));
        }
        if self.text.chars().count() > MAX_TEXT_SCALARS {
            return Err(param_issue(
                "text",
                IssueCode::OutOfRange,
                format!("文字列は最大 {MAX_TEXT_SCALARS} 文字までです"),
            ));
        }
        if self.face_index > MAX_FACE_INDEX {
            return Err(param_issue(
                "faceIndex",
                IssueCode::OutOfRange,
                "faceIndex が範囲の外です",
            ));
        }
        if self.fallback_face_indices.len() > MAX_FALLBACK_FONTS
            || self
                .fallback_face_indices
                .iter()
                .any(|&i| i > MAX_FACE_INDEX)
        {
            return Err(param_issue(
                "fallbackFaceIndices",
                IssueCode::OutOfRange,
                "fallbackFaceIndices が範囲の外です",
            ));
        }
        if !self.font_size.is_finite() || !(1.0..=2000.0).contains(&self.font_size) {
            return Err(param_issue(
                "fontSize",
                IssueCode::OutOfRange,
                "fontSize は 1..=2000 px の範囲で指定します",
            ));
        }
        if let Some(ext) = self.box_extent {
            if !ext.is_finite() || !(1.0..=32_768.0).contains(&ext) {
                return Err(param_issue(
                    "boxExtent",
                    IssueCode::OutOfRange,
                    "boxExtent は 1..=32768 px の範囲で指定します",
                ));
            }
        } else if self.layout == TextLayoutMode::Box {
            return Err(bad_param(
                "boxExtent",
                "ボックス配置では boxExtent が必要です",
            ));
        }
        if !self.line_height.is_finite() || !(0.5..=4.0).contains(&self.line_height) {
            return Err(param_issue(
                "lineHeight",
                IssueCode::OutOfRange,
                "lineHeight は 0.5..=4.0 の範囲で指定します",
            ));
        }
        if !self.letter_spacing.is_finite() || !(-500.0..=500.0).contains(&self.letter_spacing) {
            return Err(param_issue(
                "letterSpacing",
                IssueCode::OutOfRange,
                "letterSpacing は -500..=500 px の範囲で指定します",
            ));
        }
        validate_variations(&self.variations)?;
        validate_vector_fill(&self.fill, "fill")?;
        if let Some(st) = &self.stroke {
            validate_text_stroke(st)?;
        }
        if self.scale_level > MAX_LEVEL {
            return Err(param_issue(
                "scaleLevel",
                IssueCode::OutOfRange,
                "scaleLevel が範囲の外です",
            ));
        }
        Ok(())
    }
}

/// `\r\n` / `\r` を `\n` へ正規化する。
fn normalize_newlines(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

/// `TextRenderParams` と `Limits` のみから等倍（`scaleLevel = 0`）の保守的上界 `(bw0, bh0)` を算出する。
fn text_infer_full_bounds(p: &TextRenderParams, limits: &Limits) -> (u64, u64) {
    if p.text.is_empty() {
        return (1, 1);
    }
    let norm = normalize_newlines(&p.text);
    let mut total_scalars = 0usize;
    let mut paragraphs = 1usize;
    let mut cur_len = 0usize;
    let mut max_para_len = 0usize;
    for c in norm.chars() {
        total_scalars += 1;
        if c == '\n' {
            max_para_len = max_para_len.max(cur_len);
            cur_len = 0;
            paragraphs += 1;
        } else {
            cur_len += 1;
        }
    }
    max_para_len = max_para_len.max(cur_len);
    let n = total_scalars.max(1) as f64;
    let l_nl = paragraphs.max(1) as f64;
    let n_max = max_para_len.max(1) as f64;

    let s = p.font_size;
    let h_mul = p.line_height;
    let ls_abs = p.letter_spacing.abs();
    let stroke_w = p.stroke.as_ref().map_or(0.0, |st| st.width);
    let pad = stroke_w.ceil() + 2.0;

    let (b_inline, b_block) = match p.layout {
        TextLayoutMode::Point => {
            let inline = (n_max * (3.0 * s + ls_abs) + 4.0 * s).ceil() + 2.0 * pad;
            let block = ((l_nl * h_mul + 4.0) * s).ceil() + 2.0 * pad;
            (inline, block)
        }
        TextLayoutMode::Box => {
            let ext = p.box_extent.unwrap_or(1.0);
            let denom = 6.0 * s + 2.0 * ls_abs;
            let c_min = crate::math::max((ext / denom).floor(), 1.0);
            let l_box = l_nl + (n / c_min).ceil();
            let inline = (crate::math::max(ext, 4.0 * s) + 4.0 * s + ls_abs).ceil() + 2.0 * pad;
            let block = ((l_box * h_mul + 4.0) * s).ceil() + 2.0 * pad;
            (inline, block)
        }
    };

    let (bw0_f, bh0_f) = match p.writing_mode {
        WritingMode::Horizontal => (b_inline, b_block),
        WritingMode::Vertical => (b_block, b_inline),
    };
    let clamp_axis = |v: f64| -> u64 {
        if !v.is_finite() || v <= 1.0 {
            1
        } else if v >= limits.max_dim as f64 {
            limits.max_dim
        } else {
            (v as u64).clamp(1, limits.max_dim)
        }
    };
    (clamp_axis(bw0_f), clamp_axis(bh0_f))
}

/// 推論・実行時 E9 上界照合に共通して使うタイト保守的上界 `(bound_w, bound_h)`（`scale_level` 適用済み）。
///
/// 空文字のときは `(1, 1)` を返す（`infer` は `Dim::Exact(1)` として扱う）。
pub fn text_infer_bounds(p: &TextRenderParams, limits: &Limits) -> (u64, u64) {
    let (bw0, bh0) = text_infer_full_bounds(p, limits);
    (
        level_size(bw0, p.scale_level),
        level_size(bh0, p.scale_level),
    )
}

// ── 組版・アウトライン収集核 ──────────────────────────────────────────────────

/// 準備済みフォントスロット 1 件（主フォントまたは補助フォント）。
struct PreparedFont<'a> {
    font_ref: FontRef<'a>,
    location: Location,
    shaper_data: ShaperData,
    shaper_instance: ShaperInstance,
    upem: f64,
}

impl<'a> PreparedFont<'a> {
    fn open(
        data: &'a FontData,
        face_index: u32,
        variations: &[FontVariation],
    ) -> Result<Self, EngineError> {
        let font_ref =
            FontRef::from_index(data.bytes(), face_index).map_err(|e| EngineError::Decode {
                codec: crate::codec::font::DEC_ID.to_string(),
                message: format!("フォント face {face_index} を開けません: {e}"),
            })?;
        // 存在する軸だけ適用し、未知の軸は無視する（docs/editing.md §25.2）
        let mut sk_settings: Vec<(SkTag, f32)> = Vec::new();
        let mut hf_vars: Vec<Variation> = Vec::new();
        let axes = font_ref.axes();
        for v in variations {
            let b = v.tag.as_bytes();
            let sk_tag = SkTag::new(&[b[0], b[1], b[2], b[3]]);
            if axes.iter().any(|ax| ax.tag() == sk_tag) {
                sk_settings.push((sk_tag, v.value as f32));
                hf_vars.push(Variation {
                    tag: HfTag::new(&[b[0], b[1], b[2], b[3]]),
                    value: v.value as f32,
                });
            }
        }
        let location = axes.location(sk_settings.iter().copied());
        let shaper_data = ShaperData::new(&font_ref);
        let shaper_instance = ShaperInstance::from_variations(&font_ref, hf_vars);
        let upem = f64::from(
            font_ref
                .metrics(Size::unscaled(), &location)
                .units_per_em
                .max(1),
        );
        Ok(Self {
            font_ref,
            location,
            shaper_data,
            shaper_instance,
            upem,
        })
    }

    fn resolve_char(&self, ch: char, variant: Option<char>) -> bool {
        let cm = self.font_ref.charmap();
        if let Some(vs) = variant {
            match cm.map_variant(ch, vs) {
                Some(skrifa::charmap::MapVariant::UseDefault) => {
                    cm.map(ch).is_some_and(|g| g.to_u32() != 0)
                }
                Some(skrifa::charmap::MapVariant::Variant(g)) => g.to_u32() != 0,
                None => false,
            }
        } else {
            cm.map(ch).is_some_and(|g| g.to_u32() != 0)
        }
    }
}

/// 論理クラスタ 1 個（基本スカラー＋任意異体字セレクタ、解決済みフォント・縦書き回転）。
#[derive(Debug, Clone, Copy)]
struct TextCluster {
    byte_start: usize,
    byte_end: usize,
    base: char,
    font_slot: usize,
    /// 縦書き時の 90° 時計回り回転フラグ（横書きは常に `false`）。
    rotated: bool,
}

fn is_variation_selector(c: char) -> bool {
    matches!(c as u32, 0xFE00..=0xFE0F | 0xE0100..=0xE01EF)
}

fn is_gyoto_kinsoku(c: char) -> bool {
    matches!(
        c,
        '、' | '。'
            | '，'
            | '．'
            | '・'
            | '：'
            | '；'
            | '？'
            | '！'
            | ')'
            | '」'
            | '』'
            | '】'
            | '〕'
            | '〉'
            | '》'
            | '）'
            | 'ー'
            | 'ぁ'
            | 'ぃ'
            | 'ぅ'
            | 'ぇ'
            | 'ぉ'
            | 'っ'
            | 'ゃ'
            | 'ゅ'
            | 'ょ'
            | 'ゎ'
            | 'ァ'
            | 'ィ'
            | 'ゥ'
            | 'ェ'
            | 'ォ'
            | 'ッ'
            | 'ャ'
            | 'ュ'
            | 'ョ'
            | 'ヮ'
    )
}

fn is_gyomatsu_kinsoku(c: char) -> bool {
    matches!(c, '(' | '（' | '「' | '『' | '【' | '〔' | '〈' | '《')
}

fn is_cjk_breakable(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x3000..=0x30FF // CJK 記号・ひらがな・カタカナ
        | 0x31F0..=0x31FF // カタカナ拡張
        | 0x3400..=0x4DBF // CJK 統合漢字拡張 A
        | 0x4E00..=0x9FFF // CJK 統合漢字
        | 0xF900..=0xFAFF // CJK 互換漢字
        | 0xFF01..=0xFF60 // 全角英数・記号
        | 0xFFE0..=0xFFE6
        | 0x20000..=0x2FA1F // 補助面 CJK
    )
}

fn is_soft_space(c: char) -> bool {
    matches!(c, ' ' | '\t')
}

fn can_break_between(prev: char, next: char) -> bool {
    let base_ok = is_soft_space(prev)
        || prev == '\u{3000}'
        || prev == '-'
        || prev == '\u{2010}'
        || is_cjk_breakable(prev)
        || is_cjk_breakable(next);
    if !base_ok {
        return false;
    }
    !is_gyoto_kinsoku(next) && !is_gyomatsu_kinsoku(prev)
}

/// 段落をクラスタ列へ分解し、各クラスタのフォントスロットと縦書き回転を決める。
fn build_clusters(
    para: &str,
    fonts: &[PreparedFont<'_>],
    writing_mode: WritingMode,
) -> Vec<TextCluster> {
    let mut out = Vec::new();
    let mut iter = para.char_indices().peekable();
    while let Some((byte_start, ch)) = iter.next() {
        let mut byte_end = byte_start + ch.len_utf8();
        let mut variant = None;
        if let Some(&(_, next_ch)) = iter.peek()
            && is_variation_selector(next_ch)
        {
            variant = Some(next_ch);
            byte_end += next_ch.len_utf8();
            let _ = iter.next();
        }
        // 異体字セレクタ付きは `map_variant` 優先で走査し、見つからなければ基底コードポイントで走査
        let mut slot = None;
        if variant.is_some() {
            for (i, f) in fonts.iter().enumerate() {
                if f.resolve_char(ch, variant) {
                    slot = Some(i);
                    break;
                }
            }
        }
        if slot.is_none() {
            for (i, f) in fonts.iter().enumerate() {
                if f.resolve_char(ch, None) {
                    slot = Some(i);
                    break;
                }
            }
        }
        let font_slot = slot.unwrap_or(0);
        let rotated = match writing_mode {
            WritingMode::Horizontal => false,
            WritingMode::Vertical => matches!(
                char_orientation(ch),
                Orientation::Rotated | Orientation::TransformedOrRotated
            ),
        };
        out.push(TextCluster {
            byte_start,
            byte_end,
            base: ch,
            font_slot,
            rotated,
        });
    }
    out
}

/// シェーピング結果の 1 グリフ。
#[derive(Debug, Clone, Copy)]
struct ShapedGlyph {
    font_slot: usize,
    gid: u32,
    /// `para` 内での論理クラスタ番号（元の入力バイトオフセット由来）。
    cluster_id: u32,
    x_offset: f64,
    y_offset: f64,
    x_advance: f64,
    y_advance: f64,
    rotated: bool,
}

/// `shape_run` のラン設定。
#[derive(Debug, Clone, Copy)]
struct RunShapeSpec {
    font_slot: usize,
    cluster_base: u32,
    direction: Direction,
    font_size: f64,
    rotated: bool,
    vertical_upright: bool,
}

/// 同一フォント・同一方向の連続ランを `harfrust` でシェーピングする。
fn shape_run(font: &PreparedFont<'_>, slice: &str, spec: RunShapeSpec) -> Vec<ShapedGlyph> {
    if slice.is_empty() {
        return Vec::new();
    }
    let mut buf = UnicodeBuffer::new();
    buf.push_str(slice);
    buf.guess_segment_properties();
    // `guess_segment_properties` 後に明示方向を確定させる（BiDi / 縦書き方向を上書きされないように）
    buf.set_direction(spec.direction);

    let shaper = font
        .shaper_data
        .shaper(&font.font_ref)
        .instance(Some(&font.shaper_instance))
        .build();

    let features: Vec<Feature> = if spec.vertical_upright {
        vec![
            Feature::new(HfTag::new(b"vert"), 1, ..),
            Feature::new(HfTag::new(b"vrt2"), 1, ..),
            Feature::new(HfTag::new(b"liga"), 1, ..),
            Feature::new(HfTag::new(b"calt"), 1, ..),
        ]
    } else {
        vec![
            Feature::new(HfTag::new(b"liga"), 1, ..),
            Feature::new(HfTag::new(b"kern"), 1, ..),
            Feature::new(HfTag::new(b"calt"), 1, ..),
        ]
    };

    let output = shaper.shape(buf, ShapeOptions::default().features(&features));
    let scale = spec.font_size / font.upem;
    let infos = output.glyph_infos();
    let positions = output.glyph_positions();
    let mut out = Vec::with_capacity(infos.len());
    for (info, pos) in infos.iter().zip(positions.iter()) {
        out.push(ShapedGlyph {
            font_slot: spec.font_slot,
            gid: info.glyph_id,
            cluster_id: spec.cluster_base.saturating_add(info.cluster),
            x_offset: f64::from(pos.x_offset) * scale,
            y_offset: f64::from(pos.y_offset) * scale,
            x_advance: f64::from(pos.x_advance) * scale,
            y_advance: f64::from(pos.y_advance) * scale,
            rotated: spec.rotated,
        });
    }
    out
}

/// ボックス折り返し用：段落内各クラスタの論理インライン送り幅を $O(N)$ で一括計測する。
fn measure_cluster_advances(
    para: &str,
    clusters: &[TextCluster],
    fonts: &[PreparedFont<'_>],
    writing_mode: WritingMode,
    font_size: f64,
) -> Vec<f64> {
    let mut adv = vec![0.0f64; clusters.len()];
    if clusters.is_empty() {
        return adv;
    }
    let mut i = 0usize;
    while i < clusters.len() {
        let slot = clusters[i].font_slot;
        let rot = clusters[i].rotated;
        let start_i = i;
        while i < clusters.len() && clusters[i].font_slot == slot && clusters[i].rotated == rot {
            i += 1;
        }
        let b_start = clusters[start_i].byte_start;
        let b_end = clusters[i - 1].byte_end;
        let slice = &para[b_start..b_end];
        let vertical_upright = writing_mode == WritingMode::Vertical && !rot;
        let dir = if vertical_upright {
            Direction::TopToBottom
        } else {
            Direction::LeftToRight
        };
        let glyphs = shape_run(
            &fonts[slot],
            slice,
            RunShapeSpec {
                font_slot: slot,
                cluster_base: b_start as u32,
                direction: dir,
                font_size,
                rotated: rot,
                vertical_upright,
            },
        );
        for g in glyphs {
            let rel_byte = g.cluster_id as usize;
            // `clusters[start_i..i]` は `byte_start` 昇順なので決定的な `partition_point` で O(log N) 帰属
            let sub = &clusters[start_i..i];
            let local_idx = sub
                .partition_point(|c| c.byte_start <= rel_byte)
                .saturating_sub(1);
            let step = if vertical_upright {
                if g.y_advance < 0.0 {
                    -g.y_advance
                } else {
                    font_size
                }
            } else {
                g.x_advance
            };
            adv[start_i + local_idx] += step;
        }
    }
    adv
}

/// 論理行 1 本のクラスタ範囲（`trim_end` はソフト折り返し末尾の空白を除いた描画範囲）。
#[derive(Debug, Clone, Copy)]
struct LogicalLine {
    start: usize,
    end: usize,
}

/// 論理順ボックス折り返し（UAX #9 L2 準拠：BiDi 視覚並び替えより前に実行。最小 1 クラスタ消費で無限ループ不可能）。
fn wrap_paragraph(
    clusters: &[TextCluster],
    advances: &[f64],
    box_extent: f64,
    letter_spacing: f64,
) -> Vec<LogicalLine> {
    if clusters.is_empty() {
        return vec![LogicalLine { start: 0, end: 0 }];
    }
    let mut lines = Vec::new();
    let mut line_start = 0usize;
    while line_start < clusters.len() {
        // 最低 1 クラスタは必ず消費し、行頭からの追い出し後退は行わない（無限ループ防止）
        let mut idx = line_start + 1;
        let mut cursor = advances[line_start];
        let mut min_pos = crate::math::min(0.0, cursor);
        let mut max_pos = crate::math::max(0.0, cursor);
        let mut last_good_break: Option<usize> = None;

        while idx < clusters.len() {
            if can_break_between(clusters[idx - 1].base, clusters[idx].base) {
                last_good_break = Some(idx);
            }
            let next_start = cursor + letter_spacing;
            let next_end = next_start + advances[idx];
            let next_min = crate::math::min(min_pos, crate::math::min(next_start, next_end));
            let next_max = crate::math::max(max_pos, crate::math::max(next_start, next_end));
            if next_max - next_min > box_extent {
                // 折り返し位置を決定
                if is_soft_space(clusters[idx].base) {
                    // 溢れたのが空白自身なら空白までを現在行へ消費して次行の先頭を綺麗にする
                    let vis_end = idx;
                    lines.push(LogicalLine {
                        start: line_start,
                        end: vis_end,
                    });
                    line_start = idx + 1;
                    break;
                } else if let Some(brk) = last_good_break {
                    // 禁則を満たす直近の折り返し点（末尾のソフト空白は揃え幅から除外）
                    let mut vis_end = brk;
                    while vis_end > line_start && is_soft_space(clusters[vis_end - 1].base) {
                        vis_end -= 1;
                    }
                    lines.push(LogicalLine {
                        start: line_start,
                        end: vis_end,
                    });
                    line_start = brk;
                    break;
                } else {
                    // 単一長語または禁則連続：文字単位フォールバック折り返し（idx >= line_start + 1 保証）
                    lines.push(LogicalLine {
                        start: line_start,
                        end: idx,
                    });
                    line_start = idx;
                    break;
                }
            }
            cursor = next_end;
            min_pos = next_min;
            max_pos = next_max;
            idx += 1;
        }
        if idx >= clusters.len() {
            lines.push(LogicalLine {
                start: line_start,
                end: clusters.len(),
            });
            break;
        }
    }
    lines
}

/// 1 行（横書き）または 1 列（縦書き）のシェーピング済み配置情報。
struct ShapedLine {
    glyphs: Vec<ShapedGlyph>,
    /// 行／列のインライン実幅（px、非負）。
    extent: f64,
}

/// 横書き 1 論理行を UAX #9 BiDi 視覚順ランへ変換してシェーピングする。
fn shape_horizontal_line(
    para: &str,
    clusters: &[TextCluster],
    line: LogicalLine,
    fonts: &[PreparedFont<'_>],
    font_size: f64,
    letter_spacing: f64,
) -> ShapedLine {
    if line.start >= line.end {
        return ShapedLine {
            glyphs: Vec::new(),
            extent: 0.0,
        };
    }
    let line_b_start = clusters[line.start].byte_start;
    let line_b_end = clusters[line.end - 1].byte_end;
    let line_slice = &para[line_b_start..line_b_end];
    let line_clusters = &clusters[line.start..line.end];

    let bidi = BidiInfo::new(line_slice, None);
    let Some(bidi_para) = bidi.paragraphs.first() else {
        return ShapedLine {
            glyphs: Vec::new(),
            extent: 0.0,
        };
    };
    let (levels, visual_runs) = bidi.visual_runs(bidi_para, 0..line_slice.len());

    let mut glyphs = Vec::new();
    for run in visual_runs {
        if run.is_empty() {
            continue;
        }
        let rtl = levels[run.start].is_rtl();
        let abs_start = line_b_start + run.start;
        let abs_end = line_b_start + run.end;

        // この視覚ランに属するクラスタを同一フォント連続サブランへ分割（先頭バイト帰属で複スカラー脱落防止）
        let mut sub_runs: Vec<(usize, usize, usize)> = Vec::new();
        for c in line_clusters {
            if c.byte_start >= abs_start && c.byte_start < abs_end {
                if let Some(last) = sub_runs.last_mut()
                    && last.0 == c.font_slot
                    && last.2 == c.byte_start
                {
                    last.2 = c.byte_end;
                } else {
                    sub_runs.push((c.font_slot, c.byte_start, c.byte_end));
                }
            }
        }
        // RTL 視覚ランでは論理順の後ろのサブランが視覚的には左に来る
        if rtl {
            sub_runs.reverse();
        }
        let dir = if rtl {
            Direction::RightToLeft
        } else {
            Direction::LeftToRight
        };
        for (slot, s_b0, s_b1) in sub_runs {
            let sub_slice = &para[s_b0..s_b1];
            let shaped = shape_run(
                &fonts[slot],
                sub_slice,
                RunShapeSpec {
                    font_slot: slot,
                    cluster_base: s_b0 as u32,
                    direction: dir,
                    font_size,
                    rotated: false,
                    vertical_upright: false,
                },
            );
            glyphs.extend(shaped);
        }
    }

    let mut extent = 0.0f64;
    for (idx, g) in glyphs.iter().enumerate() {
        extent += g.x_advance;
        if idx + 1 < glyphs.len() && glyphs[idx + 1].cluster_id != g.cluster_id {
            extent += letter_spacing;
        }
    }
    ShapedLine {
        glyphs,
        extent: crate::math::max(extent, 0.0),
    }
}

/// 縦書き 1 論理列を正立（`U`/`Tu`・`TopToBottom`＋`vert`/`vrt2`）と 90° 回転（`R`/`Tr`）へ分けてシェーピングする。
fn shape_vertical_column(
    para: &str,
    clusters: &[TextCluster],
    line: LogicalLine,
    fonts: &[PreparedFont<'_>],
    font_size: f64,
    letter_spacing: f64,
) -> ShapedLine {
    if line.start >= line.end {
        return ShapedLine {
            glyphs: Vec::new(),
            extent: 0.0,
        };
    }
    let col_clusters = &clusters[line.start..line.end];
    let mut glyphs = Vec::new();
    let mut i = 0usize;
    while i < col_clusters.len() {
        let slot = col_clusters[i].font_slot;
        let rot = col_clusters[i].rotated;
        let s_start = i;
        while i < col_clusters.len()
            && col_clusters[i].font_slot == slot
            && col_clusters[i].rotated == rot
        {
            i += 1;
        }
        let b0 = col_clusters[s_start].byte_start;
        let b1 = col_clusters[i - 1].byte_end;
        let sub_slice = &para[b0..b1];
        let (dir, vertical_upright) = if rot {
            (Direction::LeftToRight, false)
        } else {
            (Direction::TopToBottom, true)
        };
        let shaped = shape_run(
            &fonts[slot],
            sub_slice,
            RunShapeSpec {
                font_slot: slot,
                cluster_base: b0 as u32,
                direction: dir,
                font_size,
                rotated: rot,
                vertical_upright,
            },
        );
        glyphs.extend(shaped);
    }

    let mut extent = 0.0f64;
    for (idx, g) in glyphs.iter().enumerate() {
        let step = if g.rotated {
            g.x_advance
        } else if g.y_advance < 0.0 {
            -g.y_advance
        } else {
            font_size
        };
        extent += step;
        if idx + 1 < glyphs.len() && glyphs[idx + 1].cluster_id != g.cluster_id {
            extent += letter_spacing;
        }
    }
    ShapedLine {
        glyphs,
        extent: crate::math::max(extent, 0.0),
    }
}

/// `skrifa::outline::OutlinePen` を `tiny_skia::PathBuilder` へ変換するアダプタ（Y 上向き→Y 下向き変換＋縦書き 90° 回転対応）。
struct SkiaPen<'a> {
    pb: &'a mut PathBuilder,
    origin_x: f32,
    origin_y: f32,
    rotated_90cw: bool,
}

impl SkiaPen<'_> {
    #[inline]
    fn map(&self, x: f32, y: f32) -> (f32, f32) {
        if self.rotated_90cw {
            // Y-up (x, y) -> Y-down local (x, -y) -> 90° 時計回り (y, x)
            (self.origin_x + y, self.origin_y + x)
        } else {
            (self.origin_x + x, self.origin_y - y)
        }
    }
}

impl OutlinePen for SkiaPen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let (mx, my) = self.map(x, y);
        self.pb.move_to(mx, my);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let (mx, my) = self.map(x, y);
        self.pb.line_to(mx, my);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let (mcx, mcy) = self.map(cx0, cy0);
        let (mx, my) = self.map(x, y);
        self.pb.quad_to(mcx, mcy, mx, my);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let (mc0x, mc0y) = self.map(cx0, cy0);
        let (mc1x, mc1y) = self.map(cx1, cy1);
        let (mx, my) = self.map(x, y);
        self.pb.cubic_to(mc0x, mc0y, mc1x, mc1y, mx, my);
    }

    fn close(&mut self) {
        self.pb.close();
    }
}

fn push_rect_path(pb: &mut PathBuilder, x: f32, y: f32, w: f32, h: f32) {
    if w <= 0.0 || h <= 0.0 || !x.is_finite() || !y.is_finite() {
        return;
    }
    pb.move_to(x, y);
    pb.line_to(x + w, y);
    pb.line_to(x + w, y + h);
    pb.line_to(x, y + h);
    pb.close();
}

/// レイアウト済みパスと切り出し矩形。
struct BuiltText {
    path: Option<Path>,
    /// グラデーション `[0, 1]²` 基準のパス本体タイト外接矩形。
    path_bounds: Option<Rect>,
    metrics: TextLayoutMetrics,
}

fn build_text_layout(
    p: &TextRenderParams,
    font_datas: &[&FontData],
    limits: &Limits,
    mon: &dyn Monitor,
) -> Result<BuiltText, EngineError> {
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    let empty_result = BuiltText {
        path: None,
        path_bounds: None,
        metrics: TextLayoutMetrics {
            origin_x: 0,
            origin_y: 0,
            width: 1,
            height: 1,
            empty: true,
        },
    };
    let has_fill = vector_fill_is_visible(&p.fill);
    let has_stroke = p
        .stroke
        .as_ref()
        .is_some_and(|st| st.width > 0.0 && st.color[3] > 0);
    if p.text.is_empty() || (!has_fill && !has_stroke) {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        return Ok(empty_result);
    }

    let prepared = catch_unwind(AssertUnwindSafe(
        || -> Result<Vec<PreparedFont<'_>>, EngineError> {
            let mut list = Vec::with_capacity(font_datas.len());
            for (slot, fd) in font_datas.iter().enumerate() {
                if mon.canceled() {
                    return Err(EngineError::Canceled);
                }
                let face_idx = if slot == 0 {
                    p.face_index
                } else {
                    p.fallback_face_indices.get(slot - 1).copied().unwrap_or(0)
                };
                list.push(PreparedFont::open(fd, face_idx, &p.variations)?);
            }
            Ok(list)
        },
    ))
    .map_err(|_| EngineError::Decode {
        codec: crate::codec::font::DEC_ID.to_string(),
        message: "フォント解析中に異常が起きました".into(),
    })??;

    let primary = &prepared[0];
    let sk_size = Size::new(p.font_size as f32);
    let primary_metrics = primary.font_ref.metrics(sk_size, &primary.location);
    let ascent_0 = if primary_metrics.ascent > 0.0 {
        f64::from(primary_metrics.ascent)
    } else {
        0.8 * p.font_size
    };
    let descent_0 = if primary_metrics.descent < 0.0 {
        f64::from(primary_metrics.descent)
    } else {
        -0.2 * p.font_size
    };
    let underline_offset = primary_metrics
        .underline
        .map_or(-0.1 * p.font_size, |m| f64::from(m.offset));
    let underline_thick = primary_metrics
        .underline
        .map_or(crate::math::max(p.font_size * 0.06, 1.0), |m| {
            crate::math::max(f64::from(m.thickness), 1.0)
        });
    let strike_offset = primary_metrics
        .strikeout
        .map_or(0.3 * p.font_size, |m| f64::from(m.offset));
    let strike_thick = primary_metrics
        .strikeout
        .map_or(crate::math::max(p.font_size * 0.06, 1.0), |m| {
            crate::math::max(f64::from(m.thickness), 1.0)
        });

    let norm = normalize_newlines(&p.text);
    let mut all_lines: Vec<ShapedLine> = Vec::new();

    for para in norm.split('\n') {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let clusters = build_clusters(para, &prepared, p.writing_mode);
        let logical_lines = match p.layout {
            TextLayoutMode::Point => vec![LogicalLine {
                start: 0,
                end: clusters.len(),
            }],
            TextLayoutMode::Box => {
                let adv = measure_cluster_advances(
                    para,
                    &clusters,
                    &prepared,
                    p.writing_mode,
                    p.font_size,
                );
                wrap_paragraph(
                    &clusters,
                    &adv,
                    p.box_extent.unwrap_or(1.0),
                    p.letter_spacing,
                )
            }
        };
        for line in logical_lines {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let shaped = match p.writing_mode {
                WritingMode::Horizontal => shape_horizontal_line(
                    para,
                    &clusters,
                    line,
                    &prepared,
                    p.font_size,
                    p.letter_spacing,
                ),
                WritingMode::Vertical => shape_vertical_column(
                    para,
                    &clusters,
                    line,
                    &prepared,
                    p.font_size,
                    p.letter_spacing,
                ),
            };
            all_lines.push(shaped);
        }
    }

    // アウトライン収集（`skrifa` ヒンティング OFF）
    let mut pb = PathBuilder::new();
    let line_step = p.font_size * p.line_height;
    let col_width = p.font_size;

    let outline_collections: Vec<_> = prepared
        .iter()
        .map(|f| f.font_ref.outline_glyphs())
        .collect();

    catch_unwind(AssertUnwindSafe(|| -> Result<(), EngineError> {
        match p.writing_mode {
            WritingMode::Horizontal => {
                for (line_idx, line) in all_lines.iter().enumerate() {
                    if mon.canceled() {
                        return Err(EngineError::Canceled);
                    }
                    let line_x = match (p.layout, p.align) {
                        (_, TextAlign::Start) => 0.0,
                        (TextLayoutMode::Point, TextAlign::Center) => -line.extent * 0.5,
                        (TextLayoutMode::Point, TextAlign::End) => -line.extent,
                        (TextLayoutMode::Box, TextAlign::Center) => {
                            (p.box_extent.unwrap_or(0.0) - line.extent) * 0.5
                        }
                        (TextLayoutMode::Box, TextAlign::End) => {
                            p.box_extent.unwrap_or(0.0) - line.extent
                        }
                    };
                    let baseline_y = ascent_0 + (line_idx as f64) * line_step;
                    let mut cursor_x = line_x;
                    for (gi, g) in line.glyphs.iter().enumerate() {
                        let gx = (cursor_x + g.x_offset) as f32;
                        let gy = (baseline_y - g.y_offset) as f32;
                        if let Some(outline) =
                            outline_collections[g.font_slot].get(GlyphId::new(g.gid))
                        {
                            let settings =
                                DrawSettings::unhinted(sk_size, &prepared[g.font_slot].location);
                            let mut pen = SkiaPen {
                                pb: &mut pb,
                                origin_x: gx,
                                origin_y: gy,
                                rotated_90cw: false,
                            };
                            let _ = outline.draw(settings, &mut pen);
                        }
                        cursor_x += g.x_advance;
                        if gi + 1 < line.glyphs.len()
                            && line.glyphs[gi + 1].cluster_id != g.cluster_id
                        {
                            cursor_x += p.letter_spacing;
                        }
                    }
                    if line.extent > 0.0 {
                        if p.underline {
                            let uy = baseline_y - underline_offset - underline_thick * 0.5;
                            push_rect_path(
                                &mut pb,
                                line_x as f32,
                                uy as f32,
                                line.extent as f32,
                                underline_thick as f32,
                            );
                        }
                        if p.strikethrough {
                            let sy = baseline_y - strike_offset - strike_thick * 0.5;
                            push_rect_path(
                                &mut pb,
                                line_x as f32,
                                sy as f32,
                                line.extent as f32,
                                strike_thick as f32,
                            );
                        }
                    }
                }
            }
            WritingMode::Vertical => {
                for (col_idx, col) in all_lines.iter().enumerate() {
                    if mon.canceled() {
                        return Err(EngineError::Canceled);
                    }
                    // 列 0 右端 = x = 0、列 i 中心 = -col_width/2 - i * S * H
                    let col_center_x = -col_width * 0.5 - (col_idx as f64) * line_step;
                    let col_y = match (p.layout, p.align) {
                        (_, TextAlign::Start) => 0.0,
                        (TextLayoutMode::Point, TextAlign::Center) => -col.extent * 0.5,
                        (TextLayoutMode::Point, TextAlign::End) => -col.extent,
                        (TextLayoutMode::Box, TextAlign::Center) => {
                            (p.box_extent.unwrap_or(0.0) - col.extent) * 0.5
                        }
                        (TextLayoutMode::Box, TextAlign::End) => {
                            p.box_extent.unwrap_or(0.0) - col.extent
                        }
                    };
                    let mut cursor_y = col_y;
                    // 回転横組ランのベースライン X（キャップハイト中心が列中心に揃うようオフセット）
                    let rot_baseline_x = col_center_x - (ascent_0 + descent_0) * 0.5;
                    for (gi, g) in col.glyphs.iter().enumerate() {
                        let (gx, gy, step) = if g.rotated {
                            let x = rot_baseline_x + g.y_offset;
                            let y = cursor_y + g.x_offset;
                            (x as f32, y as f32, g.x_advance)
                        } else {
                            let x = col_center_x + g.x_offset;
                            let y = cursor_y - g.y_offset;
                            let s = if g.y_advance < 0.0 {
                                -g.y_advance
                            } else {
                                p.font_size
                            };
                            (x as f32, y as f32, s)
                        };
                        if let Some(outline) =
                            outline_collections[g.font_slot].get(GlyphId::new(g.gid))
                        {
                            let settings =
                                DrawSettings::unhinted(sk_size, &prepared[g.font_slot].location);
                            let mut pen = SkiaPen {
                                pb: &mut pb,
                                origin_x: gx,
                                origin_y: gy,
                                rotated_90cw: g.rotated,
                            };
                            let _ = outline.draw(settings, &mut pen);
                        }
                        cursor_y += step;
                        if gi + 1 < col.glyphs.len()
                            && col.glyphs[gi + 1].cluster_id != g.cluster_id
                        {
                            cursor_y += p.letter_spacing;
                        }
                    }
                    if col.extent > 0.0 {
                        if p.underline {
                            // 縦書き傍線（列の右側）
                            let ux = col_center_x + col_width * 0.5 - underline_thick * 0.5;
                            push_rect_path(
                                &mut pb,
                                ux as f32,
                                col_y as f32,
                                underline_thick as f32,
                                col.extent as f32,
                            );
                        }
                        if p.strikethrough {
                            let sx = col_center_x - strike_thick * 0.5;
                            push_rect_path(
                                &mut pb,
                                sx as f32,
                                col_y as f32,
                                strike_thick as f32,
                                col.extent as f32,
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }))
    .map_err(|_| EngineError::Decode {
        codec: crate::codec::font::DEC_ID.to_string(),
        message: "グリフ輪郭の展開中に異常が起きました".into(),
    })??;

    let Some(path) = pb.finish() else {
        return Ok(empty_result);
    };
    let bounds = path.bounds();
    if !bounds.left().is_finite()
        || !bounds.top().is_finite()
        || !bounds.right().is_finite()
        || !bounds.bottom().is_finite()
        || (bounds.width() <= 0.0 && bounds.height() <= 0.0 && !has_stroke)
    {
        return Ok(empty_result);
    }

    let (min_x, min_y, max_x, max_y) = match &p.stroke {
        Some(st) if st.width > 0.0 && st.color[3] > 0 => match st.join {
            StrokeJoin::Miter => {
                let ts_stroke = Stroke {
                    width: (st.width * 2.0) as f32,
                    miter_limit: TEXT_MITER_LIMIT,
                    line_join: st.join.to_tiny_skia(),
                    ..Stroke::default()
                };
                let stroked = catch_unwind(AssertUnwindSafe(|| path.stroke(&ts_stroke, 1.0)))
                    .map_err(|_| {
                        EngineError::Internal("文字縁取り輪郭の計算中に異常が起きました".into())
                    })?;
                if let Some(stroked) = stroked {
                    let sb = stroked.bounds();
                    (
                        f64::from(crate::math::min32(bounds.left(), sb.left())),
                        f64::from(crate::math::min32(bounds.top(), sb.top())),
                        f64::from(crate::math::max32(bounds.right(), sb.right())),
                        f64::from(crate::math::max32(bounds.bottom(), sb.bottom())),
                    )
                } else {
                    (
                        f64::from(bounds.left()) - st.width,
                        f64::from(bounds.top()) - st.width,
                        f64::from(bounds.right()) + st.width,
                        f64::from(bounds.bottom()) + st.width,
                    )
                }
            }
            StrokeJoin::Round | StrokeJoin::Bevel => (
                f64::from(bounds.left()) - st.width,
                f64::from(bounds.top()) - st.width,
                f64::from(bounds.right()) + st.width,
                f64::from(bounds.bottom()) + st.width,
            ),
        },
        _ => (
            f64::from(bounds.left()),
            f64::from(bounds.top()),
            f64::from(bounds.right()),
            f64::from(bounds.bottom()),
        ),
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

    let full_w = u32::try_from(full_w_i64)
        .map_err(|_| EngineError::Limit("文字の出力幅が上限を超えました".into()))?;
    let full_h = u32::try_from(full_h_i64)
        .map_err(|_| EngineError::Limit("文字の出力高さが上限を超えました".into()))?;

    let out_w = scale_len(full_w, p.scale_level);
    let out_h = scale_len(full_h, p.scale_level);

    // E9 数学的保証：等倍・縮小レベルとも推論上界を超えていれば Limit で安全拒否する（レベル 0 とレベル k の対称性維持）
    let (bw0, bh0) = text_infer_full_bounds(p, limits);
    let bound_w = level_size(bw0, p.scale_level);
    let bound_h = level_size(bh0, p.scale_level);
    if u64::from(full_w) > bw0
        || u64::from(full_h) > bh0
        || u64::from(out_w) > bound_w
        || u64::from(out_h) > bound_h
    {
        return Err(EngineError::Limit(format!(
            "文字の出力寸法（等倍 {full_w}×{full_h}・縮小レベルの出力 {out_w}×{out_h}）が推論上界（等倍 {bw0}×{bh0}・縮小レベルの上界 {bound_w}×{bound_h}）を超えました"
        )));
    }

    Ok(BuiltText {
        path: Some(path),
        path_bounds: Some(bounds),
        metrics: TextLayoutMetrics {
            origin_x,
            origin_y,
            width: out_w,
            height: out_h,
            empty: false,
        },
    })
}

/// 決定的なレイアウトメトリクス（アンカー基準原点 `(origin_x, origin_y)` と切り出し寸法 `(w, h)`）を
/// `Pixmap` 確保なしで計算する（段 4 `kura-core` 実寸解決・`blend.offset` 0 ドリフト同期用）。
pub fn text_layout_metrics(
    p: &TextRenderParams,
    fonts: &[&FontData],
    limits: &Limits,
) -> Result<TextLayoutMetrics, EngineError> {
    p.validate().map_err(EngineError::Invalid)?;
    if fonts.is_empty() {
        return Err(EngineError::Internal("主フォントがありません".into()));
    }
    let built = build_text_layout(p, fonts, limits, &NoMonitor)?;
    Ok(built.metrics)
}

/// `text.render` v1 操作。
pub struct TextRender;

const INPUT_PORTS: &[PortSpec] = &[
    PortSpec {
        name: "font",
        accepts: &[ValueKind::Font],
        optional: false,
    },
    PortSpec {
        name: "fallback1",
        accepts: &[ValueKind::Font],
        optional: true,
    },
    PortSpec {
        name: "fallback2",
        accepts: &[ValueKind::Font],
        optional: true,
    },
    PortSpec {
        name: "fallback3",
        accepts: &[ValueKind::Font],
        optional: true,
    },
    PortSpec {
        name: "fallback4",
        accepts: &[ValueKind::Font],
        optional: true,
    },
    PortSpec {
        name: "fallback5",
        accepts: &[ValueKind::Font],
        optional: true,
    },
    PortSpec {
        name: "fallback6",
        accepts: &[ValueKind::Font],
        optional: true,
    },
    PortSpec {
        name: "fallback7",
        accepts: &[ValueKind::Font],
        optional: true,
    },
];

impl Op for TextRender {
    const ID: &'static str = "text.render";
    const VERSION: u16 = 1;
    type Params = TextRenderParams;

    fn signature() -> Signature {
        Signature {
            inputs: INPUT_PORTS,
            lift: Lift::None,
            numeric: Numeric::Float,
            meta: MetaAccess::Write,
        }
    }

    fn preview(_p: &TextRenderParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &TextRenderParams,
        level: u8,
        _inputs: &[Shape],
        _full_inputs: &[Shape],
    ) -> TextRenderParams {
        let mut out = p.clone();
        out.scale_level = p.scale_level.saturating_add(level).min(MAX_LEVEL);
        out
    }

    fn infer(p: &TextRenderParams, inputs: &[Shape], cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        p.validate()?;
        // 主フォント・補助フォントの faceIndex 範囲検証
        let Shape::Font { faces, .. } = inputs[0] else {
            return Err(param_issue(
                "font",
                IssueCode::BadInput,
                "主入力はフォントである必要があります",
            ));
        };
        if p.face_index >= faces {
            return Err(param_issue(
                "faceIndex",
                IssueCode::OutOfRange,
                format!(
                    "faceIndex（{}）がフォントの face 数（{faces}）を超えています",
                    p.face_index
                ),
            ));
        }
        let fallback_count = inputs.len().saturating_sub(1);
        if p.fallback_face_indices.len() > fallback_count {
            return Err(param_issue(
                "fallbackFaceIndices",
                IssueCode::OutOfRange,
                "fallbackFaceIndices の長さが接続された補助フォント数を超えています",
            ));
        }
        for (i, &fi) in p.fallback_face_indices.iter().enumerate() {
            if let Shape::Font {
                faces: fb_faces, ..
            } = inputs[i + 1]
                && fi >= fb_faces
            {
                return Err(param_issue(
                    "fallbackFaceIndices",
                    IssueCode::OutOfRange,
                    format!(
                        "補助フォント {} の faceIndex（{fi}）が face 数（{fb_faces}）を超えています",
                        i + 1
                    ),
                ));
            }
        }

        let shape = if p.text.is_empty() {
            Shape::Image {
                w: Dim::Exact(1),
                h: Dim::Exact(1),
                fmt: PixelFormat::Rgba8,
            }
        } else {
            let (bw, bh) = text_infer_bounds(p, cx.limits);
            Shape::Image {
                w: Dim::AtMost(bw),
                h: Dim::AtMost(bh),
                fmt: PixelFormat::Rgba8,
            }
        };
        if let Err(msg) = cx.limits.check(&shape) {
            return Err(param_issue("text", IssueCode::TooLarge, msg));
        }
        let cost = match shape {
            Shape::Image { w, h, .. } => w.max().saturating_mul(h.max()).max(1),
            _ => 1,
        };
        Ok(Inferred {
            shape,
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost,
        })
    }

    fn work_bytes(p: &TextRenderParams, _inputs: &[Shape], out: &Shape) -> Work {
        let has_fill = vector_fill_is_visible(&p.fill);
        let has_stroke = p
            .stroke
            .as_ref()
            .is_some_and(|st| st.width > 0.0 && st.color[3] > 0);
        if p.text.is_empty() || (!has_fill && !has_stroke) {
            return Work::ZERO;
        }
        let Shape::Image { w, h, .. } = *out else {
            return Work::ZERO;
        };
        let pm_bytes = w.max().saturating_mul(h.max()).saturating_mul(4);
        let needs_stroke_pm = has_stroke && !vector_fill_is_opaque_solid(&p.fill);
        let shared = if needs_stroke_pm {
            pm_bytes.saturating_mul(2)
        } else {
            pm_bytes
        };
        Work::shared(shared)
    }

    fn apply(
        p: &TextRenderParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let mut fonts: Vec<&FontData> = Vec::with_capacity(inputs.len());
        for v in inputs {
            let Value::Font(f) = v else {
                return Err(EngineError::Internal(
                    "text.render の入力がフォントではありません".into(),
                ));
            };
            fonts.push(f.as_ref());
        }

        let built = build_text_layout(p, &fonts, cx.limits, cx.mon)?;
        if built.metrics.empty {
            cx.check()?;
            let px = empty_transparent_raster(cx.mon)?;
            return Ok(Applied::value(Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }))));
        }
        cx.check()?;

        let (Some(path), Some(path_bounds)) = (built.path, built.path_bounds) else {
            let px = empty_transparent_raster(cx.mon)?;
            return Ok(Applied::value(Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }))));
        };

        let out_w = built.metrics.width;
        let out_h = built.metrics.height;
        let mut pixmap = Pixmap::new(out_w, out_h).ok_or_else(|| {
            EngineError::Limit(format!(
                "文字描画用 Pixmap（{out_w}×{out_h}）の確保に失敗しました"
            ))
        })?;

        let inv_scale = 1.0f32 / (1u32 << p.scale_level) as f32;
        let xform = Transform::from_translate(
            -(built.metrics.origin_x as f32),
            -(built.metrics.origin_y as f32),
        )
        .post_scale(inv_scale, inv_scale);

        let fill_paint = make_fill_paint(&p.fill, path_bounds);
        let stroke_opt = p
            .stroke
            .as_ref()
            .filter(|st| st.width > 0.0 && st.color[3] > 0);

        catch_unwind(AssertUnwindSafe(|| -> Result<(), EngineError> {
            if let Some(st) = stroke_opt {
                let mut stroke_paint = Paint {
                    anti_alias: true,
                    ..Paint::default()
                };
                stroke_paint.set_color_rgba8(st.color[0], st.color[1], st.color[2], st.color[3]);
                let ts_stroke = Stroke {
                    width: (st.width * 2.0) as f32,
                    miter_limit: TEXT_MITER_LIMIT,
                    line_join: st.join.to_tiny_skia(),
                    ..Stroke::default()
                };
                if vector_fill_is_opaque_solid(&p.fill) {
                    // 不透明単色塗り：2×width 縁取りを先に描き、その上から不透明塗りを重ねる
                    pixmap.stroke_path(&path, &stroke_paint, &ts_stroke, xform, None);
                    if let Some(fp) = &fill_paint {
                        pixmap.fill_path(&path, fp, FillRule::Winding, xform, None);
                    }
                } else {
                    // 半透明塗り／グラデ／塗りなし：一時 Pixmap で本体を Clear 抜きして Plus 合成（内部透け・AA シーム 0）
                    let mut stroke_pm = Pixmap::new(out_w, out_h).ok_or_else(|| {
                        EngineError::Limit(format!(
                            "縁取り用 Pixmap（{out_w}×{out_h}）の確保に失敗しました"
                        ))
                    })?;
                    stroke_pm.stroke_path(&path, &stroke_paint, &ts_stroke, xform, None);
                    let clear_paint = Paint {
                        blend_mode: BlendMode::Clear,
                        anti_alias: true,
                        ..Paint::default()
                    };
                    stroke_pm.fill_path(&path, &clear_paint, FillRule::Winding, xform, None);
                    if let Some(fp) = &fill_paint {
                        pixmap.fill_path(&path, fp, FillRule::Winding, xform, None);
                    }
                    let plus_paint = PixmapPaint {
                        opacity: 1.0,
                        blend_mode: BlendMode::Plus,
                        quality: tiny_skia::FilterQuality::Nearest,
                    };
                    pixmap.draw_pixmap(
                        0,
                        0,
                        stroke_pm.as_ref(),
                        &plus_paint,
                        Transform::identity(),
                        None,
                    );
                }
            } else if let Some(fp) = &fill_paint {
                pixmap.fill_path(&path, fp, FillRule::Winding, xform, None);
            }
            Ok(())
        }))
        .map_err(|_| EngineError::Internal("文字ラスタライズ中に異常が起きました".into()))??;

        cx.check()?;
        let px = pixmap_to_raster(&pixmap, cx.mon)?;
        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }))))
    }

    fn examples() -> Vec<Example<TextRenderParams>> {
        let std_font = InputGen::Font {
            preset: FontPreset::Standard,
        };
        let var_font = InputGen::Font {
            preset: FontPreset::Variable,
        };
        let ttc_font = InputGen::Font {
            preset: FontPreset::Ttc2Face,
        };
        let fb_font = InputGen::Font {
            preset: FontPreset::FallbackExtra,
        };
        vec![
            Example {
                name: "empty-text",
                params: TextRenderParams::default(),
                inputs: vec![std_font.clone()],
            },
            Example {
                name: "horizontal-ja-en-ligature-kern",
                params: TextRenderParams {
                    text: "AV fi 日本語\n2行目".into(),
                    font_size: 40.0,
                    ..TextRenderParams::default()
                },
                inputs: vec![std_font.clone()],
            },
            Example {
                name: "box-wrap-kinsoku-center",
                params: TextRenderParams {
                    text: "日本語の、組版と「禁則」を折り返す。HelloWorldLongWord".into(),
                    font_size: 28.0,
                    layout: TextLayoutMode::Box,
                    box_extent: Some(260.0),
                    align: TextAlign::Center,
                    line_height: 1.4,
                    letter_spacing: 1.5,
                    ..TextRenderParams::default()
                },
                inputs: vec![std_font.clone()],
            },
            Example {
                name: "vertical-tategaki-vert",
                params: TextRenderParams {
                    text: "「日本語」ABC、\n縦書きー。".into(),
                    font_size: 36.0,
                    writing_mode: WritingMode::Vertical,
                    ..TextRenderParams::default()
                },
                inputs: vec![std_font.clone()],
            },
            Example {
                name: "bidi-mixed-rtl-ltr",
                params: TextRenderParams {
                    text: "Hello אבגד World ابتث".into(),
                    font_size: 32.0,
                    align: TextAlign::End,
                    ..TextRenderParams::default()
                },
                inputs: vec![std_font.clone()],
            },
            Example {
                name: "gradient-stroke-translucent-decor",
                params: TextRenderParams {
                    text: "Decor\nLine".into(),
                    font_size: 44.0,
                    underline: true,
                    strikethrough: true,
                    fill: VectorFill::LinearGradient {
                        start: [0.0, 0.0],
                        end: [1.0, 1.0],
                        stops: vec![
                            GradientStop {
                                offset: 0.0,
                                color: [255, 80, 40, 180],
                            },
                            GradientStop {
                                offset: 1.0,
                                color: [40, 160, 255, 220],
                            },
                        ],
                    },
                    stroke: Some(TextStroke {
                        color: [20, 20, 30, 255],
                        width: 4.0,
                        join: StrokeJoin::Round,
                    }),
                    ..TextRenderParams::default()
                },
                inputs: vec![std_font.clone()],
            },
            Example {
                name: "fallback-and-ttc-face1",
                params: TextRenderParams {
                    text: "Aα★辺\u{E0101}\u{2000B}".into(),
                    face_index: 1,
                    fallback_face_indices: vec![0],
                    font_size: 36.0,
                    ..TextRenderParams::default()
                },
                inputs: vec![ttc_font, fb_font],
            },
            Example {
                name: "variable-font-wght-900",
                params: TextRenderParams {
                    text: "Weight".into(),
                    font_size: 42.0,
                    variations: vec![FontVariation {
                        tag: "wght".into(),
                        value: 900.0,
                    }],
                    fill: VectorFill::RadialGradient {
                        center: [0.5, 0.5],
                        edge: [1.0, 0.5],
                        stops: vec![
                            GradientStop {
                                offset: 0.0,
                                color: [255, 240, 120, 255],
                            },
                            GradientStop {
                                offset: 1.0,
                                color: [200, 60, 40, 255],
                            },
                        ],
                    },
                    stroke: Some(TextStroke {
                        color: [0, 0, 0, 255],
                        width: 2.5,
                        join: StrokeJoin::Bevel,
                    }),
                    ..TextRenderParams::default()
                },
                inputs: vec![var_font],
            },
            Example {
                name: "scaled-preview-level2",
                params: TextRenderParams {
                    text: "Preview 縮小".into(),
                    font_size: 48.0,
                    scale_level: 2,
                    ..TextRenderParams::default()
                },
                inputs: vec![std_font],
            },
        ]
    }
}
