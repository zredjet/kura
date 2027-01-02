//! ファズの対象 `m25_args`（M25 段 7。`fuzz/` の cargo-fuzz と `tests/fuzz_smoke.rs` の `m25_args`）：
//! M25 で導入した 3 操作（`text.render` v1・`shape.render` v1・`layer.effects` v1）および
//! `text.render → layer.effects`（`Dim::AtMost` `SpaceMap` 確定）を、構造化バイト列と生 JSON の両面から網羅検査する。
//!
//! 検査項目：
//! - `text.render` v1：横／縦・点／ボックス・禁則・BiDi・負／正 `letterSpacing`・可変軸・主＋補助フォント・
//!   TTC `faceIndex`・塗り 4 種・縁取り 3 角・`scaleLevel`・空文字 `1×1` `Tile::Zero`・`text_layout_metrics` 寸法一致
//! - `shape.render` v1：全 7 プリミティブ＋複合 3 次ベジェパス（`nonZero`/`evenOdd`）・**`shape_to_vector_path`
//!   変換前後 1 ビット完全一致不変条件**・3 配置ストローク・奇数長／負オフセット破線・0 長さ退化・`scaleLevel`
//! - `layer.effects` v1：4 効果 × 全 9 画素形式 × `260×260` 複数タイル境界・`Tile::Zero` 透過／不透過・
//!   `Indexed8` `palette[0]` 透過／不透過・`render_area` E18 1 ビット一致＆`fallbacks == 0`（上流穴あきタイルチェーン含む）・`previewPad`
//! - `text.render → layer.effects` チェーン：`Dim::AtMost` 出力での `SpaceMap::Affine` 確定・`render_area` E18・`plan_level(1)/(2)`
//! - 独立の凍結範囲検査（[`out_of_frozen_range`]：全 3 操作の未知キー・型・境界値・生 JSON インジェクションを含む）

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rand_chacha::rand_core::Rng;
use serde_json::{Value as J, json};

use crate::testing::font_gen::{FontPreset, generate_font_value};
use kura_engine::determinism;
use kura_engine::digest::Digest;
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, Node, NodeId,
    OutputId, OutputSpec, PortRef, RULES, SCHEMA,
};
use kura_engine::error::EngineError;
use kura_engine::geom::IRect;
use kura_engine::limits::Limits;
use kura_engine::mapping::{IntAffine, SpaceMap};
use kura_engine::monitor::NoMonitor;
use kura_engine::ops::layer::effects::{
    LayerEffectsParams, MAX_EFFECT_BLUR, MAX_EFFECT_OPACITY, MAX_EFFECT_SPREAD, MAX_PREVIEW_PAD,
    MAX_SHADOW_OFFSET, MAX_STROKE_WIDTH as FX_MAX_STROKE_WIDTH,
    MIN_STROKE_WIDTH as FX_MIN_STROKE_WIDTH, effective_pad,
};
use kura_engine::ops::shape::render::{
    MAX_ARROW_HEAD, MAX_DASH_ELEM, MAX_DASH_LEN, MAX_DASH_OFFSET, MAX_MITER_LIMIT, MAX_POLY_SIDES,
    MAX_ROTATION_DEG, MAX_SHAPE_COORD, MAX_STAR_RATIO, MAX_STROKE_WIDTH as SHAPE_MAX_STROKE_WIDTH,
    MAX_VECTOR_NODES, MAX_VECTOR_SUBPATHS, MIN_ARROW_HEAD, MIN_DASH_SUM, MIN_MITER_LIMIT,
    MIN_POLY_SIDES, MIN_SHAPE_DIM, MIN_STAR_RATIO, ShapeKind, ShapeRenderParams, shape_bounds,
    shape_to_vector_path,
};
use kura_engine::ops::text::render::{
    MAX_FACE_INDEX, MAX_FALLBACK_FONTS, MAX_TEXT_BYTES, MAX_TEXT_SCALARS, MAX_TEXT_STROKE_WIDTH,
    MAX_VARIATIONS, TextRenderParams, text_layout_metrics,
};
use kura_engine::ops::vector::{
    MAX_GRADIENT_COORD, MAX_VECTOR_GRADIENT_STOPS, MIN_VECTOR_GRADIENT_STOPS,
};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::preview::MAX_LEVEL;
use kura_engine::render::region::Area;
use kura_engine::render::{Engine, InputValue};
use kura_engine::value::{FontData, Image, ImageMeta, Palette, PixelFormat, Raster, Value};

/// 見出しのバイト数。
pub const M25_ARGS_HEADER: usize = 12;

/// ファズで使うエンジンの上限（`260×260` 複数タイル境界および効果パディング拡張を収める）。
pub const FUZZ_MAX_DIM: u64 = 512;
const FUZZ_MAX_PIXELS: u64 = 512 * 512;

/// 全 9 画素形式。
const ALL_FORMATS: [PixelFormat; 9] = [
    PixelFormat::Rgb8,
    PixelFormat::Rgba8,
    PixelFormat::Rgb16,
    PixelFormat::Rgba16,
    PixelFormat::Gray8,
    PixelFormat::GrayA8,
    PixelFormat::Gray16,
    PixelFormat::GrayA16,
    PixelFormat::Indexed8,
];

/// `m25_args` の検査系統 4 種。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum M25Case {
    /// `text.render` v1（横／縦・点／ボックス・禁則・BiDi・可変軸・補助フォント・塗り／縁取り・`scaleLevel`）。
    TextRender,
    /// `shape.render` v1（全 7 図形＋複合 3 次ベジェパス・`shape_to_vector_path` 1 ビット一致・3 配置線・破線）。
    ShapeRender,
    /// `layer.effects` v1（4 効果 × 全 9 形式 × `260×260` 複数タイル・`Tile::Zero`・E18 `fallbacks == 0`）。
    LayerEffects,
    /// `text.render`／`shape.render` → `layer.effects` 連結チェーン（`Dim::AtMost` `SpaceMap` 確定・`previewPad`・E18）。
    TextEffectsChain,
}

impl M25Case {
    /// 全 4 系統。
    pub const ALL: [Self; 4] = [
        Self::TextRender,
        Self::ShapeRender,
        Self::LayerEffects,
        Self::TextEffectsChain,
    ];

    /// 番号から系統を選ぶ。
    pub fn from_byte(b: u8) -> Self {
        Self::ALL[usize::from(b) % Self::ALL.len()]
    }

    /// 種生成用の番号。
    pub fn code(self) -> u8 {
        match self {
            Self::TextRender => 0,
            Self::ShapeRender => 1,
            Self::LayerEffects => 2,
            Self::TextEffectsChain => 3,
        }
    }

    /// ログ用の名前。
    pub fn name(self) -> &'static str {
        match self {
            Self::TextRender => "text.render",
            Self::ShapeRender => "shape.render",
            Self::LayerEffects => "layer.effects",
            Self::TextEffectsChain => "text+effects",
        }
    }
}

/// 1 回のファズ結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum M25Outcome {
    /// 計画・描画・キャッシュ・範囲描画・不変条件のすべてを完走した。
    Passed,
    /// 引数不正・上限超過など仕様どおり安全に拒否された（panic/`Internal` なし）。
    Refused,
}

/// 12 バイト見出し。
#[derive(Debug, Clone, Copy, Default)]
pub struct M25ArgsHead {
    /// 系統番号（[`M25Case`]）。
    pub case: u8,
    /// 画素形式（`ALL_FORMATS` 番号）。
    pub fmt: u8,
    /// 入力幅（`1..=32` へ写像、複数タイル時は `260`）。
    pub w: u8,
    /// 入力高さ（`1..=32` へ写像、複数タイル時は `260`）。
    pub h: u8,
    /// 画素パターン（0=雑音, 1=`Tile::Zero`, 2=ソフト勾配＋孤立半透明, 3=枠＋斜め線）。
    pub pattern: u8,
    /// 決定性シード。
    pub seed: u8,
    /// 範囲描画の矩形位置制御。
    pub region: u8,
    /// 共通フラグ（bit0=無効化, bit1=不透過パレット/不透過補助, bit2=`260×260` 複数タイル）。
    pub flags: u8,
    /// 系統固有補助バイト 0。
    pub aux0: u8,
    /// 系統固有補助バイト 1。
    pub aux1: u8,
    /// 系統固有補助バイト 2。
    pub aux2: u8,
    /// 系統固有補助バイト 3。
    pub aux3: u8,
}

impl M25ArgsHead {
    /// 先頭 12 バイトから読む（不足分は 0）。
    pub fn read(input: &[u8]) -> Self {
        let g = |i: usize| input.get(i).copied().unwrap_or(0);
        Self {
            case: g(0),
            fmt: g(1),
            w: g(2),
            h: g(3),
            pattern: g(4),
            seed: g(5),
            region: g(6),
            flags: g(7),
            aux0: g(8),
            aux1: g(9),
            aux2: g(10),
            aux3: g(11),
        }
    }

    /// 12 バイト配列へ変換する。
    pub fn bytes(self) -> [u8; M25_ARGS_HEADER] {
        [
            self.case,
            self.fmt,
            self.w,
            self.h,
            self.pattern,
            self.seed,
            self.region,
            self.flags,
            self.aux0,
            self.aux1,
            self.aux2,
            self.aux3,
        ]
    }

    /// 検査系統。
    pub fn case(self) -> M25Case {
        M25Case::from_byte(self.case)
    }

    /// 画素形式。
    pub fn pixel_format(self) -> PixelFormat {
        ALL_FORMATS[usize::from(self.fmt) % ALL_FORMATS.len()]
    }

    /// 入力寸法（`flags & 0x04` で `260×260` 複数タイル境界、それ以外は `1..=32`）。
    pub fn dims(self) -> (u32, u32) {
        if (self.flags & 0x04) != 0 {
            (260, 260)
        } else {
            (1 + u32::from(self.w % 32), 1 + u32::from(self.h % 32))
        }
    }
}

fn fuzz_engine() -> Result<Engine, EngineError> {
    Engine::with_limits(Limits {
        max_dim: FUZZ_MAX_DIM,
        max_pixels: FUZZ_MAX_PIXELS,
        max_value_bytes: 32 << 20,
        max_nodes: 64,
        max_font_bytes: 2 << 20,
        ..Limits::default()
    })
}

fn is_refusable_error(e: &EngineError) -> bool {
    matches!(
        e.root(),
        EngineError::Invalid(_)
            | EngineError::Limit(_)
            | EngineError::Unsupported(_)
            | EngineError::Decode { .. }
    )
}

// ── 独立の凍結範囲検査（out_of_frozen_range）─────────────────────────────────

/// 正規化 JSON の整数相当浮動小数（例：`0.0`・`5.0`）も整数として読む（`canonical_params` と整合）。
fn json_u64_exact(v: &J) -> Option<u64> {
    if let Some(u) = v.as_u64() {
        return Some(u);
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && (0.0..=9_007_199_254_740_992.0).contains(&f)
        && f.trunc() == f
    {
        return Some(f as u64);
    }
    None
}

fn json_i64_exact(v: &J) -> Option<i64> {
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && (-9_007_199_254_740_992.0..=9_007_199_254_740_992.0).contains(&f)
        && f.trunc() == f
    {
        return Some(f as i64);
    }
    None
}

fn json_f64_finite(v: &J) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite())
}

fn check_rgba8(v: &J, ctx: &str) -> Option<String> {
    let Some(arr) = v.as_array() else {
        return Some(format!("{ctx}: color が配列ではありません"));
    };
    if arr.len() != 4 {
        return Some(format!("{ctx}: color は 4 要素必要です"));
    }
    for (i, c) in arr.iter().enumerate() {
        match json_u64_exact(c) {
            Some(n) if n <= 255 => {}
            _ => return Some(format!("{ctx}: color[{i}] が 0..=255 整数ではありません")),
        }
    }
    None
}

fn check_pt2(v: &J, lo: f64, hi: f64, ctx: &str) -> Option<String> {
    let Some(arr) = v.as_array() else {
        return Some(format!("{ctx}: 2 要素座標ではありません"));
    };
    if arr.len() != 2 {
        return Some(format!("{ctx}: 座標長が 2 ではありません"));
    }
    for (i, c) in arr.iter().enumerate() {
        match json_f64_finite(c) {
            Some(x) if (lo..=hi).contains(&x) => {}
            _ => return Some(format!("{ctx}[{i}]: {lo}..={hi} 範囲外")),
        }
    }
    None
}

fn check_vector_fill_json(v: &J) -> Option<String> {
    let Some(obj) = v.as_object() else {
        return Some("fill がオブジェクトではありません".into());
    };
    let Some(kind) = obj.get("kind").and_then(J::as_str) else {
        return Some("fill.kind が文字列ではありません".into());
    };
    let check_stops = |stops_v: &J| -> Option<String> {
        let Some(arr) = stops_v.as_array() else {
            return Some("fill.stops が配列ではありません".into());
        };
        if !(MIN_VECTOR_GRADIENT_STOPS..=MAX_VECTOR_GRADIENT_STOPS).contains(&arr.len()) {
            return Some("fill.stops 個数が 2..=32 範囲外".into());
        }
        let mut prev = -1.0f64;
        for (i, st) in arr.iter().enumerate() {
            let Some(so) = st.as_object() else {
                return Some(format!("fill.stops[{i}] がオブジェクトではありません"));
            };
            for k in so.keys() {
                if !matches!(k.as_str(), "offset" | "color") {
                    return Some(format!("fill.stops[{i}] に未知キー {k}"));
                }
            }
            let Some(off) = so.get("offset").and_then(json_f64_finite) else {
                return Some(format!("fill.stops[{i}].offset 不正"));
            };
            if !(0.0..=1.0).contains(&off) || off < prev {
                return Some(format!("fill.stops[{i}].offset 範囲外または非昇順"));
            }
            prev = off;
            let Some(col) = so.get("color") else {
                return Some(format!("fill.stops[{i}].color 欠落"));
            };
            if let Some(e) = check_rgba8(col, "fill.stops.color") {
                return Some(e);
            }
        }
        None
    };
    match kind {
        "none" => {
            for k in obj.keys() {
                if k != "kind" {
                    return Some(format!("fill(none) に未知キー {k}"));
                }
            }
            None
        }
        "solid" => {
            for k in obj.keys() {
                if !matches!(k.as_str(), "kind" | "color") {
                    return Some(format!("fill(solid) に未知キー {k}"));
                }
            }
            match obj.get("color") {
                Some(c) => check_rgba8(c, "fill.solid"),
                None => Some("fill(solid).color 欠落".into()),
            }
        }
        "linearGradient" => {
            for k in obj.keys() {
                if !matches!(k.as_str(), "kind" | "start" | "end" | "stops") {
                    return Some(format!("fill(linearGradient) に未知キー {k}"));
                }
            }
            let Some(s) = obj.get("start") else {
                return Some("fill.linearGradient.start 欠落".into());
            };
            let Some(e) = obj.get("end") else {
                return Some("fill.linearGradient.end 欠落".into());
            };
            let Some(st) = obj.get("stops") else {
                return Some("fill.linearGradient.stops 欠落".into());
            };
            check_pt2(s, -MAX_GRADIENT_COORD, MAX_GRADIENT_COORD, "fill.start")
                .or_else(|| check_pt2(e, -MAX_GRADIENT_COORD, MAX_GRADIENT_COORD, "fill.end"))
                .or_else(|| check_stops(st))
        }
        "radialGradient" => {
            for k in obj.keys() {
                if !matches!(k.as_str(), "kind" | "center" | "edge" | "stops") {
                    return Some(format!("fill(radialGradient) に未知キー {k}"));
                }
            }
            let Some(c) = obj.get("center") else {
                return Some("fill.radialGradient.center 欠落".into());
            };
            let Some(e) = obj.get("edge") else {
                return Some("fill.radialGradient.edge 欠落".into());
            };
            let Some(st) = obj.get("stops") else {
                return Some("fill.radialGradient.stops 欠落".into());
            };
            check_pt2(c, -MAX_GRADIENT_COORD, MAX_GRADIENT_COORD, "fill.center")
                .or_else(|| check_pt2(e, -MAX_GRADIENT_COORD, MAX_GRADIENT_COORD, "fill.edge"))
                .or_else(|| check_stops(st))
        }
        other => Some(format!("未知の fill.kind: {other}")),
    }
}

fn check_text_render_frozen(obj: &serde_json::Map<String, J>) -> Option<String> {
    const ALLOWED: &[&str] = &[
        "text",
        "faceIndex",
        "fallbackFaceIndices",
        "fontSize",
        "writingMode",
        "layout",
        "boxExtent",
        "align",
        "lineHeight",
        "letterSpacing",
        "underline",
        "strikethrough",
        "variations",
        "fill",
        "stroke",
        "scaleLevel",
    ];
    for k in obj.keys() {
        if !ALLOWED.contains(&k.as_str()) {
            return Some(format!("text.render に未知キー {k}"));
        }
    }
    if let Some(t) = obj.get("text") {
        let Some(s) = t.as_str() else {
            return Some("text が文字列ではありません".into());
        };
        if s.len() > MAX_TEXT_BYTES || s.chars().count() > MAX_TEXT_SCALARS {
            return Some("text がバイト数または文字数上限超過".into());
        }
    }
    if let Some(fi) = obj.get("faceIndex") {
        match json_u64_exact(fi) {
            Some(n) if n <= u64::from(MAX_FACE_INDEX) => {}
            _ => return Some("faceIndex 範囲外または非整数".into()),
        }
    }
    if let Some(ffi) = obj.get("fallbackFaceIndices") {
        let Some(arr) = ffi.as_array() else {
            return Some("fallbackFaceIndices が配列ではありません".into());
        };
        if arr.len() > MAX_FALLBACK_FONTS {
            return Some("fallbackFaceIndices 要素数超過".into());
        }
        for (i, x) in arr.iter().enumerate() {
            match json_u64_exact(x) {
                Some(n) if n <= u64::from(MAX_FACE_INDEX) => {}
                _ => return Some(format!("fallbackFaceIndices[{i}] 範囲外")),
            }
        }
    }
    if let Some(fs) = obj.get("fontSize") {
        match json_f64_finite(fs) {
            Some(x) if (1.0..=2000.0).contains(&x) => {}
            _ => return Some("fontSize 1..=2000 範囲外".into()),
        }
    }
    if let Some(wm) = obj.get("writingMode")
        && !matches!(wm.as_str(), Some("horizontal" | "vertical"))
    {
        return Some("writingMode 不正".into());
    }
    let is_box = match obj.get("layout") {
        None => false,
        Some(v) => match v.as_str() {
            Some("point") => false,
            Some("box") => true,
            _ => return Some("layout 不正".into()),
        },
    };
    match obj.get("boxExtent") {
        None | Some(J::Null) => {
            if is_box {
                return Some("layout=box なのに boxExtent 欠落".into());
            }
        }
        Some(v) => match json_f64_finite(v) {
            Some(x) if (1.0..=32_768.0).contains(&x) => {}
            _ => return Some("boxExtent 1..=32768 範囲外".into()),
        },
    }
    if let Some(al) = obj.get("align")
        && !matches!(al.as_str(), Some("start" | "center" | "end"))
    {
        return Some("align 不正".into());
    }
    if let Some(lh) = obj.get("lineHeight") {
        match json_f64_finite(lh) {
            Some(x) if (0.5..=4.0).contains(&x) => {}
            _ => return Some("lineHeight 0.5..=4.0 範囲外".into()),
        }
    }
    if let Some(ls) = obj.get("letterSpacing") {
        match json_f64_finite(ls) {
            Some(x) if (-500.0..=500.0).contains(&x) => {}
            _ => return Some("letterSpacing -500..=500 範囲外".into()),
        }
    }
    if let Some(u) = obj.get("underline")
        && !u.is_boolean()
    {
        return Some("underline が真偽値ではありません".into());
    }
    if let Some(s) = obj.get("strikethrough")
        && !s.is_boolean()
    {
        return Some("strikethrough が真偽値ではありません".into());
    }
    if let Some(vars) = obj.get("variations") {
        let Some(arr) = vars.as_array() else {
            return Some("variations が配列ではありません".into());
        };
        if arr.len() > MAX_VARIATIONS {
            return Some("variations 個数超過".into());
        }
        let mut seen: BTreeSet<[u8; 4]> = BTreeSet::new();
        for (i, item) in arr.iter().enumerate() {
            let Some(vo) = item.as_object() else {
                return Some(format!("variations[{i}] 非オブジェクト"));
            };
            for k in vo.keys() {
                if !matches!(k.as_str(), "tag" | "value") {
                    return Some(format!("variations[{i}] に未知キー {k}"));
                }
            }
            let Some(tag) = vo.get("tag").and_then(J::as_str) else {
                return Some(format!("variations[{i}].tag 欠落"));
            };
            let b = tag.as_bytes();
            if b.len() != 4 || !b.iter().all(|c| (0x20..=0x7E).contains(c)) {
                return Some(format!("variations[{i}].tag 4B ASCII 以外"));
            }
            if !seen.insert([b[0], b[1], b[2], b[3]]) {
                return Some(format!("variations[{i}].tag 重複"));
            }
            match vo.get("value").and_then(json_f64_finite) {
                Some(x) if (-1_000_000.0..=1_000_000.0).contains(&x) => {}
                _ => return Some(format!("variations[{i}].value 範囲外")),
            }
        }
    }
    if let Some(fill) = obj.get("fill")
        && let Some(e) = check_vector_fill_json(fill)
    {
        return Some(e);
    }
    if let Some(stroke) = obj.get("stroke")
        && !stroke.is_null()
    {
        let Some(so) = stroke.as_object() else {
            return Some("text.stroke 非オブジェクト".into());
        };
        for k in so.keys() {
            if !matches!(k.as_str(), "color" | "width" | "join") {
                return Some(format!("text.stroke に未知キー {k}"));
            }
        }
        match so.get("color") {
            Some(c) => {
                if let Some(e) = check_rgba8(c, "text.stroke") {
                    return Some(e);
                }
            }
            None => return Some("text.stroke.color 欠落".into()),
        }
        match so.get("width").and_then(json_f64_finite) {
            Some(w) if (0.0..=MAX_TEXT_STROKE_WIDTH).contains(&w) => {}
            _ => return Some("text.stroke.width 範囲外".into()),
        }
        if let Some(j) = so.get("join")
            && !matches!(j.as_str(), Some("miter" | "round" | "bevel"))
        {
            return Some("text.stroke.join 不正".into());
        }
    }
    if let Some(sl) = obj.get("scaleLevel") {
        match json_u64_exact(sl) {
            Some(n) if n <= u64::from(MAX_LEVEL) => {}
            _ => return Some("scaleLevel 0..=3 範囲外".into()),
        }
    }
    None
}

fn check_shape_render_frozen(obj: &serde_json::Map<String, J>) -> Option<String> {
    for k in obj.keys() {
        if !matches!(k.as_str(), "shape" | "fill" | "stroke" | "scaleLevel") {
            return Some(format!("shape.render に未知キー {k}"));
        }
    }
    if let Some(shape) = obj.get("shape") {
        let Some(so) = shape.as_object() else {
            return Some("shape 非オブジェクト".into());
        };
        let Some(kind) = so.get("kind").and_then(J::as_str) else {
            return Some("shape.kind 欠落".into());
        };
        let dim_ok = |key: &str| -> Option<String> {
            match so.get(key).and_then(json_f64_finite) {
                Some(v) if (MIN_SHAPE_DIM..=MAX_SHAPE_COORD).contains(&v) => None,
                _ => Some(format!("shape.{key} 1..=32768 範囲外")),
            }
        };
        let coord_ok = |key: &str| -> Option<String> {
            match so.get(key).and_then(json_f64_finite) {
                Some(v) if (-MAX_SHAPE_COORD..=MAX_SHAPE_COORD).contains(&v) => None,
                _ => Some(format!("shape.{key} -32768..=32768 範囲外")),
            }
        };
        match kind {
            "rect" | "ellipse" => {
                for k in so.keys() {
                    if !matches!(k.as_str(), "kind" | "width" | "height") {
                        return Some(format!("shape({kind}) に未知キー {k}"));
                    }
                }
                if let Some(e) = dim_ok("width").or_else(|| dim_ok("height")) {
                    return Some(e);
                }
            }
            "roundedRect" => {
                for k in so.keys() {
                    if !matches!(k.as_str(), "kind" | "width" | "height" | "radius") {
                        return Some(format!("shape(roundedRect) に未知キー {k}"));
                    }
                }
                if let Some(e) = dim_ok("width").or_else(|| dim_ok("height")) {
                    return Some(e);
                }
                match so.get("radius").and_then(json_f64_finite) {
                    Some(r) if (0.0..=MAX_SHAPE_COORD).contains(&r) => {}
                    _ => return Some("shape.radius 範囲外".into()),
                }
            }
            "polygon" => {
                for k in so.keys() {
                    if !matches!(
                        k.as_str(),
                        "kind" | "width" | "height" | "sides" | "rotationDeg"
                    ) {
                        return Some(format!("shape(polygon) に未知キー {k}"));
                    }
                }
                if let Some(e) = dim_ok("width").or_else(|| dim_ok("height")) {
                    return Some(e);
                }
                match so.get("sides").and_then(json_u64_exact) {
                    Some(n)
                        if (u64::from(MIN_POLY_SIDES)..=u64::from(MAX_POLY_SIDES)).contains(&n) => {
                    }
                    _ => return Some("shape.sides 3..=64 範囲外".into()),
                }
                if let Some(rot) = so.get("rotationDeg") {
                    match json_f64_finite(rot) {
                        Some(r) if (-MAX_ROTATION_DEG..=MAX_ROTATION_DEG).contains(&r) => {}
                        _ => return Some("shape.rotationDeg 範囲外".into()),
                    }
                }
            }
            "star" => {
                for k in so.keys() {
                    if !matches!(
                        k.as_str(),
                        "kind" | "width" | "height" | "points" | "innerRatio" | "rotationDeg"
                    ) {
                        return Some(format!("shape(star) に未知キー {k}"));
                    }
                }
                if let Some(e) = dim_ok("width").or_else(|| dim_ok("height")) {
                    return Some(e);
                }
                match so.get("points").and_then(json_u64_exact) {
                    Some(n)
                        if (u64::from(MIN_POLY_SIDES)..=u64::from(MAX_POLY_SIDES)).contains(&n) => {
                    }
                    _ => return Some("shape.points 3..=64 範囲外".into()),
                }
                match so.get("innerRatio").and_then(json_f64_finite) {
                    Some(r) if (MIN_STAR_RATIO..=MAX_STAR_RATIO).contains(&r) => {}
                    _ => return Some("shape.innerRatio 範囲外".into()),
                }
                if let Some(rot) = so.get("rotationDeg") {
                    match json_f64_finite(rot) {
                        Some(r) if (-MAX_ROTATION_DEG..=MAX_ROTATION_DEG).contains(&r) => {}
                        _ => return Some("shape.rotationDeg 範囲外".into()),
                    }
                }
            }
            "line" => {
                for k in so.keys() {
                    if !matches!(k.as_str(), "kind" | "x1" | "y1" | "x2" | "y2") {
                        return Some(format!("shape(line) に未知キー {k}"));
                    }
                }
                if let Some(e) = coord_ok("x1")
                    .or_else(|| coord_ok("y1"))
                    .or_else(|| coord_ok("x2"))
                    .or_else(|| coord_ok("y2"))
                {
                    return Some(e);
                }
            }
            "arrow" => {
                for k in so.keys() {
                    if !matches!(
                        k.as_str(),
                        "kind"
                            | "x1"
                            | "y1"
                            | "x2"
                            | "y2"
                            | "headLength"
                            | "headWidth"
                            | "startHead"
                            | "endHead"
                    ) {
                        return Some(format!("shape(arrow) に未知キー {k}"));
                    }
                }
                if let Some(e) = coord_ok("x1")
                    .or_else(|| coord_ok("y1"))
                    .or_else(|| coord_ok("x2"))
                    .or_else(|| coord_ok("y2"))
                {
                    return Some(e);
                }
                for key in ["headLength", "headWidth"] {
                    match so.get(key).and_then(json_f64_finite) {
                        Some(v) if (MIN_ARROW_HEAD..=MAX_ARROW_HEAD).contains(&v) => {}
                        _ => return Some(format!("shape.{key} 2..=500 範囲外")),
                    }
                }
                for key in ["startHead", "endHead"] {
                    if let Some(v) = so.get(key)
                        && !v.is_boolean()
                    {
                        return Some(format!("shape.{key} 非真偽値"));
                    }
                }
                // 鏃頂点の座標範囲（[-32768, 32768]）検査
                let shape_canon =
                    kura_engine::op::canonical_params(shape).unwrap_or_else(|_| shape.clone());
                if let Ok(sk) = serde_json::from_value::<ShapeKind>(shape_canon) {
                    let vp = shape_to_vector_path(&sk);
                    for sp in &vp.subpaths {
                        for n in &sp.nodes {
                            if !n.anchor[0].is_finite()
                                || !n.anchor[1].is_finite()
                                || !(-MAX_SHAPE_COORD..=MAX_SHAPE_COORD).contains(&n.anchor[0])
                                || !(-MAX_SHAPE_COORD..=MAX_SHAPE_COORD).contains(&n.anchor[1])
                            {
                                return Some("arrow 鏃頂点が許容座標範囲外".into());
                            }
                        }
                    }
                }
            }
            "path" => {
                for k in so.keys() {
                    if !matches!(k.as_str(), "kind" | "path") {
                        return Some(format!("shape(path) に未知キー {k}"));
                    }
                }
                let Some(po) = so.get("path").and_then(J::as_object) else {
                    return Some("shape.path 非オブジェクト".into());
                };
                for k in po.keys() {
                    if !matches!(k.as_str(), "subpaths" | "fillRule") {
                        return Some(format!("shape.path に未知キー {k}"));
                    }
                }
                if let Some(fr) = po.get("fillRule")
                    && !matches!(fr.as_str(), Some("nonZero" | "evenOdd"))
                {
                    return Some("shape.path.fillRule 不正".into());
                }
                let Some(sps) = po.get("subpaths").and_then(J::as_array) else {
                    return Some("shape.path.subpaths 欠落".into());
                };
                if sps.len() > MAX_VECTOR_SUBPATHS {
                    return Some("shape.path.subpaths 上限超過".into());
                }
                let mut total_nodes = 0usize;
                for (si, sp) in sps.iter().enumerate() {
                    let Some(spo) = sp.as_object() else {
                        return Some(format!("subpaths[{si}] 非オブジェクト"));
                    };
                    for k in spo.keys() {
                        if !matches!(k.as_str(), "closed" | "nodes") {
                            return Some(format!("subpaths[{si}] に未知キー {k}"));
                        }
                    }
                    if !spo.get("closed").is_some_and(J::is_boolean) {
                        return Some(format!("subpaths[{si}].closed 非真偽値"));
                    }
                    let Some(nodes) = spo.get("nodes").and_then(J::as_array) else {
                        return Some(format!("subpaths[{si}].nodes 欠落"));
                    };
                    total_nodes = total_nodes.saturating_add(nodes.len());
                    if total_nodes > MAX_VECTOR_NODES {
                        return Some("shape.path 合計ノード上限超過".into());
                    }
                    for (ni, nd) in nodes.iter().enumerate() {
                        let Some(no) = nd.as_object() else {
                            return Some(format!("subpaths[{si}].nodes[{ni}] 非オブジェクト"));
                        };
                        for k in no.keys() {
                            if !matches!(k.as_str(), "anchor" | "handleIn" | "handleOut") {
                                return Some(format!("subpaths[{si}].nodes[{ni}] に未知キー {k}"));
                            }
                        }
                        match no.get("anchor") {
                            Some(a) => {
                                if let Some(e) =
                                    check_pt2(a, -MAX_SHAPE_COORD, MAX_SHAPE_COORD, "anchor")
                                {
                                    return Some(e);
                                }
                            }
                            None => return Some("node.anchor 欠落".into()),
                        }
                        for hk in ["handleIn", "handleOut"] {
                            if let Some(hv) = no.get(hk)
                                && !hv.is_null()
                                && let Some(e) =
                                    check_pt2(hv, -MAX_SHAPE_COORD, MAX_SHAPE_COORD, hk)
                            {
                                return Some(e);
                            }
                        }
                    }
                }
            }
            other => return Some(format!("未知の shape.kind: {other}")),
        }
    }
    if let Some(fill) = obj.get("fill")
        && let Some(e) = check_vector_fill_json(fill)
    {
        return Some(e);
    }
    if let Some(stroke) = obj.get("stroke")
        && !stroke.is_null()
    {
        let Some(so) = stroke.as_object() else {
            return Some("shape.stroke 非オブジェクト".into());
        };
        const S_KEYS: &[&str] = &[
            "color",
            "width",
            "align",
            "cap",
            "join",
            "miterLimit",
            "dash",
            "dashOffset",
        ];
        for k in so.keys() {
            if !S_KEYS.contains(&k.as_str()) {
                return Some(format!("shape.stroke に未知キー {k}"));
            }
        }
        match so.get("color") {
            Some(c) => {
                if let Some(e) = check_rgba8(c, "shape.stroke") {
                    return Some(e);
                }
            }
            None => return Some("shape.stroke.color 欠落".into()),
        }
        match so.get("width").and_then(json_f64_finite) {
            Some(w) if (0.0..=SHAPE_MAX_STROKE_WIDTH).contains(&w) => {}
            _ => return Some("shape.stroke.width 範囲外".into()),
        }
        if let Some(a) = so.get("align")
            && !matches!(a.as_str(), Some("center" | "inside" | "outside"))
        {
            return Some("shape.stroke.align 不正".into());
        }
        if let Some(c) = so.get("cap")
            && !matches!(c.as_str(), Some("butt" | "round" | "square"))
        {
            return Some("shape.stroke.cap 不正".into());
        }
        if let Some(j) = so.get("join")
            && !matches!(j.as_str(), Some("miter" | "round" | "bevel"))
        {
            return Some("shape.stroke.join 不正".into());
        }
        if let Some(m) = so.get("miterLimit") {
            match json_f64_finite(m) {
                Some(x) if (MIN_MITER_LIMIT..=MAX_MITER_LIMIT).contains(&x) => {}
                _ => return Some("shape.stroke.miterLimit 範囲外".into()),
            }
        }
        if let Some(d) = so.get("dash") {
            let Some(arr) = d.as_array() else {
                return Some("shape.stroke.dash 非配列".into());
            };
            if arr.len() > MAX_DASH_LEN {
                return Some("shape.stroke.dash 要素数超過".into());
            }
            if !arr.is_empty() {
                let mut sum = 0.0f64;
                for (i, item) in arr.iter().enumerate() {
                    match json_f64_finite(item) {
                        Some(x) if (0.0..=MAX_DASH_ELEM).contains(&x) => sum += x,
                        _ => return Some(format!("shape.stroke.dash[{i}] 範囲外")),
                    }
                }
                if !sum.is_finite() || sum < MIN_DASH_SUM {
                    return Some("shape.stroke.dash 合計長不足".into());
                }
            }
        }
        if let Some(o) = so.get("dashOffset") {
            match json_f64_finite(o) {
                Some(x) if (-MAX_DASH_OFFSET..=MAX_DASH_OFFSET).contains(&x) => {}
                _ => return Some("shape.stroke.dashOffset 範囲外".into()),
            }
        }
    }
    if let Some(sl) = obj.get("scaleLevel") {
        match json_u64_exact(sl) {
            Some(n) if n <= u64::from(MAX_LEVEL) => {}
            _ => return Some("scaleLevel 0..=3 範囲外".into()),
        }
    }
    None
}

fn check_layer_effects_frozen(obj: &serde_json::Map<String, J>) -> Option<String> {
    for k in obj.keys() {
        if !matches!(
            k.as_str(),
            "stroke" | "dropShadow" | "outerGlow" | "innerGlow" | "previewPad"
        ) {
            return Some(format!("layer.effects に未知キー {k}"));
        }
    }
    let check_u64 =
        |m: &serde_json::Map<String, J>, key: &str, lo: u64, hi: u64| -> Option<String> {
            match m.get(key).and_then(json_u64_exact) {
                Some(v) if (lo..=hi).contains(&v) => None,
                _ => Some(format!("{key} {lo}..={hi} 整数範囲外")),
            }
        };
    let check_i64 =
        |m: &serde_json::Map<String, J>, key: &str, lo: i64, hi: i64| -> Option<String> {
            match m.get(key).and_then(json_i64_exact) {
                Some(v) if (lo..=hi).contains(&v) => None,
                _ => Some(format!("{key} {lo}..={hi} 整数範囲外")),
            }
        };
    if let Some(v) = obj.get("stroke")
        && !v.is_null()
    {
        let Some(m) = v.as_object() else {
            return Some("stroke 非オブジェクト".into());
        };
        for k in m.keys() {
            if !matches!(
                k.as_str(),
                "enabled" | "position" | "width" | "color" | "opacity"
            ) {
                return Some(format!("stroke に未知キー {k}"));
            }
        }
        if !m.get("enabled").is_some_and(J::is_boolean) {
            return Some("stroke.enabled 非真偽値".into());
        }
        if !matches!(
            m.get("position").and_then(J::as_str),
            Some("outside" | "center" | "inside")
        ) {
            return Some("stroke.position 不正".into());
        }
        if let Some(e) = check_u64(
            m,
            "width",
            u64::from(FX_MIN_STROKE_WIDTH),
            u64::from(FX_MAX_STROKE_WIDTH),
        )
        .or_else(|| check_u64(m, "opacity", 0, u64::from(MAX_EFFECT_OPACITY)))
        .or_else(|| match m.get("color") {
            Some(c) => check_rgba8(c, "stroke"),
            None => Some("stroke.color 欠落".into()),
        }) {
            return Some(e);
        }
    }
    if let Some(v) = obj.get("dropShadow")
        && !v.is_null()
    {
        let Some(m) = v.as_object() else {
            return Some("dropShadow 非オブジェクト".into());
        };
        for k in m.keys() {
            if !matches!(
                k.as_str(),
                "enabled" | "offsetX" | "offsetY" | "blur" | "spread" | "color" | "opacity"
            ) {
                return Some(format!("dropShadow に未知キー {k}"));
            }
        }
        if !m.get("enabled").is_some_and(J::is_boolean) {
            return Some("dropShadow.enabled 非真偽値".into());
        }
        if let Some(e) = check_i64(
            m,
            "offsetX",
            -i64::from(MAX_SHADOW_OFFSET),
            i64::from(MAX_SHADOW_OFFSET),
        )
        .or_else(|| {
            check_i64(
                m,
                "offsetY",
                -i64::from(MAX_SHADOW_OFFSET),
                i64::from(MAX_SHADOW_OFFSET),
            )
        })
        .or_else(|| check_u64(m, "blur", 0, u64::from(MAX_EFFECT_BLUR)))
        .or_else(|| check_u64(m, "spread", 0, u64::from(MAX_EFFECT_SPREAD)))
        .or_else(|| check_u64(m, "opacity", 0, u64::from(MAX_EFFECT_OPACITY)))
        .or_else(|| match m.get("color") {
            Some(c) => check_rgba8(c, "dropShadow"),
            None => Some("dropShadow.color 欠落".into()),
        }) {
            return Some(e);
        }
    }
    if let Some(v) = obj.get("outerGlow")
        && !v.is_null()
    {
        let Some(m) = v.as_object() else {
            return Some("outerGlow 非オブジェクト".into());
        };
        for k in m.keys() {
            if !matches!(
                k.as_str(),
                "enabled" | "blur" | "spread" | "color" | "opacity"
            ) {
                return Some(format!("outerGlow に未知キー {k}"));
            }
        }
        if !m.get("enabled").is_some_and(J::is_boolean) {
            return Some("outerGlow.enabled 非真偽値".into());
        }
        if let Some(e) = check_u64(m, "blur", 0, u64::from(MAX_EFFECT_BLUR))
            .or_else(|| check_u64(m, "spread", 0, u64::from(MAX_EFFECT_SPREAD)))
            .or_else(|| check_u64(m, "opacity", 0, u64::from(MAX_EFFECT_OPACITY)))
            .or_else(|| match m.get("color") {
                Some(c) => check_rgba8(c, "outerGlow"),
                None => Some("outerGlow.color 欠落".into()),
            })
        {
            return Some(e);
        }
    }
    if let Some(v) = obj.get("innerGlow")
        && !v.is_null()
    {
        let Some(m) = v.as_object() else {
            return Some("innerGlow 非オブジェクト".into());
        };
        for k in m.keys() {
            if !matches!(
                k.as_str(),
                "enabled" | "blur" | "choke" | "color" | "opacity"
            ) {
                return Some(format!("innerGlow に未知キー {k}"));
            }
        }
        if !m.get("enabled").is_some_and(J::is_boolean) {
            return Some("innerGlow.enabled 非真偽値".into());
        }
        if let Some(e) = check_u64(m, "blur", 0, u64::from(MAX_EFFECT_BLUR))
            .or_else(|| check_u64(m, "choke", 0, u64::from(MAX_EFFECT_SPREAD)))
            .or_else(|| check_u64(m, "opacity", 0, u64::from(MAX_EFFECT_OPACITY)))
            .or_else(|| match m.get("color") {
                Some(c) => check_rgba8(c, "innerGlow"),
                None => Some("innerGlow.color 欠落".into()),
            })
        {
            return Some(e);
        }
    }
    if let Some(v) = obj.get("previewPad")
        && !v.is_null()
    {
        let Some(arr) = v.as_array() else {
            return Some("previewPad 非配列".into());
        };
        if arr.len() != 4 {
            return Some("previewPad は 4 要素必要です".into());
        }
        for (i, x) in arr.iter().enumerate() {
            match json_u64_exact(x) {
                Some(n) if n <= u64::from(MAX_PREVIEW_PAD) => {}
                _ => return Some(format!("previewPad[{i}] 0..={MAX_PREVIEW_PAD} 範囲外")),
            }
        }
    }
    None
}

/// M25 3 操作（`text.render`・`shape.render`・`layer.effects`）の独立凍結範囲検査。
/// 範囲内なら `None`、凍結仕様違反なら理由を返す。
pub fn out_of_frozen_range(op: &str, params: &J) -> Option<String> {
    let Some(obj) = params.as_object() else {
        return Some("引数が JSON オブジェクトではありません".into());
    };
    match op {
        "text.render" => check_text_render_frozen(obj),
        "shape.render" => check_shape_render_frozen(obj),
        "layer.effects" => check_layer_effects_frozen(obj),
        other => Some(format!("未知の操作: {other}")),
    }
}

// ── テスト画像・グラフ構築補助 ────────────────────────────────────────────────

fn make_image(
    fmt: PixelFormat,
    w: u32,
    h: u32,
    pattern: u8,
    seed: u8,
    opaque_palette: bool,
) -> Result<Value, EngineError> {
    let pal = if fmt == PixelFormat::Indexed8 {
        let mut entries = [[0u8; 4]; 256];
        for (i, e) in entries.iter_mut().enumerate() {
            let a = if i == 0 && !opaque_palette {
                0
            } else if i % 4 == 1 {
                160
            } else {
                255
            };
            *e = [
                ((i * 19 + usize::from(seed)) & 0xFF) as u8,
                ((i * 37 + 11) & 0xFF) as u8,
                ((i * 53 + 29) & 0xFF) as u8,
                a,
            ];
        }
        Some(Palette {
            colors: entries.to_vec(),
        })
    } else {
        None
    };

    if pattern % 4 == 1 {
        let px = Raster::zeroed(w, h, fmt, pal)?;
        return Ok(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        })));
    }

    let bpp = fmt.bytes_per_pixel();
    let mut raw = vec![0u8; (w as usize) * (h as usize) * bpp];
    let mut rng = determinism::rng_stream(u64::from(seed), u64::from(pattern) + 2501);
    match pattern % 4 {
        0 => {
            for b in &mut raw {
                *b = (rng.next_u32() & 0xFF) as u8;
            }
        }
        2 => {
            // ソフト勾配＋孤立半透明ドット（EDT 2 層分離境界の検証）
            for y in 0..h {
                for x in 0..w {
                    let off = ((y * w + x) as usize) * bpp;
                    let cx = (x as i64 - (w as i64) / 2).abs();
                    let cy = (y as i64 - (h as i64) / 2).abs();
                    let d = cx.max(cy);
                    let r = (w.min(h) as i64 / 3).max(2);
                    let alpha8: u8 = if d <= r / 2 {
                        255
                    } else if d <= r {
                        let t = ((r - d) * 255 / (r - r / 2).max(1)).clamp(0, 255);
                        t as u8
                    } else if x == 1 && y == 1 {
                        // 孤立半透明ピクセル（a < 32768）
                        64
                    } else {
                        0
                    };
                    fill_pixel(fmt, &mut raw[off..off + bpp], 200, 120, 70, alpha8);
                }
            }
        }
        _ => {
            // 枠＋斜め境界線（AA 曲線・角の検証）
            for y in 0..h {
                for x in 0..w {
                    let off = ((y * w + x) as usize) * bpp;
                    let inside = x >= 2 && y >= 2 && x + 2 < w && y + 2 < h && x + y < w + h / 2;
                    let alpha8 = if inside {
                        if (x + y) % 5 == 0 { 180 } else { 255 }
                    } else {
                        0
                    };
                    fill_pixel(
                        fmt,
                        &mut raw[off..off + bpp],
                        ((x * 23) & 0xFF) as u8,
                        ((y * 41) & 0xFF) as u8,
                        180,
                        alpha8,
                    );
                }
            }
        }
    }
    let px = Raster::from_rows(w, h, fmt, pal, &raw)?;
    Ok(Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    })))
}

fn fill_pixel(fmt: PixelFormat, dst: &mut [u8], r: u8, g: u8, b: u8, a: u8) {
    match fmt {
        PixelFormat::Rgb8 => {
            dst[0] = r;
            dst[1] = g;
            dst[2] = b;
        }
        PixelFormat::Rgba8 => {
            dst[0] = r;
            dst[1] = g;
            dst[2] = b;
            dst[3] = a;
        }
        PixelFormat::Rgb16 => {
            dst[0..2].copy_from_slice(&(u16::from(r) * 257).to_le_bytes());
            dst[2..4].copy_from_slice(&(u16::from(g) * 257).to_le_bytes());
            dst[4..6].copy_from_slice(&(u16::from(b) * 257).to_le_bytes());
        }
        PixelFormat::Rgba16 => {
            dst[0..2].copy_from_slice(&(u16::from(r) * 257).to_le_bytes());
            dst[2..4].copy_from_slice(&(u16::from(g) * 257).to_le_bytes());
            dst[4..6].copy_from_slice(&(u16::from(b) * 257).to_le_bytes());
            dst[6..8].copy_from_slice(&(u16::from(a) * 257).to_le_bytes());
        }
        PixelFormat::Gray8 => dst[0] = r,
        PixelFormat::GrayA8 => {
            dst[0] = r;
            dst[1] = a;
        }
        PixelFormat::Gray16 => dst[0..2].copy_from_slice(&(u16::from(r) * 257).to_le_bytes()),
        PixelFormat::GrayA16 => {
            dst[0..2].copy_from_slice(&(u16::from(r) * 257).to_le_bytes());
            dst[2..4].copy_from_slice(&(u16::from(a) * 257).to_le_bytes());
        }
        PixelFormat::Indexed8 => {
            dst[0] = if a == 0 { 0 } else { (r.max(1)) & 0x7F };
        }
    }
}

fn multi_op_graph(op: &str, params: J, input_count: usize, enabled: bool) -> Graph {
    let inputs: Vec<InputSlot> = (0..input_count)
        .map(|i| InputSlot {
            id: InputId(i as u16),
            role: if i == 0 {
                InputRole::Primary
            } else {
                InputRole::Fixed {
                    hash: Digest([0x50 + i as u8; 32]),
                }
            },
            decode: DecodeOptions::default(),
        })
        .collect();
    let node_inputs: Vec<PortRef> = (0..input_count)
        .map(|i| PortRef::Input {
            id: InputId(i as u16),
        })
        .collect();
    Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs,
        nodes: vec![Node {
            id: NodeId(1),
            op: op.to_string(),
            v: 1,
            params,
            inputs: node_inputs,
            seed: 0,
            enabled,
            meta: None,
        }],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(1) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 2,
        working_color_space: None,
    }
}

fn build_fill_json(code: u8, body: &[u8]) -> J {
    let b = |i: usize| body.get(i).copied().unwrap_or(180);
    match code % 5 {
        0 => json!({ "kind": "none" }),
        1 => json!({ "kind": "solid", "color": [b(0), b(1), b(2), b(3).max(64)] }),
        2 => json!({
            "kind": "linearGradient",
            "start": [0.0, 0.0],
            "end": [1.0, 1.0],
            "stops": [
                { "offset": 0.0, "color": [b(0), 200, 80, 220] },
                { "offset": 1.0, "color": [80, b(1), 240, 220] }
            ]
        }),
        3 => json!({
            "kind": "radialGradient",
            "center": [0.5, 0.5],
            "edge": [1.0, 0.5],
            "stops": [
                { "offset": 0.0, "color": [255, b(0), 120, 255] },
                { "offset": 0.6, "color": [120, 220, b(1), 180] },
                { "offset": 1.0, "color": [40, 80, 200, 128] }
            ]
        }),
        _ => json!({
            // 非昇順ストップ（凍結範囲外：拒否テスト用）
            "kind": "linearGradient",
            "start": [0.0, 0.0],
            "end": [1.0, 1.0],
            "stops": [
                { "offset": 0.8, "color": [255, 0, 0, 255] },
                { "offset": 0.2, "color": [0, 0, 255, 255] }
            ]
        }),
    }
}

// ── 系統 1：text.render v1 ────────────────────────────────────────────────────

fn build_text_params(head: &M25ArgsHead, body: &[u8]) -> (J, Vec<FontPreset>) {
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let text = match head.aux0 % 8 {
        0 => "",
        1 => "日本語の組版。、」見本Kura!",
        2 => "「縦書き・組版（2026）」ーfi",
        3 => "Hello אבג ابت 日本語 123!",
        4 => "補助フォント ★αβγ♠ 混在テスト",
        5 => "SuperLongWordWithoutSpaces1234567890",
        6 => "   \n  \n",
        _ => "日本語\r\n見本\u{2000B}A",
    };
    let preset0 = match (head.aux0 >> 3) % 4 {
        0 => FontPreset::Standard,
        1 => FontPreset::Variable,
        2 => FontPreset::Ttc2Face,
        _ => FontPreset::Woff1,
    };
    let mut presets = vec![preset0];
    let mut fb_faces = Vec::new();
    if (head.aux0 & 0x20) != 0 {
        presets.push(FontPreset::FallbackExtra);
        fb_faces.push(0u32);
    }
    let face_index: u32 = if preset0 == FontPreset::Ttc2Face {
        u32::from(head.aux1 & 3) // 0/1 は有効、2/3 は face 超過拒否
    } else if (head.aux1 & 3) == 3 {
        MAX_FACE_INDEX + 1 // 凍結範囲外拒否
    } else {
        0
    };
    let writing_mode = if (head.aux1 & 4) == 0 {
        "horizontal"
    } else {
        "vertical"
    };
    let layout = if (head.aux1 & 8) == 0 { "point" } else { "box" };
    let align = match (head.aux1 >> 4) % 3 {
        0 => "start",
        1 => "center",
        _ => "end",
    };
    let font_size = match at(0) % 6 {
        0 => 0.0, // 範囲外拒否
        1 => 12.0,
        2 => 20.0,
        3 => 32.0,
        4 => 2001.0, // 範囲外拒否
        _ => 10.0 + f64::from(at(0) % 28),
    };
    let box_extent = if layout == "box" {
        match at(1) % 5 {
            0 => J::Null, // layout=box で欠落→拒否
            1 => json!(40.0),
            2 => json!(80.0),
            3 => json!(120.0),
            _ => json!(32.0 + f64::from(at(1) % 96)),
        }
    } else {
        J::Null
    };
    let letter_spacing = match at(2) % 5 {
        0 => -4.0,
        1 => 0.0,
        2 => 3.5,
        3 => 501.0, // 範囲外拒否
        _ => f64::from(at(2) as i8) / 8.0,
    };
    let variations = if (head.aux2 & 3) == 1 {
        json!([{ "tag": "wght", "value": 700.0 }])
    } else if (head.aux2 & 3) == 2 {
        // 重複タグ（範囲外拒否）
        json!([{ "tag": "wght", "value": 500.0 }, { "tag": "wght", "value": 700.0 }])
    } else {
        json!([])
    };
    let stroke = match (head.aux2 >> 2) % 4 {
        0 => J::Null,
        1 => json!({ "color": [16, 20, 32, 255], "width": 2.0, "join": "round" }),
        2 => json!({ "color": [220, 40, 40, 200], "width": 3.0, "join": "miter" }),
        _ => json!({ "color": [20, 20, 20, 255], "width": 2.5, "join": "bevel" }),
    };
    let scale_level = match (head.aux3) % 5 {
        4 => 4u8, // 範囲外拒否
        lv => lv,
    };
    let params = json!({
        "text": text,
        "faceIndex": face_index,
        "fallbackFaceIndices": fb_faces,
        "fontSize": font_size,
        "writingMode": writing_mode,
        "layout": layout,
        "boxExtent": box_extent,
        "align": align,
        "lineHeight": 1.25,
        "letterSpacing": letter_spacing,
        "underline": (head.aux2 & 0x20) != 0,
        "strikethrough": (head.aux2 & 0x40) != 0,
        "variations": variations,
        "fill": build_fill_json(head.aux3 >> 3, body),
        "stroke": stroke,
        "scaleLevel": scale_level,
    });
    (params, presets)
}

fn run_text_case(head: &M25ArgsHead, body: &[u8]) -> Result<M25Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let (params, presets) = if body.first() == Some(&b'{') {
        match serde_json::from_slice::<J>(body) {
            Ok(v) => (v, vec![FontPreset::Standard, FontPreset::FallbackExtra]),
            Err(_) => return Ok(M25Outcome::Refused),
        }
    } else {
        build_text_params(head, body)
    };
    let enabled = (head.flags & 1) == 0;
    let mut font_vals = Vec::with_capacity(presets.len());
    for &p in &presets {
        font_vals.push(generate_font_value(p)?);
    }
    let graph = multi_op_graph("text.render", params.clone(), font_vals.len(), enabled);
    let shapes: BTreeMap<InputId, _> = font_vals
        .iter()
        .enumerate()
        .map(|(i, v)| (InputId(i as u16), v.shape()))
        .collect();
    let plan = match engine.compile(&graph, &shapes) {
        Ok(p) => p,
        Err(_) => return Ok(M25Outcome::Refused),
    };
    if let Some(reason) = out_of_frozen_range("text.render", &params) {
        return Err(EngineError::Internal(format!(
            "text.render 凍結範囲外の引数が受理されました: {reason} (params={params})"
        )));
    }

    let inputs: BTreeMap<InputId, InputValue> = font_vals
        .iter()
        .enumerate()
        .map(|(i, v)| {
            (
                InputId(i as u16),
                InputValue {
                    value: v.clone(),
                    source: Digest([0x60 + i as u8; 32]),
                },
            )
        })
        .collect();
    let r1 = match engine.render(&plan, &inputs, &NoMonitor) {
        Ok(r) => r,
        Err(e) if is_refusable_error(&e) => return Ok(M25Outcome::Refused),
        Err(e) => return Err(e),
    };
    let d1 = r1.outputs[0].value.digest()?;
    let r2 = engine.render(&plan, &inputs, &NoMonitor)?;
    if d1 != r2.outputs[0].value.digest()? {
        return Err(EngineError::Internal(
            "text.render 再描画が非決定的です".into(),
        ));
    }
    let out_shape = plan.output_shapes()[0].1;
    if !out_shape.admits(&r1.outputs[0].value.shape()) {
        return Err(EngineError::Internal(format!(
            "text.render 出力形 {:?} が推論形 {:?} に収まりません",
            r1.outputs[0].value.shape(),
            out_shape
        )));
    }

    // キャッシュ経路 1 ビット一致
    let mut fp_inputs = BTreeMap::new();
    for (i, v) in font_vals.iter().enumerate() {
        fp_inputs.insert(
            InputId(i as u16),
            FingerprintedInput::new(v.clone(), Digest([0x60 + i as u8; 32]))?,
        );
    }
    let mut cache = NodeCache::new(16 << 20);
    let opts = RenderOptions {
        digests: true,
        focus: Some(NodeId(1)),
        verify_hits: true,
    };
    let rc1 = engine.render_cached(&plan, &fp_inputs, &mut cache, &opts, &NoMonitor)?;
    let rc2 = engine.render_cached(&plan, &fp_inputs, &mut cache, &opts, &NoMonitor)?;
    if rc1.outputs[0].digest != Some(d1) || rc2.outputs[0].digest != Some(d1) {
        return Err(EngineError::Internal(
            "text.render render_cached が render と一致しません".into(),
        ));
    }

    // text_layout_metrics 寸法一致確認（enabled 時）
    if enabled && let Value::Image(im) = &r1.outputs[0].value {
        let canon = kura_engine::op::canonical_params(&params)
            .map_err(|iss| EngineError::Internal(format!("text.render 引数正規化失敗: {iss:?}")))?;
        let parsed: TextRenderParams = serde_json::from_value(canon).map_err(|e| {
            EngineError::Internal(format!("text.render 受理済み引数の逆直列化失敗: {e}"))
        })?;
        let font_refs: Vec<&FontData> = font_vals
            .iter()
            .filter_map(|v| match v {
                Value::Font(f) => Some(f.as_ref()),
                _ => None,
            })
            .collect();
        let m = text_layout_metrics(&parsed, &font_refs, engine.limits())?;
        if m.width != im.px.width() || m.height != im.px.height() {
            return Err(EngineError::Internal(format!(
                "text_layout_metrics ({}×{}) != 実出力 ({}×{})",
                m.width,
                m.height,
                im.px.width(),
                im.px.height()
            )));
        }
    }

    // plan_level(1)/(2) 健全性
    for lv in [1u8, 2] {
        let lp = match engine.plan_level(&plan, lv) {
            Ok(lp) => lp,
            Err(e) if is_refusable_error(&e) => continue,
            Err(e) => return Err(e),
        };
        match engine.render(&lp.plan, &inputs, &NoMonitor) {
            Ok(lr) => {
                let lp_shape = lp.plan.output_shapes()[0].1;
                if !lp_shape.admits(&lr.outputs[0].value.shape()) {
                    return Err(EngineError::Internal(format!(
                        "text.render plan_level({lv}) 出力形が推論形外です"
                    )));
                }
            }
            Err(e) if is_refusable_error(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(M25Outcome::Passed)
}

// ── 系統 2：shape.render v1 ───────────────────────────────────────────────────

fn build_shape_params(head: &M25ArgsHead, body: &[u8]) -> J {
    let at = |i: usize| body.get(i).copied().unwrap_or(16);
    let sw = 8.0 + f64::from(at(0) % 56);
    let sh = 8.0 + f64::from(at(1) % 48);
    let shape = match head.aux0 % 10 {
        0 => json!({ "kind": "rect", "width": sw, "height": sh }),
        1 => {
            json!({ "kind": "roundedRect", "width": sw, "height": sh, "radius": f64::from(at(2) % 32) })
        }
        2 => json!({ "kind": "ellipse", "width": sw, "height": sh }),
        3 => json!({
            "kind": "polygon",
            "width": sw,
            "height": sh,
            "sides": 3 + u32::from(at(2) % 8),
            "rotationDeg": f64::from(at(3) as i8)
        }),
        4 => json!({
            "kind": "star",
            "width": sw,
            "height": sh,
            "points": 3 + u32::from(at(2) % 7),
            "innerRatio": 0.15 + f64::from(at(3) % 75) / 100.0,
            "rotationDeg": f64::from(at(4) as i8)
        }),
        5 => {
            if (head.aux1 & 1) != 0 {
                // 0 長さ退化線
                json!({ "kind": "line", "x1": 10.0, "y1": 10.0, "x2": 10.0, "y2": 10.0 })
            } else {
                json!({ "kind": "line", "x1": 2.0, "y1": 3.0, "x2": sw, "y2": sh })
            }
        }
        6 => {
            if (head.aux1 & 1) != 0 {
                // 短軸クランプ矢印
                json!({
                    "kind": "arrow",
                    "x1": 4.0, "y1": 4.0, "x2": 9.0, "y2": 7.0,
                    "headLength": 20.0, "headWidth": 16.0,
                    "startHead": true, "endHead": true
                })
            } else {
                json!({
                    "kind": "arrow",
                    "x1": 2.0, "y1": 6.0, "x2": sw, "y2": sh,
                    "headLength": 12.0, "headWidth": 10.0,
                    "startHead": (head.aux1 & 2) != 0,
                    "endHead": true
                })
            }
        }
        7 => {
            // 複合ベジェパス（閉＋閉抜き＋開＋退化開サブパス）
            let rule = if (head.aux1 & 1) == 0 {
                "nonZero"
            } else {
                "evenOdd"
            };
            json!({
                "kind": "path",
                "path": {
                    "fillRule": rule,
                    "subpaths": [
                        {
                            "closed": true,
                            "nodes": [
                                { "anchor": [2.0, 2.0], "handleOut": [10.0, -4.0] },
                                { "anchor": [sw, 4.0], "handleIn": [-8.0, 6.0], "handleOut": [4.0, 12.0] },
                                { "anchor": [sw * 0.8, sh], "handleIn": [6.0, -6.0] },
                                { "anchor": [4.0, sh * 0.9] }
                            ]
                        },
                        {
                            "closed": true,
                            "nodes": [
                                { "anchor": [sw * 0.3, sh * 0.3] },
                                { "anchor": [sw * 0.6, sh * 0.3] },
                                { "anchor": [sw * 0.45, sh * 0.65] }
                            ]
                        },
                        {
                            "closed": false,
                            "nodes": [
                                { "anchor": [3.0, sh * 0.5], "handleOut": [8.0, -6.0] },
                                { "anchor": [sw * 0.9, sh * 0.2], "handleIn": [-6.0, 8.0] }
                            ]
                        }
                    ]
                }
            })
        }
        8 => json!({ "kind": "rect", "width": 0.0, "height": 20.0 }), // 範囲外拒否
        _ => json!({ "kind": "polygon", "width": 20.0, "height": 20.0, "sides": 2 }), // 範囲外拒否
    };

    let align = match (head.aux2) % 3 {
        0 => "center",
        1 => "inside",
        _ => "outside",
    };
    let cap = match (head.aux2 >> 2) % 3 {
        0 => "butt",
        1 => "round",
        _ => "square",
    };
    let join = match (head.aux2 >> 4) % 3 {
        0 => "miter",
        1 => "round",
        _ => "bevel",
    };
    let dash = match (head.aux3) % 5 {
        0 => json!([]),
        1 => json!([6.0, 3.0]),
        2 => json!([5.0, 2.0, 3.0]), // 奇数長（2 倍複製）
        3 => json!([0.0, 0.0]),      // 合計長不足→拒否
        _ => json!([4.0, 4.0]),
    };
    let dash_offset = if (head.aux3 & 0x10) != 0 { -3.5 } else { 2.0 };
    let stroke = if (head.aux1 & 4) != 0 {
        J::Null
    } else {
        let width = if (head.aux3 & 0x20) != 0 {
            501.0 // 範囲外拒否
        } else {
            1.0 + f64::from(at(5) % 10)
        };
        json!({
            "color": [20, 30, 50, 220],
            "width": width,
            "align": align,
            "cap": cap,
            "join": join,
            "miterLimit": 4.0,
            "dash": dash,
            "dashOffset": dash_offset
        })
    };
    let scale_level = match (head.aux1 >> 3) % 5 {
        4 => 4u8, // 範囲外拒否
        lv => lv,
    };
    json!({
        "shape": shape,
        "fill": build_fill_json(head.aux3 >> 5, body),
        "stroke": stroke,
        "scaleLevel": scale_level,
    })
}

fn run_shape_case(head: &M25ArgsHead, body: &[u8]) -> Result<M25Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let params = if body.first() == Some(&b'{') {
        match serde_json::from_slice::<J>(body) {
            Ok(v) => v,
            Err(_) => return Ok(M25Outcome::Refused),
        }
    } else {
        build_shape_params(head, body)
    };
    let enabled = (head.flags & 1) == 0;
    let graph = multi_op_graph("shape.render", params.clone(), 0, enabled);
    let shapes = BTreeMap::new();
    let plan = match engine.compile(&graph, &shapes) {
        Ok(p) => p,
        Err(_) => return Ok(M25Outcome::Refused),
    };
    if let Some(reason) = out_of_frozen_range("shape.render", &params) {
        return Err(EngineError::Internal(format!(
            "shape.render 凍結範囲外の引数が受理されました: {reason} (params={params})"
        )));
    }

    let inputs = BTreeMap::new();
    let r1 = match engine.render(&plan, &inputs, &NoMonitor) {
        Ok(r) => r,
        Err(e) if is_refusable_error(&e) => return Ok(M25Outcome::Refused),
        Err(e) => return Err(e),
    };
    let d1 = r1.outputs[0].value.digest()?;
    let r2 = engine.render(&plan, &inputs, &NoMonitor)?;
    if d1 != r2.outputs[0].value.digest()? {
        return Err(EngineError::Internal(
            "shape.render 再描画が非決定的です".into(),
        ));
    }
    let out_shape = plan.output_shapes()[0].1;
    if r1.outputs[0].value.shape() != out_shape {
        return Err(EngineError::Internal(format!(
            "shape.render 出力形 {:?} != 推論形 {:?}",
            r1.outputs[0].value.shape(),
            out_shape
        )));
    }

    // キャッシュ経路 1 ビット一致
    let fp_inputs = BTreeMap::new();
    let mut cache = NodeCache::new(16 << 20);
    let opts = RenderOptions {
        digests: true,
        focus: Some(NodeId(1)),
        verify_hits: true,
    };
    let rc1 = engine.render_cached(&plan, &fp_inputs, &mut cache, &opts, &NoMonitor)?;
    let rc2 = engine.render_cached(&plan, &fp_inputs, &mut cache, &opts, &NoMonitor)?;
    if rc1.outputs[0].digest != Some(d1) || rc2.outputs[0].digest != Some(d1) {
        return Err(EngineError::Internal(
            "shape.render render_cached が render と一致しません".into(),
        ));
    }

    // shape_bounds 一致＆shape_to_vector_path 変換前後 1 ビット完全一致不変条件
    if enabled {
        let canon = kura_engine::op::canonical_params(&params).map_err(|iss| {
            EngineError::Internal(format!("shape.render 引数正規化失敗: {iss:?}"))
        })?;
        let parsed: ShapeRenderParams = serde_json::from_value(canon).map_err(|e| {
            EngineError::Internal(format!("shape.render 受理済み引数の逆直列化失敗: {e}"))
        })?;
        let bounds = shape_bounds(&parsed)?;
        if let Value::Image(im) = &r1.outputs[0].value
            && (bounds.width != im.px.width() || bounds.height != im.px.height())
        {
            return Err(EngineError::Internal(format!(
                "shape_bounds ({}×{}) != 実出力 ({}×{})",
                bounds.width,
                bounds.height,
                im.px.width(),
                im.px.height()
            )));
        }
        if !matches!(parsed.shape, ShapeKind::Path { .. }) {
            let mut converted = parsed.clone();
            converted.shape = ShapeKind::Path {
                path: shape_to_vector_path(&parsed.shape),
            };
            let conv_bounds = shape_bounds(&converted)?;
            if conv_bounds != bounds {
                return Err(EngineError::Internal(format!(
                    "shape_to_vector_path 変換前後で shape_bounds 不一致: {bounds:?} != {conv_bounds:?}"
                )));
            }
            let conv_json = serde_json::to_value(&converted).map_err(|e| {
                EngineError::Internal(format!("converted shape の JSON 化に失敗: {e}"))
            })?;
            let conv_graph = multi_op_graph("shape.render", conv_json, 0, true);
            let conv_plan = engine.compile(&conv_graph, &shapes).map_err(|e| {
                EngineError::Internal(format!(
                    "shape_to_vector_path 変換後グラフのコンパイル失敗: {e:?}"
                ))
            })?;
            let conv_r = engine.render(&conv_plan, &inputs, &NoMonitor)?;
            let conv_d = conv_r.outputs[0].value.digest()?;
            if conv_d != d1 {
                return Err(EngineError::Internal(format!(
                    "shape_to_vector_path 変換前後で 1 ビット不一致: {parsed:?}"
                )));
            }
        }
    }

    // plan_level(1)/(2) 健全性
    for lv in [1u8, 2] {
        let lp = match engine.plan_level(&plan, lv) {
            Ok(lp) => lp,
            Err(e) if is_refusable_error(&e) => continue,
            Err(e) => return Err(e),
        };
        match engine.render(&lp.plan, &inputs, &NoMonitor) {
            Ok(lr) => {
                if lr.outputs[0].value.shape() != lp.plan.output_shapes()[0].1 {
                    return Err(EngineError::Internal(format!(
                        "shape.render plan_level({lv}) 出力形が推論形と一致しません"
                    )));
                }
            }
            Err(e) if is_refusable_error(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(M25Outcome::Passed)
}

// ── 系統 3：layer.effects v1 ──────────────────────────────────────────────────

fn build_effects_params(head: &M25ArgsHead, body: &[u8]) -> J {
    let at = |i: usize| body.get(i).copied().unwrap_or(4);
    let mask = head.aux0;
    let stroke = if (mask & 1) == 0 {
        J::Null
    } else {
        let pos = match (head.aux1) % 3 {
            0 => "outside",
            1 => "center",
            _ => "inside",
        };
        let w = if (head.aux3 & 1) != 0 {
            0u64 // 範囲外拒否（最小 1）
        } else {
            1 + u64::from(at(0) % 10)
        };
        json!({
            "enabled": (mask & 0x10) == 0,
            "position": pos,
            "width": w,
            "color": [at(1), 220, 60, 255],
            "opacity": u64::from(at(2) % 101),
        })
    };
    let drop_shadow = if (mask & 2) == 0 {
        J::Null
    } else {
        let ox = if (head.aux3 & 2) != 0 {
            i64::from(MAX_SHADOW_OFFSET) + 1 // 範囲外拒否
        } else {
            i64::from((at(3) % 21) as i32 - 10)
        };
        let oy = i64::from((at(4) % 21) as i32 - 10);
        json!({
            "enabled": (mask & 0x20) == 0,
            "offsetX": ox,
            "offsetY": oy,
            "blur": u64::from(at(5) % 8),
            "spread": u64::from(at(6) % 5),
            "color": [12, 18, 30, 255],
            "opacity": u64::from(10 + at(7) % 91),
        })
    };
    let outer_glow = if (mask & 4) == 0 {
        J::Null
    } else {
        let blur = if (head.aux3 & 4) != 0 {
            u64::from(MAX_EFFECT_BLUR) + 1 // 範囲外拒否
        } else {
            u64::from(at(8) % 8)
        };
        json!({
            "enabled": (mask & 0x40) == 0,
            "blur": blur,
            "spread": u64::from(at(9) % 4),
            "color": [72, 196, 255, 255],
            "opacity": u64::from(10 + at(10) % 91),
        })
    };
    let inner_glow = if (mask & 8) == 0 {
        J::Null
    } else {
        let opacity = if (head.aux3 & 8) != 0 {
            u64::from(MAX_EFFECT_OPACITY) + 1 // 範囲外拒否
        } else {
            u64::from(10 + at(11) % 91)
        };
        json!({
            "enabled": (mask & 0x80) == 0,
            "blur": u64::from(at(12) % 8),
            "choke": u64::from(at(13) % 4),
            "color": [255, 236, 128, 255],
            "opacity": opacity,
        })
    };
    let preview_pad = match (head.aux2) % 4 {
        0 => J::Null,
        1 => json!([2, 3, 2, 4]),
        2 => json!([0, 0, 0, 0]),
        _ => json!([MAX_PREVIEW_PAD + 1, 0, 0, 0]), // 範囲外拒否
    };
    json!({
        "stroke": stroke,
        "dropShadow": drop_shadow,
        "outerGlow": outer_glow,
        "innerGlow": inner_glow,
        "previewPad": preview_pad,
    })
}

fn verify_area_e18(
    engine: &Engine,
    plan: &kura_engine::render::Plan,
    fp_inputs: &BTreeMap<InputId, FingerprintedInput>,
    full_im: &Image,
    region: u8,
    expect_zero_fallbacks: bool,
    ctx: &str,
) -> Result<(), EngineError> {
    let ow = full_im.px.width();
    let oh = full_im.px.height();
    let rx = if ow > 256 && (region & 1) == 0 {
        248u32.min(ow.saturating_sub(1))
    } else {
        u32::from(region) % ow.max(1)
    };
    let ry = if oh > 256 && (region & 2) == 0 {
        248u32.min(oh.saturating_sub(1))
    } else {
        u32::from(region / 3) % oh.max(1)
    };
    let rw = (ow - rx).min(1 + u32::from(region % 24));
    let rh = (oh - ry).min(1 + u32::from((region / 5) % 24));
    let rect = IRect::new(i64::from(rx), i64::from(ry), rw, rh);
    let req = AreaRequest {
        output: OutputId(0),
        area: Area::rect(0, rect),
    };
    let mut area_cache = NodeCache::new(32 << 20);
    let ra = engine.render_area(plan, fp_inputs, &mut area_cache, &req, None, &NoMonitor)?;
    if expect_zero_fallbacks && ra.stats.fallbacks != 0 {
        return Err(EngineError::Internal(format!(
            "{ctx}: REGION = true 操作なのに render_area で fallbacks={} が発生しました",
            ra.stats.fallbacks
        )));
    }
    let bpp = full_im.px.format().bytes_per_pixel();
    let mut full_buf = vec![0u8; rw as usize * rh as usize * bpp];
    let mut area_buf = vec![0u8; rw as usize * rh as usize * bpp];
    full_im.px.read_rect(rect, &mut full_buf)?;
    ra.value.read_rect(0, rect, &mut area_buf)?;
    if full_buf != area_buf {
        return Err(EngineError::Internal(format!(
            "{ctx}: render_area({rect:?}) と全量 render の切り出し画素が一致しません"
        )));
    }
    Ok(())
}

fn run_effects_case(head: &M25ArgsHead, body: &[u8]) -> Result<M25Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let fmt = head.pixel_format();
    let (w, h) = head.dims();
    let opaque_pal = (head.flags & 2) != 0;
    let val = make_image(fmt, w, h, head.pattern, head.seed, opaque_pal)?;
    let params = if body.first() == Some(&b'{') {
        match serde_json::from_slice::<J>(body) {
            Ok(v) => v,
            Err(_) => return Ok(M25Outcome::Refused),
        }
    } else {
        build_effects_params(head, body)
    };
    let enabled = (head.flags & 1) == 0;
    let graph = multi_op_graph("layer.effects", params.clone(), 1, enabled);
    let shapes = BTreeMap::from([(InputId(0), val.shape())]);
    let plan = match engine.compile(&graph, &shapes) {
        Ok(p) => p,
        Err(_) => return Ok(M25Outcome::Refused),
    };
    if let Some(reason) = out_of_frozen_range("layer.effects", &params) {
        return Err(EngineError::Internal(format!(
            "layer.effects 凍結範囲外の引数が受理されました: {reason} (params={params})"
        )));
    }

    let src = Digest([head.seed; 32]);
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: val.clone(),
            source: src,
        },
    )]);
    let r1 = match engine.render(&plan, &inputs, &NoMonitor) {
        Ok(r) => r,
        Err(e) if is_refusable_error(&e) => return Ok(M25Outcome::Refused),
        Err(e) => return Err(e),
    };
    let d1 = r1.outputs[0].value.digest()?;
    let r2 = engine.render(&plan, &inputs, &NoMonitor)?;
    if d1 != r2.outputs[0].value.digest()? {
        return Err(EngineError::Internal(
            "layer.effects 再描画が非決定的です".into(),
        ));
    }
    let out_shape = plan.output_shapes()[0].1;
    if r1.outputs[0].value.shape() != out_shape {
        return Err(EngineError::Internal(format!(
            "layer.effects 出力形 {:?} != 推論形 {:?}",
            r1.outputs[0].value.shape(),
            out_shape
        )));
    }

    let fp_inputs = BTreeMap::from([(InputId(0), FingerprintedInput::new(val, src)?)]);
    let mut cache = NodeCache::new(32 << 20);
    let opts = RenderOptions {
        digests: true,
        focus: Some(NodeId(1)),
        verify_hits: true,
    };
    let rc1 = engine.render_cached(&plan, &fp_inputs, &mut cache, &opts, &NoMonitor)?;
    let rc2 = engine.render_cached(&plan, &fp_inputs, &mut cache, &opts, &NoMonitor)?;
    if rc1.outputs[0].digest != Some(d1) || rc2.outputs[0].digest != Some(d1) {
        return Err(EngineError::Internal(
            "layer.effects render_cached が render と一致しません".into(),
        ));
    }

    // E18 範囲描画（260×260 4 タイル交点跨ぎ＋fallbacks == 0）
    if let Value::Image(full_im) = &r1.outputs[0].value {
        verify_area_e18(
            &engine,
            &plan,
            &fp_inputs,
            full_im,
            head.region,
            true,
            "layer.effects",
        )?;

        // 260×260 かつ非 Indexed8 では上流 adjust.exposure を挟んで実穴あきタイル上で Reach::Effects を検証する
        if enabled && (head.flags & 0x04) != 0 && fmt != PixelFormat::Indexed8 {
            let mut g_chain = Graph::new_single();
            let exp_id = g_chain.push_linear("adjust.exposure", 1, json!({ "ev": 0.25 }), 0)?;
            let fx_id = NodeId(g_chain.next_id);
            g_chain.next_id += 1;
            g_chain.nodes.push(Node {
                id: fx_id,
                op: "layer.effects".into(),
                v: 1,
                params: params.clone(),
                inputs: vec![PortRef::Node { id: exp_id }],
                seed: 0,
                enabled: true,
                meta: None,
            });
            g_chain.outputs[0].from = PortRef::Node { id: fx_id };
            if let Ok(cp) = engine.compile(&g_chain, &shapes) {
                match engine.render(&cp, &inputs, &NoMonitor) {
                    Ok(cf) => {
                        if let Value::Image(cim) = &cf.outputs[0].value {
                            verify_area_e18(
                                &engine,
                                &cp,
                                &fp_inputs,
                                cim,
                                head.region,
                                true,
                                "exposure->layer.effects",
                            )?;
                        }
                    }
                    Err(e) if is_refusable_error(&e) => {}
                    Err(e) => return Err(e),
                }
            }
        }
    }

    // plan_level(1)/(2) 健全性
    for lv in [1u8, 2] {
        let lp = match engine.plan_level(&plan, lv) {
            Ok(lp) => lp,
            Err(e) if is_refusable_error(&e) => continue,
            Err(e) => return Err(e),
        };
        match engine.render(&lp.plan, &inputs, &NoMonitor) {
            Ok(lr) => {
                if lr.outputs[0].value.shape() != lp.plan.output_shapes()[0].1 {
                    return Err(EngineError::Internal(format!(
                        "layer.effects plan_level({lv}) 出力形が推論形と一致しません"
                    )));
                }
            }
            Err(e) if is_refusable_error(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(M25Outcome::Passed)
}

// ── 系統 4：text.render / shape.render → layer.effects 連結チェーン ─────────────────

fn run_chain_case(head: &M25ArgsHead, body: &[u8]) -> Result<M25Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let fx_params = if body.first() == Some(&b'{') {
        match serde_json::from_slice::<J>(body) {
            Ok(v) => v,
            Err(_) => return Ok(M25Outcome::Refused),
        }
    } else {
        // 連結チェーンでは少なくとも 1 効果を有効にしやすい構成を既定に、無効や範囲外も踏む
        let mut h = *head;
        if h.aux0 == 0 {
            h.aux0 = 0x07;
        }
        build_effects_params(&h, body)
    };
    let use_shape = (head.aux0 & 1) != 0 && body.first() != Some(&b'{');
    let fx_enabled = (head.flags & 1) == 0;

    let mut g = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: Vec::new(),
        nodes: Vec::new(),
        outputs: vec![
            OutputSpec {
                id: OutputId(0),
                from: PortRef::Node { id: NodeId(2) },
                format: FormatChoice::Keep,
                quantize: None,
                expand: Expand::One,
            },
            OutputSpec {
                id: OutputId(1),
                from: PortRef::Node { id: NodeId(1) },
                format: FormatChoice::Keep,
                quantize: None,
                expand: Expand::One,
            },
        ],
        next_id: 3,
        working_color_space: None,
    };

    let mut shapes = BTreeMap::new();
    let mut inputs = BTreeMap::new();
    let mut fp_inputs = BTreeMap::new();

    if use_shape {
        let sp = json!({
            "shape": { "kind": "star", "width": 44.0, "height": 44.0, "points": 5, "innerRatio": 0.45 },
            "fill": { "kind": "solid", "color": [240, 180, 60, 230] },
            "stroke": { "color": [20, 24, 36, 255], "width": 2.0, "align": "outside" }
        });
        g.nodes.push(Node {
            id: NodeId(1),
            op: "shape.render".into(),
            v: 1,
            params: sp,
            inputs: vec![],
            seed: 1,
            enabled: true,
            meta: None,
        });
    } else {
        let font = generate_font_value(FontPreset::Standard)?;
        let f_hash = Digest([0x71; 32]);
        g.inputs.push(InputSlot {
            id: InputId(0),
            role: InputRole::Primary,
            decode: DecodeOptions::default(),
        });
        shapes.insert(InputId(0), font.shape());
        inputs.insert(
            InputId(0),
            InputValue {
                value: font.clone(),
                source: f_hash,
            },
        );
        fp_inputs.insert(InputId(0), FingerprintedInput::new(font, f_hash)?);
        let text = if (head.aux1 & 1) != 0 {
            "「縦」A1"
        } else {
            "日本語 A1"
        };
        g.nodes.push(Node {
            id: NodeId(1),
            op: "text.render".into(),
            v: 1,
            params: json!({
                "text": text,
                "fontSize": 18.0,
                "writingMode": if (head.aux1 & 1) != 0 { "vertical" } else { "horizontal" },
                "layout": "point",
                "fill": { "kind": "solid", "color": [250, 240, 220, 255] }
            }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        });
    }

    g.nodes.push(Node {
        id: NodeId(2),
        op: "layer.effects".into(),
        v: 1,
        params: fx_params.clone(),
        inputs: vec![PortRef::Node { id: NodeId(1) }],
        seed: 2,
        enabled: fx_enabled,
        meta: None,
    });

    let plan = match engine.compile(&g, &shapes) {
        Ok(p) => p,
        Err(_) => return Ok(M25Outcome::Refused),
    };
    if let Some(reason) = out_of_frozen_range("layer.effects", &fx_params) {
        return Err(EngineError::Internal(format!(
            "chain layer.effects 凍結範囲外の引数が受理されました: {reason} (params={fx_params})"
        )));
    }

    // shape.render（Dim::Exact）→ layer.effects は計画時に SpaceMap::Affine 確定、
    // text.render（Dim::AtMost）→ layer.effects は推論上界＋実行時寸法 exact 加算＆SpaceMap 確定を検証する
    let expected_pad = if fx_enabled {
        let canon = kura_engine::op::canonical_params(&fx_params).map_err(|iss| {
            EngineError::Internal(format!("chain layer.effects 引数正規化失敗: {iss:?}"))
        })?;
        let parsed: LayerEffectsParams = serde_json::from_value(canon).map_err(|e| {
            EngineError::Internal(format!(
                "chain layer.effects 受理済み引数の逆直列化失敗: {e}"
            ))
        })?;
        effective_pad(&parsed)
    } else {
        [0, 0, 0, 0]
    };
    let [pad_l, pad_t, pad_r, pad_b] = expected_pad;
    if use_shape
        && fx_enabled
        && (pad_l > 0 || pad_t > 0 || pad_r > 0 || pad_b > 0)
        && let Some((space, _)) = plan.node_maps(NodeId(2))
    {
        match space {
            SpaceMap::Affine { m: aff, out: _ } => {
                let want = IntAffine::translate(i64::from(pad_l), i64::from(pad_t));
                if aff != want {
                    return Err(EngineError::Internal(format!(
                        "shape->effects SpaceMap 平行移動 {aff:?} != {want:?}"
                    )));
                }
            }
            other => {
                return Err(EngineError::Internal(format!(
                    "shape->effects SpaceMap が Affine ではありません: {other:?}"
                )));
            }
        }
    }

    let r1 = match engine.render(&plan, &inputs, &NoMonitor) {
        Ok(r) => r,
        Err(e) if is_refusable_error(&e) => return Ok(M25Outcome::Refused),
        Err(e) => return Err(e),
    };
    let d1 = r1.outputs[0].value.digest()?;
    let out_shape = plan.output_shapes()[0].1;
    if !out_shape.admits(&r1.outputs[0].value.shape()) {
        return Err(EngineError::Internal(format!(
            "chain 出力形 {:?} が推論形 {:?} に収まりません",
            r1.outputs[0].value.shape(),
            out_shape
        )));
    }
    if let (Value::Image(fx_im), Value::Image(src_im)) =
        (&r1.outputs[0].value, &r1.outputs[1].value)
    {
        if fx_im.px.width() != src_im.px.width() + pad_l + pad_r
            || fx_im.px.height() != src_im.px.height() + pad_t + pad_b
        {
            return Err(EngineError::Internal(format!(
                "chain 実行時寸法 ({}×{}) != 上流 ({}×{}) + pad {expected_pad:?}",
                fx_im.px.width(),
                fx_im.px.height(),
                src_im.px.width(),
                src_im.px.height()
            )));
        }
        // Dim::AtMost / Dim::Exact いずれの連結チェーンでも layer.effects 出力の render_area が 1 ビット一致すること
        verify_area_e18(
            &engine,
            &plan,
            &fp_inputs,
            fx_im,
            head.region,
            false,
            "chain",
        )?;
    }

    let mut cache = NodeCache::new(32 << 20);
    let rc = engine.render_cached(
        &plan,
        &fp_inputs,
        &mut cache,
        &RenderOptions {
            digests: true,
            focus: Some(NodeId(2)),
            verify_hits: true,
        },
        &NoMonitor,
    )?;
    if rc.outputs[0].digest != Some(d1) {
        return Err(EngineError::Internal(
            "chain render_cached が render と一致しません".into(),
        ));
    }

    // plan_level(1)/(2) 健全性
    for lv in [1u8, 2] {
        let lp = match engine.plan_level(&plan, lv) {
            Ok(lp) => lp,
            Err(e) if is_refusable_error(&e) => continue,
            Err(e) => return Err(e),
        };
        match engine.render(&lp.plan, &inputs, &NoMonitor) {
            Ok(lr) => {
                let lp_shape = lp.plan.output_shapes()[0].1;
                if !lp_shape.admits(&lr.outputs[0].value.shape()) {
                    return Err(EngineError::Internal(format!(
                        "chain plan_level({lv}) 出力形が推論形外です"
                    )));
                }
            }
            Err(e) if is_refusable_error(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(M25Outcome::Passed)
}

/// 1 入力を系統へ振り分けて検証する。
pub fn m25_args_case(input: &[u8]) -> Result<M25Outcome, EngineError> {
    let head = M25ArgsHead::read(input);
    let body = if input.len() > M25_ARGS_HEADER {
        &input[M25_ARGS_HEADER..]
    } else {
        &[]
    };
    match head.case() {
        M25Case::TextRender => run_text_case(&head, body),
        M25Case::ShapeRender => run_shape_case(&head, body),
        M25Case::LayerEffects => run_effects_case(&head, body),
        M25Case::TextEffectsChain => run_chain_case(&head, body),
    }
}

/// cargo-fuzz・`fuzz_smoke` 共通入口。
pub fn fuzz_m25_args(input: &[u8]) -> Result<(), String> {
    m25_args_case(input).map(|_| ()).map_err(|e| e.to_string())
}

/// 全 4 系統の `Passed` / `Refused`・生 JSON・260×260 複数タイルを網羅する初期シード集。
pub fn m25_args_seeds() -> Result<Vec<Vec<u8>>, EngineError> {
    let mut seeds = Vec::new();
    let pack = |head: M25ArgsHead, body: &[u8]| -> Vec<u8> {
        let mut out = head.bytes().to_vec();
        out.extend_from_slice(body);
        out
    };

    // 1. text.render：横／縦・点／ボックス・BiDi・可変軸・補助フォント・TTC・WOFF1・空文字・拒否・生 JSON
    for k in 0..8u8 {
        seeds.push(pack(
            M25ArgsHead {
                case: M25Case::TextRender.code(),
                aux0: k | ((k % 4) << 3) | if k % 2 == 0 { 0x20 } else { 0 },
                aux1: (k & 1) | ((k % 2) << 2) | ((k % 2) << 3) | ((k % 3) << 4),
                aux2: (if k % 3 == 0 { 1 } else { 0 }) | ((k % 4) << 2) | 0x20,
                aux3: (k % 4) | ((k % 4) << 3),
                ..M25ArgsHead::default()
            },
            &[2, 2, 1],
        ));
    }
    // text.render 拒否種（fontSize=0, layout=box で boxExtent 欠落, 重複 variation）
    seeds.push(pack(
        M25ArgsHead {
            case: M25Case::TextRender.code(),
            aux0: 1,
            aux1: 8,
            ..M25ArgsHead::default()
        },
        &[0, 0, 1],
    ));
    seeds.push(pack(
        M25ArgsHead {
            case: M25Case::TextRender.code(),
            ..M25ArgsHead::default()
        },
        r#"{"text":"日本語 Kura","fontSize":20.0,"writingMode":"horizontal","layout":"box","boxExtent":96.0,"fill":{"kind":"solid","color":[255,240,200,255]}}"#.as_bytes(),
    ));

    // 2. shape.render：全 7 プリミティブ＋複合ベジェパス＋0 長さ＋3 配置＋破線＋拒否＋生 JSON
    for k in 0..8u8 {
        seeds.push(pack(
            M25ArgsHead {
                case: M25Case::ShapeRender.code(),
                aux0: k,
                aux1: k % 3,
                aux2: (k % 3) | ((k % 3) << 2) | ((k % 3) << 4),
                aux3: (k % 3) | ((k % 4) << 5),
                ..M25ArgsHead::default()
            },
            &[24, 20, 6, 12, 5, 3],
        ));
    }
    // shape.render 拒否種（width=0 / sides=2 / dash sum=0）
    seeds.push(pack(
        M25ArgsHead {
            case: M25Case::ShapeRender.code(),
            aux0: 8,
            ..M25ArgsHead::default()
        },
        &[16, 16],
    ));
    seeds.push(pack(
        M25ArgsHead {
            case: M25Case::ShapeRender.code(),
            ..M25ArgsHead::default()
        },
        br#"{"shape":{"kind":"roundedRect","width":40.0,"height":30.0,"radius":6.0},"fill":{"kind":"solid","color":[240,180,60,255]},"stroke":{"color":[20,24,36,255],"width":3.0,"align":"outside"}}"#,
    ));

    // 3. layer.effects：全 9 形式・4 効果・Tile::Zero・260×260 複数タイル・previewPad・拒否・生 JSON
    for fmt in 0..9u8 {
        seeds.push(pack(
            M25ArgsHead {
                case: M25Case::LayerEffects.code(),
                fmt,
                w: 16,
                h: 14,
                pattern: fmt % 4,
                seed: 10 + fmt,
                flags: if fmt == 8 { 2 } else { 0 },
                aux0: 0x0F,
                aux1: fmt % 3,
                aux2: fmt % 3,
                aux3: 0,
                ..M25ArgsHead::default()
            },
            &[3, 200, 90, 14, 15, 3, 1, 70, 3, 1, 60, 60, 3, 1],
        ));
    }
    // layer.effects 260×260 複数タイル境界（4 タイル交点＋上流 exposure 穴あきタイル検証）
    seeds.push(pack(
        M25ArgsHead {
            case: M25Case::LayerEffects.code(),
            fmt: 1, // Rgba8
            pattern: 2,
            seed: 33,
            flags: 0x04,
            aux0: 0x0F,
            aux1: 0,
            aux2: 0,
            ..M25ArgsHead::default()
        },
        &[3, 240, 95, 13, 14, 2, 1, 80, 2, 1, 70, 70, 2, 1],
    ));
    // layer.effects 拒否種（stroke.width=0, previewPad 超過）
    seeds.push(pack(
        M25ArgsHead {
            case: M25Case::LayerEffects.code(),
            fmt: 1,
            w: 10,
            h: 10,
            aux0: 0x0F,
            aux3: 1,
            ..M25ArgsHead::default()
        },
        &[],
    ));
    seeds.push(pack(
        M25ArgsHead {
            case: M25Case::LayerEffects.code(),
            fmt: 1,
            w: 12,
            h: 12,
            ..M25ArgsHead::default()
        },
        br#"{"stroke":{"enabled":true,"position":"outside","width":2,"color":[255,255,255,255],"opacity":90},"dropShadow":{"enabled":true,"offsetX":3,"offsetY":4,"blur":3,"spread":1,"color":[0,0,0,255],"opacity":75}}"#,
    ));

    // 4. text/shape → layer.effects 連結チェーン（Dim::AtMost SpaceMap 確定・previewPad・無効化・拒否・生 JSON）
    for k in 0..4u8 {
        seeds.push(pack(
            M25ArgsHead {
                case: M25Case::TextEffectsChain.code(),
                flags: if k == 3 { 1 } else { 0 },
                aux0: 0x0F ^ (k & 1),
                aux1: k % 3,
                aux2: k % 3,
                ..M25ArgsHead::default()
            },
            &[2, 240, 90, 13, 14, 2, 1, 75, 2, 1, 65, 65, 2, 1],
        ));
    }
    // 連結チェーン拒否種
    seeds.push(pack(
        M25ArgsHead {
            case: M25Case::TextEffectsChain.code(),
            aux0: 0x0F,
            aux3: 2,
            ..M25ArgsHead::default()
        },
        &[],
    ));
    seeds.push(pack(
        M25ArgsHead {
            case: M25Case::TextEffectsChain.code(),
            ..M25ArgsHead::default()
        },
        br#"{"outerGlow":{"enabled":true,"blur":4,"spread":1,"color":[80,200,255,255],"opacity":80}}"#,
    ));

    Ok(seeds)
}
