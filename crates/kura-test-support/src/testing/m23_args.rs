//! ファズの対象 `m23_args`（M23 段 7。`fuzz/` の cargo-fuzz と `tests/fuzz_smoke.rs` の `m23_args`）：
//! M23 で導入した `paint.actions` v2 の全拡張（柔らかいブラシ／柔らかい消しゴム・グラデーション 3 種＋ブルーノイズ
//! RPDF ディザ・修正 6 種［指先／コピースタンプ／修復 Poisson／覆い焼き・焼き込み／スポンジ／ぼかし・シャープ］・
//! チャンク分割 E21 1 ビット一致・`Heal` 透明隣接 Neumann／狭ネック／孤立島／`MAX_HEAL_BBOX_AREA` 境界）、
//! `Op::migrate(1)`（v1 正当移行の 1 ビット一致 vs v2 専用動作の `UnknownVersion` 拒否）、および
//! `EditSession::preview_continue_if` ランダム編集列（`created`/`created_input` 引き継ぎ・`merge == None` 固定・
//! `same_content(head)` 仮値消去・エラー無汚染・E4 描画一致）を構造化入力と生 JSON の両面から網羅検査する。
//!
//! 入力の並び：
//! - 先頭 12 バイト（[`M23ArgsHead`]）：検査系統（[`M23Case`]）・画素形式（全 9 形式）・幅／高さ（1〜24 px、
//!   または複数タイル角境界 `260×260`）・絵柄（乱数／全ゼロ／半透明切り抜き Neumann／狭ネック／孤立島）・乱数種・
//!   切り出し矩形・フラグ・補助バイト。
//! - 残り：本文が `{` で始まれば引数の JSON テキストそのもの、そうでなければ構造化バイト列から `serde_json::Value`
//!   を直接組み立てる（文字列連結を行わないため JSON 構文インジェクションによる偽陽性パニックを起こさない）。

use std::collections::BTreeMap;
use std::sync::Arc;

use rand_chacha::rand_core::Rng;
use serde_json::{Map, Value as J, json};

use kura_engine::determinism;
use kura_engine::digest::Digest;
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, Node, NodeId,
    OutputId, OutputSpec, PortRef, RULES, SCHEMA,
};
use kura_engine::error::{EngineError, IssueCode};
use kura_engine::geom::{FIXED_SCALE, IPoint, IRect, fixed_coord_ok};
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::op::{Numeric, Op};
use kura_engine::ops::paint::actions::Actions;
use kura_engine::paint::{
    BlurSharpenKind, BrushShape, DodgeBurnKind, FixedPointList, GradientKind, GradientStop,
    HealMode, MAX_GRADIENT_STOPS, MAX_HEAL_BBOX_AREA, MAX_SOFT_BRUSH_SIZE, MAX_SOFT_BRUSH_SPACING,
    MIN_GRADIENT_STOPS, PaintAction, PaintColor, RetouchKind, SoftBlendMode, SoftBrush, SoftTool,
    SpongeMode, ToneRange,
};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::region::Area;
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits};
use kura_engine::shape::{Dim, Shape};
use kura_engine::value::{Image, ImageMeta, Palette, PixelFormat, Raster, Value};

/// 見出しのバイト数。
pub const M23_ARGS_HEADER: usize = 12;

/// ファズで使うエンジンの上限（`260×260` 複数タイル境界を収める）。
const FUZZ_MAX_DIM: u64 = 512;
const FUZZ_MAX_PIXELS: u64 = 512 * 512;

/// `SoftBlendMode` の全 15 合成モード JSON 名（M23 段 1）。
pub const SOFT_BLEND_MODES: [&str; 15] = [
    "normal",
    "darken",
    "multiply",
    "colorBurn",
    "linearBurn",
    "lighten",
    "screen",
    "colorDodge",
    "linearDodge",
    "overlay",
    "hardLight",
    "difference",
    "exclusion",
    "subtract",
    "divide",
];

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

/// `m23_args` の検査系統 5 種。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum M23Case {
    /// `PaintAction::SoftStroke`（柔らかいブラシ／柔らかい消しゴム・全 15 合成・全 9 形式・複数タイル・E21/E31）。
    SoftStroke,
    /// `PaintAction::Gradient`（線形／円形／角度・2〜32 ストップ・同位置ハードステップ・ディザ・E21/E31）。
    Gradient,
    /// `PaintAction::Retouch`（修正 6 種・チャンク分割 E21 1 ビット一致・0 ダブ区間・`Heal` 境界＆`MAX_HEAL_BBOX_AREA`）。
    Retouch,
    /// `paint.actions` v1 の `Op::migrate(1)`（正当 v1 移行の 1 ビット一致 vs v2 専用動作の `UnknownVersion` 拒否）。
    MigrateV1,
    /// `EditSession::preview_continue_if` のランダム編集列（`merge == None`・`created` 引き継ぎ・`same_content`・E4）。
    PreviewContinueSession,
}

impl M23Case {
    /// 全 5 系統。
    pub const ALL: [Self; 5] = [
        Self::SoftStroke,
        Self::Gradient,
        Self::Retouch,
        Self::MigrateV1,
        Self::PreviewContinueSession,
    ];

    /// 番号から系統を選ぶ。
    pub fn from_byte(b: u8) -> Self {
        Self::ALL[usize::from(b) % Self::ALL.len()]
    }

    /// 種生成用の番号。
    pub fn code(self) -> u8 {
        match self {
            Self::SoftStroke => 0,
            Self::Gradient => 1,
            Self::Retouch => 2,
            Self::MigrateV1 => 3,
            Self::PreviewContinueSession => 4,
        }
    }

    /// 診断用ラベル。
    pub fn name(self) -> &'static str {
        match self {
            Self::SoftStroke => "paint.actions/v2-soft-stroke",
            Self::Gradient => "paint.actions/v2-gradient",
            Self::Retouch => "paint.actions/v2-retouch",
            Self::MigrateV1 => "paint.actions/v1-migrate",
            Self::PreviewContinueSession => "session/preview-continue",
        }
    }
}

/// 入力先頭 12 バイトの見出し。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct M23ArgsHead {
    /// 検査系統（[`M23Case::from_byte`]）。
    pub case: u8,
    /// 入力画像の画素形式（全 9 形式）。
    pub fmt: u8,
    /// 幅（1〜24 px。複数タイル時は 260、狭ネック／孤立島時は 32）。
    pub w: u8,
    /// 高さ（1〜24 px。複数タイル時は 260、狭ネック／孤立島時は 32）。
    pub h: u8,
    /// 絵柄種別（0: 乱数、1: 全ゼロ `Tile::Zero`、2: 透明隣接切り抜き Neumann、3: 狭ネック、4: 孤立島、5: 市松）。
    pub pattern: u8,
    /// 乱数種。
    pub seed: u8,
    /// 切り出し矩形の選択。
    pub region: u8,
    /// フラグ（bit 0: `enabled = false`、bit 1: 複数動作追記、bit 2: `(flags & 0x74) == 0x04` で `260×260` 複数タイル境界、
    /// bit 3: `Retouch` チャンク分割 E21 一致検証、bit 4: `MAX_HEAL_BBOX_AREA` 大面積 `TooLarge` 境界検証）。
    pub flags: u8,
    /// 補助バイト 0（ツールサブ種別など）。
    pub aux0: u8,
    /// 補助バイト 1（合成モードなど）。
    pub aux1: u8,
    /// 補助バイト 2。
    pub aux2: u8,
    /// 補助バイト 3。
    pub aux3: u8,
}

impl M23ArgsHead {
    /// 先頭 12 バイトから読む（足りないバイトは 0）。
    pub fn read(data: &[u8]) -> Self {
        let g = |i: usize| data.get(i).copied().unwrap_or(0);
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

    /// 12 バイトへ詰める（種生成用）。
    pub fn bytes(self) -> [u8; M23_ARGS_HEADER] {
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
    pub fn case(self) -> M23Case {
        M23Case::from_byte(self.case)
    }

    fn pixel_format(self) -> PixelFormat {
        ALL_FORMATS[usize::from(self.fmt) % ALL_FORMATS.len()]
    }

    fn dims(self) -> (u32, u32) {
        if (self.flags & 0x74) == 0x04 {
            return (260, 260);
        }
        let pat = self.pattern % 6;
        if matches!(pat, 2..=4) {
            // 透明隣接 Neumann・狭ネック・孤立島の各トポロジが成立する最小サイズを確保
            return (24 + u32::from(self.w % 17), 24 + u32::from(self.h % 17));
        }
        (1 + u32::from(self.w % 24), 1 + u32::from(self.h % 24))
    }
}

/// 検査結果（シードの網羅テストで `Passed` / `Refused` の両側到達を確認する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum M23Outcome {
    /// 受理され、全不変条件・決定性・範囲描画・差分適用を通過した。
    Passed,
    /// 仕様どおり検証エラー（`Invalid` / `Unsupported` / `UnknownVersion` / `TooLarge` / `Limit`）で拒否された。
    Refused,
}

fn fuzz_engine() -> Result<Engine, EngineError> {
    Engine::with_limits(Limits {
        max_dim: FUZZ_MAX_DIM,
        max_pixels: FUZZ_MAX_PIXELS,
        ..Limits::default()
    })
}

/// 入力画素の生成（乱数・全ゼロ `Tile::Zero`・透明隣接 Neumann 切り抜き・狭ネック・孤立島・市松）。
fn make_image(
    fmt: PixelFormat,
    w: u32,
    h: u32,
    pattern: u8,
    seed: u8,
) -> Result<Value, EngineError> {
    let pat = pattern % 6;
    if pat == 1 {
        let palette = (fmt == PixelFormat::Indexed8).then(|| Palette {
            colors: vec![[0, 0, 0, 0], [255, 255, 255, 255]],
        });
        let px = Raster::zeroed(w, h, fmt, palette)?;
        return Ok(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        })));
    }
    let bpp = fmt.bytes_per_pixel();
    let mut rows = vec![0u8; w as usize * h as usize * bpp];
    let mut rng = determinism::rng_stream(u64::from(seed).wrapping_mul(131) + 7, 0x4D33);
    let palette = (fmt == PixelFormat::Indexed8).then(|| {
        let mut colors = Vec::with_capacity(16);
        colors.push([0, 0, 0, 0]);
        for i in 1..16u8 {
            colors.push([
                i.wrapping_mul(17),
                i.wrapping_mul(31),
                i.wrapping_mul(53),
                255,
            ]);
        }
        Palette { colors }
    });
    for y in 0..h {
        for x in 0..w {
            let idx = (y as usize * w as usize + x as usize) * bpp;
            let opaque = match pat {
                2 => x < w / 2 + 2, // 左半分不透明・右半分透明（Neumann 切り抜き端）
                3 => {
                    // 上下に広い領域・中央に細い橋（幅 4px の狭ネック）
                    let cx = w / 2;
                    let cy = h / 2;
                    y < cy.saturating_sub(3)
                        || y > cy + 3
                        || (x >= cx.saturating_sub(2) && x <= cx + 2)
                }
                4 => {
                    // 中央に小さな孤立不透明島（周囲は完全透明）
                    let cx = w / 2;
                    let cy = h / 2;
                    x >= cx.saturating_sub(3)
                        && x <= cx + 3
                        && y >= cy.saturating_sub(3)
                        && y <= cy + 3
                }
                _ => true,
            };
            let v = if pat == 5 {
                if ((x / 3) ^ (y / 3)) & 1 == 0 {
                    200u8
                } else {
                    60u8
                }
            } else {
                (rng.next_u32() & 0xff) as u8
            };
            let r = v;
            let g = v.wrapping_add((x as u8).wrapping_mul(7));
            let b = v.wrapping_add((y as u8).wrapping_mul(11));
            let a = if opaque { 255u8 } else { 0u8 };
            match fmt {
                PixelFormat::Rgb8 => {
                    rows[idx] = r;
                    rows[idx + 1] = g;
                    rows[idx + 2] = b;
                }
                PixelFormat::Rgba8 => {
                    if a == 0 {
                        rows[idx..idx + 4].fill(0);
                    } else {
                        rows[idx] = r;
                        rows[idx + 1] = g;
                        rows[idx + 2] = b;
                        rows[idx + 3] = a;
                    }
                }
                PixelFormat::Rgb16 => {
                    for (c, val) in [r, g, b].into_iter().enumerate() {
                        let u = u16::from(val) * 257;
                        rows[idx + c * 2..idx + c * 2 + 2].copy_from_slice(&u.to_le_bytes());
                    }
                }
                PixelFormat::Rgba16 => {
                    if a == 0 {
                        rows[idx..idx + 8].fill(0);
                    } else {
                        for (c, val) in [r, g, b, a].into_iter().enumerate() {
                            let u = u16::from(val) * 257;
                            rows[idx + c * 2..idx + c * 2 + 2].copy_from_slice(&u.to_le_bytes());
                        }
                    }
                }
                PixelFormat::Gray8 => rows[idx] = r,
                PixelFormat::GrayA8 => {
                    rows[idx] = if a == 0 { 0 } else { r };
                    rows[idx + 1] = a;
                }
                PixelFormat::Gray16 => {
                    let u = u16::from(r) * 257;
                    rows[idx..idx + 2].copy_from_slice(&u.to_le_bytes());
                }
                PixelFormat::GrayA16 => {
                    let u = if a == 0 { 0 } else { u16::from(r) * 257 };
                    let au = u16::from(a) * 257;
                    rows[idx..idx + 2].copy_from_slice(&u.to_le_bytes());
                    rows[idx + 2..idx + 4].copy_from_slice(&au.to_le_bytes());
                }
                PixelFormat::Indexed8 => {
                    rows[idx] = if a == 0 { 0 } else { 1 + (r % 15) };
                }
            }
        }
    }
    let px = Raster::from_rows(w, h, fmt, palette, &rows)?;
    Ok(Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    })))
}

fn single_paint_graph(v: u16, params: J, enabled: bool) -> Graph {
    Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![InputSlot {
            id: InputId(0),
            role: InputRole::Primary,
            decode: DecodeOptions::default(),
        }],
        nodes: vec![Node {
            id: NodeId(1),
            op: "paint.actions".into(),
            v,
            params,
            inputs: vec![PortRef::Input { id: InputId(0) }],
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

fn json_u64(v: Option<&J>) -> Option<u64> {
    let v = v?;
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

fn json_i64(v: Option<&J>) -> Option<i64> {
    let v = v?;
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

/// 凍結したパラメータ仕様の独立検査（`docs/editing.md §23.1–§23.4`）。
///
/// エンジンが受理した引数に対して本関数が `Some(reason)` を返した場合、仕様と実装の乖離として
/// ファズを即座に `EngineError::Internal` で失敗させる。
pub fn out_of_frozen_range(v: u16, fmt: PixelFormat, params: &J) -> Option<String> {
    let Some(obj) = params.as_object() else {
        return Some("paint.actions の引数がオブジェクトではない".into());
    };
    if obj.len() != 1 || !obj.contains_key("actions") {
        return Some("paint.actions のトップレベルは actions のみ".into());
    }
    let Some(actions) = obj.get("actions").and_then(J::as_array) else {
        return Some("paint.actions の actions が配列ではない".into());
    };
    let is_indexed = fmt == PixelFormat::Indexed8;
    let is_gray = matches!(
        fmt,
        PixelFormat::Gray8 | PixelFormat::GrayA8 | PixelFormat::Gray16 | PixelFormat::GrayA16
    );
    let has_alpha = fmt.has_alpha();
    for (idx, a) in actions.iter().enumerate() {
        let Some(ao) = a.as_object() else {
            return Some(format!("動作 {idx} がオブジェクトではない"));
        };
        let Some(kind) = ao.get("type").and_then(J::as_str) else {
            return Some(format!("動作 {idx} に type がない"));
        };
        if v == 1 && kind != "stroke" && kind != "fill" {
            return Some(format!("v1 で v2 専用種別 {kind} が通った"));
        }
        match kind {
            "stroke" | "fill" => {}
            "softStroke" => {
                if is_indexed {
                    return Some("SoftStroke が Indexed8 で通った".into());
                }
                let tool = ao.get("tool").and_then(J::as_str).unwrap_or("");
                if tool != "brush" && tool != "eraser" {
                    return Some(format!("SoftStroke の未知 tool: {tool}"));
                }
                let blend = ao.get("blend").and_then(J::as_str).unwrap_or("");
                if !SOFT_BLEND_MODES.contains(&blend) {
                    return Some(format!("SoftStroke の未知 blend: {blend}"));
                }
                if tool == "eraser" {
                    if !has_alpha {
                        return Some("SoftStroke 消しゴムが不透明形式で通った".into());
                    }
                    if blend != "normal" {
                        return Some("SoftStroke 消しゴムが非 normal blend で通った".into());
                    }
                    if !ao.get("color").is_none_or(J::is_null) {
                        return Some("SoftStroke 消しゴムに色が残った".into());
                    }
                } else {
                    let Some(c) = ao.get("color").and_then(J::as_object) else {
                        return Some("SoftStroke ブラシに color がない".into());
                    };
                    let Some(rgba) = c.get("rgba").and_then(J::as_array) else {
                        return Some("SoftStroke ブラシが rgba でない".into());
                    };
                    if rgba.len() != 4 {
                        return Some("SoftStroke ブラシの rgba 長が 4 でない".into());
                    }
                    if is_gray {
                        let r = json_u64(rgba.first());
                        let g = json_u64(rgba.get(1));
                        let b = json_u64(rgba.get(2));
                        if r.is_none() || r != g || g != b {
                            return Some("SoftStroke ブラシで Gray 形式へ有彩色が通った".into());
                        }
                    }
                }
                if let Some(err) = check_soft_brush_json(ao.get("brush")) {
                    return Some(err);
                }
                let flow = json_u64(ao.get("flow")).unwrap_or(0);
                let opacity = json_u64(ao.get("opacity")).unwrap_or(0);
                if !(1..=100).contains(&flow) {
                    return Some(format!("SoftStroke flow={flow} が 1..=100 外"));
                }
                if !(1..=100).contains(&opacity) {
                    return Some(format!("SoftStroke opacity={opacity} が 1..=100 外"));
                }
                if let Some(err) = check_fixed_points_non_empty(ao.get("points")) {
                    return Some(err);
                }
            }
            "gradient" => {
                if is_indexed {
                    return Some("Gradient が Indexed8 で通った".into());
                }
                let gkind = ao.get("kind").and_then(J::as_str).unwrap_or("");
                if !matches!(gkind, "linear" | "radial" | "angular") {
                    return Some(format!("Gradient の未知 kind: {gkind}"));
                }
                let blend = ao.get("blend").and_then(J::as_str).unwrap_or("");
                if !SOFT_BLEND_MODES.contains(&blend) {
                    return Some(format!("Gradient の未知 blend: {blend}"));
                }
                let opacity = json_u64(ao.get("opacity")).unwrap_or(0);
                if !(1..=100).contains(&opacity) {
                    return Some(format!("Gradient opacity={opacity} が 1..=100 外"));
                }
                if let Some(err) = check_ipoint_fixed(ao.get("start"), "start") {
                    return Some(err);
                }
                if let Some(err) = check_ipoint_fixed(ao.get("end"), "end") {
                    return Some(err);
                }
                let Some(stops) = ao.get("stops").and_then(J::as_array) else {
                    return Some("Gradient stops が配列でない".into());
                };
                if stops.len() < MIN_GRADIENT_STOPS || stops.len() > MAX_GRADIENT_STOPS {
                    return Some(format!("Gradient stops 長 {} が範囲外", stops.len()));
                }
                let mut prev_pos = 0u64;
                for (si, st) in stops.iter().enumerate() {
                    let Some(sto) = st.as_object() else {
                        return Some(format!("Gradient stop {si} がオブジェクトでない"));
                    };
                    let Some(pos) = json_u64(sto.get("pos")) else {
                        return Some(format!("Gradient stop {si} の pos が不正"));
                    };
                    if pos > 65_535 || (si > 0 && pos < prev_pos) {
                        return Some(format!("Gradient stop {si} の pos={pos} が非減少違反"));
                    }
                    prev_pos = pos;
                    let Some(col) = sto.get("color").and_then(J::as_array) else {
                        return Some(format!("Gradient stop {si} の color が不正"));
                    };
                    if col.len() != 4 {
                        return Some(format!("Gradient stop {si} の color 長が 4 でない"));
                    }
                    if is_gray {
                        let r = json_u64(col.first());
                        let g = json_u64(col.get(1));
                        let b = json_u64(col.get(2));
                        if r.is_none() || r != g || g != b {
                            return Some("Gradient で Gray 形式へ有彩色ストップが通った".into());
                        }
                    }
                }
            }
            "retouch" => {
                if is_indexed {
                    return Some("Retouch が Indexed8 で通った".into());
                }
                if let Some(err) = check_soft_brush_json(ao.get("brush")) {
                    return Some(err);
                }
                if let Some(err) = check_fixed_points_non_empty(ao.get("points")) {
                    return Some(err);
                }
                let Some(ko) = ao.get("kind").and_then(J::as_object) else {
                    return Some("Retouch kind がオブジェクトでない".into());
                };
                let tool = ko.get("tool").and_then(J::as_str).unwrap_or("");
                let skip_first = ao.get("skipFirst").and_then(J::as_bool).unwrap_or(false);
                let carry_rem = json_u64(ao.get("carryRem")).unwrap_or(0);
                let has_prev = !ao.get("prevDab").is_none_or(J::is_null);
                if !skip_first && (carry_rem != 0 || has_prev) {
                    return Some("Retouch !skipFirst で carryRem!=0 または prevDab!=None".into());
                }
                if skip_first
                    && let Ok(br) = serde_json::from_value::<SoftBrush>(
                        ao.get("brush").cloned().unwrap_or(J::Null),
                    )
                    && carry_rem >= kura_engine::paint::soft_brush::dab_step(br)
                {
                    return Some(format!("Retouch carryRem={carry_rem} >= dab_step"));
                }
                if skip_first && tool == "heal" {
                    return Some("Heal で skipFirst=true が通った".into());
                }
                if skip_first && tool == "smudge" {
                    if !has_prev {
                        return Some("Smudge skipFirst=true で prevDab=None が通った".into());
                    }
                    if let Some(err) = check_ipoint_fixed(ao.get("prevDab"), "prevDab") {
                        return Some(err);
                    }
                }
                if skip_first && tool != "smudge" && has_prev {
                    return Some(format!("{tool} skipFirst=true で prevDab!=None が通った"));
                }
                match tool {
                    "smudge" => {
                        let s = json_u64(ko.get("strength")).unwrap_or(0);
                        if !(1..=100).contains(&s) {
                            return Some(format!("Smudge strength={s} が 1..=100 外"));
                        }
                    }
                    "clone" => {
                        if let Some(err) = check_ipoint_fixed(ko.get("delta"), "clone.delta") {
                            return Some(err);
                        }
                        let f = json_u64(ko.get("flow")).unwrap_or(0);
                        if !(1..=100).contains(&f) {
                            return Some(format!("Clone flow={f} が 1..=100 外"));
                        }
                        let b = ko.get("blend").and_then(J::as_str).unwrap_or("");
                        if !SOFT_BLEND_MODES.contains(&b) {
                            return Some(format!("Clone blend={b} が未知"));
                        }
                    }
                    "heal" => {
                        let Some(mo) = ko.get("mode").and_then(J::as_object) else {
                            return Some("Heal mode が不正".into());
                        };
                        match mo.get("mode").and_then(J::as_str) {
                            Some("spot") => {}
                            Some("source") => {
                                if let Some(err) = check_ipoint_fixed(mo.get("delta"), "heal.delta")
                                {
                                    return Some(err);
                                }
                            }
                            other => return Some(format!("Heal 未知 mode: {other:?}")),
                        }
                    }
                    "dodgeBurn" => {
                        let k = ko.get("kind").and_then(J::as_str).unwrap_or("");
                        let r = ko.get("range").and_then(J::as_str).unwrap_or("");
                        let e = json_u64(ko.get("exposure")).unwrap_or(0);
                        if !matches!(k, "dodge" | "burn")
                            || !matches!(r, "shadows" | "midtones" | "highlights")
                            || !(1..=100).contains(&e)
                        {
                            return Some("DodgeBurn 引数が凍結範囲外".into());
                        }
                    }
                    "sponge" => {
                        if is_gray {
                            return Some("Sponge が Gray 形式で通った".into());
                        }
                        let m = ko.get("mode").and_then(J::as_str).unwrap_or("");
                        let f = json_u64(ko.get("flow")).unwrap_or(0);
                        if !matches!(m, "saturate" | "desaturate") || !(1..=100).contains(&f) {
                            return Some("Sponge 引数が凍結範囲外".into());
                        }
                    }
                    "blurSharpen" => {
                        let k = ko.get("kind").and_then(J::as_str).unwrap_or("");
                        let s = json_u64(ko.get("strength")).unwrap_or(0);
                        if !matches!(k, "blur" | "sharpen") || !(1..=100).contains(&s) {
                            return Some("BlurSharpen 引数が凍結範囲外".into());
                        }
                    }
                    other => return Some(format!("Retouch の未知 tool: {other}")),
                }
            }
            other => return Some(format!("paint.actions の未知動作: {other}")),
        }
    }
    None
}

fn check_soft_brush_json(v: Option<&J>) -> Option<String> {
    let Some(bo) = v.and_then(J::as_object) else {
        return Some("brush がオブジェクトでない".into());
    };
    let shape = bo.get("shape").and_then(J::as_str).unwrap_or("");
    if !matches!(shape, "circle" | "square") {
        return Some(format!("brush.shape が不正: {shape}"));
    }
    let size = json_u64(bo.get("size")).unwrap_or(0);
    let hardness = json_u64(bo.get("hardness")).unwrap_or(101);
    let spacing = json_u64(bo.get("spacing")).unwrap_or(0);
    if size == 0 || size > u64::from(MAX_SOFT_BRUSH_SIZE) {
        return Some(format!("brush.size={size} が 1..={MAX_SOFT_BRUSH_SIZE} 外"));
    }
    if hardness > 100 {
        return Some(format!("brush.hardness={hardness} が 0..=100 外"));
    }
    if spacing == 0 || spacing > u64::from(MAX_SOFT_BRUSH_SPACING) {
        return Some(format!(
            "brush.spacing={spacing} が 1..={MAX_SOFT_BRUSH_SPACING} 外"
        ));
    }
    None
}

fn check_ipoint_fixed(v: Option<&J>, label: &str) -> Option<String> {
    let Some(po) = v.and_then(J::as_object) else {
        return Some(format!("{label} が点オブジェクトでない"));
    };
    let (Some(x), Some(y)) = (json_i64(po.get("x")), json_i64(po.get("y"))) else {
        return Some(format!("{label} の x/y が整数でない"));
    };
    if !fixed_coord_ok(x) || !fixed_coord_ok(y) {
        return Some(format!("{label} ({x},{y}) が固定小数点座標範囲外"));
    }
    None
}

fn check_fixed_points_non_empty(v: Option<&J>) -> Option<String> {
    let Some(val) = v else {
        return Some("points が欠落".into());
    };
    let Ok(list) = serde_json::from_value::<FixedPointList>(val.clone()) else {
        return Some("points が FixedPointList として読めない".into());
    };
    if list.0.is_empty() {
        return Some("points が空".into());
    }
    for p in &list.0 {
        if !fixed_coord_ok(p.x) || !fixed_coord_ok(p.y) {
            return Some(format!("points の座標 ({},{}) が範囲外", p.x, p.y));
        }
    }
    None
}

fn is_refusable_error(e: &EngineError) -> bool {
    matches!(
        e,
        EngineError::Invalid(_)
            | EngineError::Unsupported(_)
            | EngineError::Limit(_)
            | EngineError::Canceled
    )
}

/// 構造化バイト列から `SoftBrush` を組み立てる（境界値・範囲外も網羅）。
fn build_brush_json(b: &[u8]) -> J {
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let shape = if at(0) & 1 == 0 { "circle" } else { "square" };
    let size: u64 = match at(1) % 10 {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 5,
        4 => 12,
        5 => 32,
        6 => 64,
        7 => u64::from(MAX_SOFT_BRUSH_SIZE),
        8 => u64::from(MAX_SOFT_BRUSH_SIZE) + 1,
        _ => 1 + u64::from(at(1) % 24),
    };
    let hardness: u64 = match at(2) % 7 {
        0 => 0,
        1 => 50,
        2 => 99,
        3 => 100,
        4 => 101,
        _ => u64::from(at(2) % 101),
    };
    let spacing: u64 = match at(3) % 7 {
        0 => 0,
        1 => 1,
        2 => 15,
        3 => 100,
        4 => u64::from(MAX_SOFT_BRUSH_SPACING),
        5 => u64::from(MAX_SOFT_BRUSH_SPACING) + 1,
        _ => 10 + u64::from(at(3) % 120),
    };
    json!({
        "shape": shape,
        "size": size,
        "hardness": hardness,
        "spacing": spacing,
    })
}

/// 構造化バイト列から固定小数点点列（`FixedPointList` の JSON 値）を組み立てる。
fn build_fixed_points_json(w: u32, h: u32, b: &[u8]) -> J {
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    match at(0) % 10 {
        0 => json!(""),                    // 空文字列 → 空点列（拒否境界）
        1 => json!("!!!not-base64url!!!"), // 不正文字列（拒否境界）
        _ => {
            let count = 1 + usize::from(at(0) % 6);
            let mut pts = Vec::with_capacity(count);
            for k in 0..count {
                let bx = i64::from(at(1 + k * 2));
                let by = i64::from(at(2 + k * 2));
                let x = if at(0) == 9 && k == 0 {
                    // 遠方境界（座標外または極端値）
                    (i64::from(i32::MAX) + 16) * FIXED_SCALE
                } else {
                    ((bx % (i64::from(w) + 8)) - 4) * FIXED_SCALE + (bx & 3) * 64
                };
                let y = ((by % (i64::from(h) + 8)) - 4) * FIXED_SCALE + (by & 3) * 64;
                pts.push(IPoint { x, y });
            }
            serde_json::to_value(FixedPointList(pts)).unwrap_or_else(|_| json!(""))
        }
    }
}

/// 構造化バイト列から `SoftStroke` 動作の `params` JSON を作る。
fn build_soft_stroke_params(
    head: &M23ArgsHead,
    fmt: PixelFormat,
    w: u32,
    h: u32,
    body: &[u8],
) -> J {
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let is_eraser = (head.aux0 & 1) != 0;
    let blend = SOFT_BLEND_MODES[usize::from(head.aux1) % SOFT_BLEND_MODES.len()];
    let is_gray = matches!(
        fmt,
        PixelFormat::Gray8 | PixelFormat::GrayA8 | PixelFormat::Gray16 | PixelFormat::GrayA16
    );
    let color = if is_eraser {
        if (head.aux0 & 2) != 0 {
            // 消しゴムに誤って色を与える拒否境界
            json!({ "rgba": [10, 20, 30, 255] })
        } else {
            J::Null
        }
    } else if is_gray && (head.aux0 & 4) == 0 {
        let g = at(4);
        json!({ "rgba": [g, g, g, at(5).max(1)] })
    } else {
        json!({ "rgba": [at(4), at(5), at(6), at(7)] })
    };
    let flow: u64 = match at(8) % 6 {
        0 => 0,
        1 => 1,
        2 => 60,
        3 => 100,
        4 => 101,
        _ => 1 + u64::from(at(8) % 100),
    };
    let opacity: u64 = match at(9) % 6 {
        0 => 0,
        1 => 1,
        2 => 80,
        3 => 100,
        4 => 101,
        _ => 1 + u64::from(at(9) % 100),
    };
    let mut act = Map::new();
    act.insert("type".into(), json!("softStroke"));
    act.insert(
        "tool".into(),
        json!(if is_eraser { "eraser" } else { "brush" }),
    );
    act.insert("color".into(), color);
    act.insert("blend".into(), json!(blend));
    act.insert("brush".into(), build_brush_json(body));
    act.insert("flow".into(), json!(flow));
    act.insert("opacity".into(), json!(opacity));
    act.insert("frame".into(), json!(0));
    act.insert(
        "points".into(),
        build_fixed_points_json(w, h, body.get(10..).unwrap_or(&[])),
    );
    let mut actions = vec![J::Object(act.clone())];
    if (head.flags & 2) != 0 {
        actions.push(J::Object(act));
    }
    json!({ "actions": actions })
}

/// 構造化バイト列から `Gradient` 動作の `params` JSON を作る。
fn build_gradient_params(head: &M23ArgsHead, fmt: PixelFormat, w: u32, h: u32, body: &[u8]) -> J {
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let kind = match head.aux0 % 4 {
        0 => "linear",
        1 => "radial",
        2 => "angular",
        _ => "bogus",
    };
    let blend = SOFT_BLEND_MODES[usize::from(head.aux1) % SOFT_BLEND_MODES.len()];
    let is_gray = matches!(
        fmt,
        PixelFormat::Gray8 | PixelFormat::GrayA8 | PixelFormat::Gray16 | PixelFormat::GrayA16
    );
    let wi = i64::from(w);
    let hi = i64::from(h);
    let sx = ((i64::from(at(0)) % (wi + 4)) - 2) * FIXED_SCALE;
    let sy = ((i64::from(at(1)) % (hi + 4)) - 2) * FIXED_SCALE;
    let (ex, ey) = if (head.aux0 & 8) != 0 {
        (sx, sy) // 縮退 start == end
    } else {
        (
            ((i64::from(at(2)) % (wi + 4)) - 2) * FIXED_SCALE,
            ((i64::from(at(3)) % (hi + 4)) - 2) * FIXED_SCALE,
        )
    };
    let stop_count: usize = match at(4) % 9 {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 5,
        5 => MAX_GRADIENT_STOPS,
        6 => MAX_GRADIENT_STOPS + 1,
        _ => 2 + usize::from(at(4) % 6),
    };
    let mut stops = Vec::with_capacity(stop_count);
    let same_pos_hard = (head.aux2 & 1) != 0 && stop_count >= 3;
    let unsorted = (head.aux2 & 2) != 0 && stop_count >= 2;
    for i in 0..stop_count {
        let pos: u64 = if unsorted && i + 1 == stop_count {
            0
        } else if same_pos_hard && (1..=2).contains(&i) {
            32_768
        } else if stop_count <= 1 {
            0
        } else {
            (i as u64) * 65_535 / ((stop_count - 1) as u64)
        };
        let r = at(6 + (i * 4) % 16);
        let g = if is_gray && (head.aux2 & 4) == 0 {
            r
        } else {
            at(7 + (i * 4) % 16)
        };
        let b = if is_gray && (head.aux2 & 4) == 0 {
            r
        } else {
            at(8 + (i * 4) % 16)
        };
        let a = at(9 + (i * 4) % 16);
        stops.push(json!({ "pos": pos, "color": [r, g, b, a] }));
    }
    let opacity: u64 = match at(5) % 5 {
        0 => 0,
        1 => 100,
        2 => 101,
        _ => 1 + u64::from(at(5) % 100),
    };
    let dither = (head.aux3 & 1) == 0;
    let action = json!({
        "type": "gradient",
        "kind": kind,
        "start": { "x": sx, "y": sy },
        "end": { "x": ex, "y": ey },
        "stops": stops,
        "opacity": opacity,
        "blend": blend,
        "dither": dither,
        "frame": 0,
    });
    json!({ "actions": [action] })
}

/// 構造化バイト列から `Retouch` 動作の `params` JSON を作る。
fn build_retouch_params(head: &M23ArgsHead, w: u32, h: u32, body: &[u8]) -> J {
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let blend = SOFT_BLEND_MODES[usize::from(head.aux1) % SOFT_BLEND_MODES.len()];
    let strength = match at(4) % 6 {
        0 => 0,
        1 => 1,
        2 => 60,
        3 => 100,
        4 => 101,
        _ => 1 + u64::from(at(4) % 100),
    };
    let dx = (i64::from(at(5) % 13) - 6) * FIXED_SCALE;
    let dy = (i64::from(at(6) % 13) - 6) * FIXED_SCALE;
    let kind = match head.aux0 % 7 {
        0 => json!({ "tool": "smudge", "strength": strength }),
        1 => {
            json!({ "tool": "clone", "delta": { "x": dx, "y": dy }, "flow": strength, "blend": blend })
        }
        2 => {
            if (head.aux2 & 1) == 0 {
                json!({ "tool": "heal", "mode": { "mode": "spot" } })
            } else {
                json!({ "tool": "heal", "mode": { "mode": "source", "delta": { "x": dx, "y": dy } } })
            }
        }
        3 => {
            let dk = if (head.aux2 & 1) == 0 {
                "dodge"
            } else {
                "burn"
            };
            let range = match (head.aux2 >> 1) % 3 {
                0 => "shadows",
                1 => "midtones",
                _ => "highlights",
            };
            json!({ "tool": "dodgeBurn", "kind": dk, "range": range, "exposure": strength })
        }
        4 => {
            let sm = if (head.aux2 & 1) == 0 {
                "saturate"
            } else {
                "desaturate"
            };
            json!({ "tool": "sponge", "mode": sm, "flow": strength })
        }
        5 => {
            let bk = if (head.aux2 & 1) == 0 {
                "blur"
            } else {
                "sharpen"
            };
            json!({ "tool": "blurSharpen", "kind": bk, "strength": strength })
        }
        _ => json!({ "tool": "unknownTool" }),
    };
    let skip_first = (head.aux3 & 1) != 0;
    let carry_rem: u64 = if (head.aux3 & 2) != 0 {
        u64::from(at(7))
    } else {
        0
    };
    let mut act = Map::new();
    act.insert("type".into(), json!("retouch"));
    act.insert("kind".into(), kind);
    act.insert("brush".into(), build_brush_json(body));
    act.insert(
        "points".into(),
        build_fixed_points_json(w, h, body.get(8..).unwrap_or(&[])),
    );
    act.insert("carryRem".into(), json!(carry_rem));
    act.insert("skipFirst".into(), json!(skip_first));
    if (head.aux3 & 4) != 0 {
        act.insert(
            "prevDab".into(),
            json!({ "x": i64::from(w / 2) * FIXED_SCALE, "y": i64::from(h / 2) * FIXED_SCALE }),
        );
    }
    act.insert("frame".into(), json!(0));
    json!({ "actions": [J::Object(act)] })
}

/// 共通の描画・決定性・範囲描画・キャッシュ・`apply_appended`・`plan_level` 検査を実行する。
fn verify_paint_v2(
    engine: &Engine,
    head: &M23ArgsHead,
    fmt: PixelFormat,
    val: Value,
    params: J,
    expected_numeric: Option<Numeric>,
) -> Result<M23Outcome, EngineError> {
    let enabled = (head.flags & 1) == 0;
    let graph = single_paint_graph(2, params.clone(), enabled);
    let shapes = BTreeMap::from([(InputId(0), val.shape())]);
    let plan = match engine.compile(&graph, &shapes) {
        Ok(p) => p,
        Err(_issues) => return Ok(M23Outcome::Refused),
    };
    if let Some(reason) = out_of_frozen_range(2, fmt, &params) {
        return Err(EngineError::Internal(format!(
            "凍結範囲外の引数が受理されました: {reason} (enabled={enabled}, params={params})"
        )));
    }
    if enabled && let Some(want_num) = expected_numeric {
        let parsed: kura_engine::ops::paint::actions::PaintParams =
            serde_json::from_value(params.clone())
                .map_err(|e| EngineError::Internal(format!("受理済み引数の再読込に失敗: {e}")))?;
        let got_num = Actions::numeric_for(&parsed);
        if got_num != want_num {
            return Err(EngineError::Internal(format!(
                "numeric_for 不一致: got={got_num:?} want={want_num:?}"
            )));
        }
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
        Err(e) if is_refusable_error(&e) => return Ok(M23Outcome::Refused),
        Err(e) => return Err(e),
    };
    let d1 = r1.outputs[0].value.digest()?;
    let r2 = engine.render(&plan, &inputs, &NoMonitor)?;
    let d2 = r2.outputs[0].value.digest()?;
    if d1 != d2 || r1.warnings != r2.warnings {
        return Err(EngineError::Internal(
            "同一入力の再描画でダイジェストまたは警告が一致しません".into(),
        ));
    }
    if r1.outputs[0].value.shape() != plan.output_shapes()[0].1 {
        return Err(EngineError::Internal(
            "出力の形が plan.output_shapes() と一致しません".into(),
        ));
    }

    // キャッシュ経路（verify_hits）および apply_appended（空アクション → 追記）の E21 1 ビット一致
    let fp_inputs = BTreeMap::from([(InputId(0), FingerprintedInput::new(val.clone(), src)?)]);
    let mut cache = NodeCache::new(32 << 20);
    let opts = RenderOptions {
        digests: true,
        focus: Some(NodeId(1)),
        verify_hits: true,
    };
    if enabled
        && let Some(arr) = params.get("actions").and_then(J::as_array)
        && !arr.is_empty()
    {
        let empty_graph = single_paint_graph(2, json!({ "actions": [] }), true);
        let empty_plan = engine
            .compile(&empty_graph, &shapes)
            .map_err(EngineError::Invalid)?;
        let _ = engine.render_cached(&empty_plan, &fp_inputs, &mut cache, &opts, &NoMonitor)?;
    }
    let rc = engine.render_cached(&plan, &fp_inputs, &mut cache, &opts, &NoMonitor)?;
    if rc.outputs[0].digest != Some(d1) {
        return Err(EngineError::Internal(
            "render_cached / apply_appended と全量 render のダイジェストが一致しません".into(),
        ));
    }

    // 範囲描画（E31）：部分矩形が全量描画の切り出しと 1 ビット一致すること
    let (w, h) = match &val {
        Value::Image(im) => (im.px.width(), im.px.height()),
        _ => return Ok(M23Outcome::Passed),
    };
    let rx = u32::from(head.region) % w.max(1);
    let ry = u32::from(head.region / 3) % h.max(1);
    let rw = (w - rx).min(1 + u32::from(head.region % 16));
    let rh = (h - ry).min(1 + u32::from((head.region / 5) % 16));
    let rect = IRect::new(i64::from(rx), i64::from(ry), rw, rh);
    let req = AreaRequest {
        output: OutputId(0),
        area: Area::rect(0, rect),
    };
    let mut area_cache = NodeCache::new(32 << 20);
    let ra = engine.render_area(&plan, &fp_inputs, &mut area_cache, &req, None, &NoMonitor)?;
    if let Value::Image(full_im) = &r1.outputs[0].value {
        let bpp = full_im.px.format().bytes_per_pixel();
        let mut full_buf = vec![0u8; rw as usize * rh as usize * bpp];
        let mut area_buf = vec![0u8; rw as usize * rh as usize * bpp];
        full_im.px.read_rect(rect, &mut full_buf)?;
        ra.value.read_rect(0, rect, &mut area_buf)?;
        if full_buf != area_buf {
            return Err(EngineError::Internal(
                "render_area と全量 render の切り出し画素が一致しません".into(),
            ));
        }
    }

    // 縮小プレビューレベル 1・レベル 2（plan_level）がパニックせず通ること
    for lv in [1u8, 2u8] {
        let lp = engine.plan_level(&plan, lv)?;
        let mut lvl_cache = NodeCache::new(32 << 20);
        let _ = engine.render_cached(
            &lp.plan,
            &fp_inputs,
            &mut lvl_cache,
            &RenderOptions {
                digests: false,
                focus: Some(NodeId(1)),
                verify_hits: false,
            },
            &NoMonitor,
        )?;
    }

    Ok(M23Outcome::Passed)
}

/// 系統 1：`SoftStroke`（柔らかいブラシ・柔らかい消しゴム）。
fn run_soft_stroke_case(head: &M23ArgsHead, body: &[u8]) -> Result<M23Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let fmt = head.pixel_format();
    let (w, h) = head.dims();
    let val = make_image(fmt, w, h, head.pattern, head.seed)?;
    let params = if body.first() == Some(&b'{') {
        match serde_json::from_slice::<J>(body) {
            Ok(v) => v,
            Err(_) => return Ok(M23Outcome::Refused),
        }
    } else {
        build_soft_stroke_params(head, fmt, w, h, body)
    };
    let expected_num = if body.first() == Some(&b'{') {
        None
    } else {
        Some(Numeric::Exact)
    };
    verify_paint_v2(&engine, head, fmt, val, params, expected_num)
}

/// 系統 2：`Gradient`（線形・円形・角度＋ブルーノイズ RPDF ディザ）。
fn run_gradient_case(head: &M23ArgsHead, body: &[u8]) -> Result<M23Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let fmt = head.pixel_format();
    let (w, h) = head.dims();
    let val = make_image(fmt, w, h, head.pattern, head.seed)?;
    let params = if body.first() == Some(&b'{') {
        match serde_json::from_slice::<J>(body) {
            Ok(v) => v,
            Err(_) => return Ok(M23Outcome::Refused),
        }
    } else {
        build_gradient_params(head, fmt, w, h, body)
    };
    let expected_num = if body.first() == Some(&b'{') {
        None
    } else if head.aux0 % 4 == 2 {
        Some(Numeric::Float)
    } else if head.aux0 % 4 < 2 {
        Some(Numeric::Exact)
    } else {
        None
    };
    verify_paint_v2(&engine, head, fmt, val, params, expected_num)
}

/// 系統 3：`Retouch`（修正 6 種・チャンク分割 E21 一致・0 ダブ区間・`Heal` トポロジ＆`MAX_HEAL_BBOX_AREA`）。
fn run_retouch_case(head: &M23ArgsHead, body: &[u8]) -> Result<M23Outcome, EngineError> {
    let engine = fuzz_engine()?;

    // bit 4: MAX_HEAL_BBOX_AREA = 1024² の TooLarge 事前拒否境界（ラスタ確保なしで推論のみ検証）
    if (head.flags & 16) != 0 && body.first() != Some(&b'{') {
        let large_engine = Engine::with_limits(Limits {
            max_dim: 2048,
            max_pixels: 2048 * 2048,
            ..Limits::default()
        })?;
        let span = if (head.aux0 & 1) == 0 {
            1050i64
        } else {
            400i64
        };
        let act = PaintAction::Retouch {
            kind: RetouchKind::Heal {
                mode: HealMode::Spot,
            },
            brush: SoftBrush {
                shape: BrushShape::Circle,
                size: 128,
                hardness: 50,
                spacing: 15,
            },
            points: FixedPointList(vec![
                IPoint {
                    x: 100 * FIXED_SCALE,
                    y: 100 * FIXED_SCALE,
                },
                IPoint {
                    x: (100 + span) * FIXED_SCALE,
                    y: (100 + span) * FIXED_SCALE,
                },
            ]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
            frame: 0,
        };
        let params = json!({ "actions": [act] });
        let g = single_paint_graph(2, params, true);
        let shapes = BTreeMap::from([(
            InputId(0),
            Shape::Image {
                w: Dim::Exact(1600),
                h: Dim::Exact(1600),
                fmt: PixelFormat::Rgba8,
            },
        )]);
        match large_engine.compile(&g, &shapes) {
            Ok(_) if span > 950 => {
                return Err(EngineError::Internal(format!(
                    "MAX_HEAL_BBOX_AREA ({MAX_HEAL_BBOX_AREA}) 超過の修復が受理されました (span={span})"
                )));
            }
            Ok(_) => return Ok(M23Outcome::Passed),
            Err(issues) if span > 950 => {
                if !issues.0.iter().any(|i| i.code == IssueCode::TooLarge) {
                    return Err(EngineError::Internal(format!(
                        "MAX_HEAL_BBOX_AREA 超過の修復が TooLarge 以外で拒否されました (span={span}, issues={issues:?})"
                    )));
                }
                return Ok(M23Outcome::Refused);
            }
            Err(issues) => {
                return Err(EngineError::Internal(format!(
                    "MAX_HEAL_BBOX_AREA 以内の修復が想定外に拒否されました (span={span}, issues={issues:?})"
                )));
            }
        }
    }

    let fmt = head.pixel_format();
    let (w, h) = head.dims();
    let val = make_image(fmt, w, h, head.pattern, head.seed)?;

    // bit 3: ストリーミング 5 種のチャンク分割（0 ダブ微小区間込み）と単一ストロークの E21 1 ビット一致
    if (head.flags & 8) != 0 && body.first() != Some(&b'{') {
        return verify_retouch_chunk_split_e21(&engine, head, fmt, w, h, val, body);
    }

    let params = if body.first() == Some(&b'{') {
        match serde_json::from_slice::<J>(body) {
            Ok(v) => v,
            Err(_) => return Ok(M23Outcome::Refused),
        }
    } else {
        build_retouch_params(head, w, h, body)
    };
    let expected_num = if body.first() == Some(&b'{') {
        None
    } else if head.aux0 % 7 == 2 {
        Some(Numeric::Float)
    } else if head.aux0 % 7 < 6 {
        Some(Numeric::Exact)
    } else {
        None
    };
    verify_paint_v2(&engine, head, fmt, val, params, expected_num)
}

/// ストリーミング修正 5 種を「単一ストローク」と「0 ダブ微小区間を含む 3 分割チャンク列」で比較し E21 1 ビット一致を確認する。
fn verify_retouch_chunk_split_e21(
    engine: &Engine,
    head: &M23ArgsHead,
    fmt: PixelFormat,
    w: u32,
    h: u32,
    val: Value,
    body: &[u8],
) -> Result<M23Outcome, EngineError> {
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let size = 4 + u16::from(at(0) % 13);
    let spacing = 25 + u16::from(at(1) % 80);
    let brush = SoftBrush {
        shape: if (at(2) & 1) == 0 {
            BrushShape::Circle
        } else {
            BrushShape::Square
        },
        size,
        hardness: at(3) % 101,
        spacing,
    };
    let strength = 1 + (at(4) % 100);
    let blend = SoftBlendMode::ALL[usize::from(head.aux1) % SoftBlendMode::ALL.len()];
    let kind = match head.aux0 % 5 {
        0 => RetouchKind::Smudge { strength },
        1 => RetouchKind::Clone {
            delta: IPoint {
                x: -3 * FIXED_SCALE,
                y: -2 * FIXED_SCALE,
            },
            flow: strength,
            blend,
        },
        2 => RetouchKind::DodgeBurn {
            kind: if (head.aux2 & 1) == 0 {
                DodgeBurnKind::Dodge
            } else {
                DodgeBurnKind::Burn
            },
            range: match (head.aux2 >> 1) % 3 {
                0 => ToneRange::Shadows,
                1 => ToneRange::Midtones,
                _ => ToneRange::Highlights,
            },
            exposure: strength,
        },
        3 => RetouchKind::Sponge {
            mode: if (head.aux2 & 1) == 0 {
                SpongeMode::Saturate
            } else {
                SpongeMode::Desaturate
            },
            flow: strength,
        },
        _ => RetouchKind::BlurSharpen {
            kind: if (head.aux2 & 1) == 0 {
                BlurSharpenKind::Blur
            } else {
                BlurSharpenKind::Sharpen
            },
            strength,
        },
    };
    // 5 点列：チャンク 2 を 1/256 px だけ進めた「0 ダブ微小区間」にして carry_rem / prev_dab 引き継ぎを突く
    let cx = i64::from((w / 4).max(1)) * FIXED_SCALE;
    let cy = i64::from((h / 4).max(1)) * FIXED_SCALE;
    let span = i64::from(w.min(h).saturating_sub(2).max(2)) * FIXED_SCALE / 2;
    let p0 = IPoint { x: cx, y: cy };
    let p1 = IPoint {
        x: cx + span / 2,
        y: cy + span / 4,
    };
    let p2 = IPoint {
        x: p1.x + 1,
        y: p1.y,
    }; // 微小区間（< MIN_DAB_STEP = 64 → 0 ダブ確定）
    let p3 = IPoint {
        x: cx + span,
        y: cy + span / 2,
    };
    let all_pts = vec![p0, p1, p2, p3];

    // チャンク 1 の後の carry_rem と直前ダブ位置を純整数 for_each_dab から厳密計算
    let step = kura_engine::paint::soft_brush::dab_step(brush);
    let mut last_dab = p0;
    let rem1 = kura_engine::paint::soft_brush::for_each_dab(
        &all_pts[0..2],
        step,
        0,
        false,
        &NoMonitor,
        |pt| {
            last_dab = pt;
            Ok(())
        },
    )?;
    let prev_after_1 = last_dab;
    let rem2 = kura_engine::paint::soft_brush::for_each_dab(
        &all_pts[1..3],
        step,
        rem1,
        true,
        &NoMonitor,
        |pt| {
            last_dab = pt;
            Ok(())
        },
    )?;
    let prev_after_2 = last_dab;
    let is_smudge = matches!(kind, RetouchKind::Smudge { .. });

    let single = PaintAction::Retouch {
        kind,
        brush,
        points: FixedPointList(all_pts.clone()),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
        frame: 0,
    };
    let c1 = PaintAction::Retouch {
        kind,
        brush,
        points: FixedPointList(all_pts[0..2].to_vec()),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
        frame: 0,
    };
    let c2 = PaintAction::Retouch {
        kind,
        brush,
        points: FixedPointList(all_pts[1..3].to_vec()),
        carry_rem: rem1,
        skip_first: true,
        prev_dab: is_smudge.then_some(prev_after_1),
        frame: 0,
    };
    let c3 = PaintAction::Retouch {
        kind,
        brush,
        points: FixedPointList(all_pts[2..4].to_vec()),
        carry_rem: rem2,
        skip_first: true,
        prev_dab: is_smudge.then_some(prev_after_2),
        frame: 0,
    };

    let p_single = json!({ "actions": [single] });
    let p_chunks = json!({ "actions": [c1, c2, c3] });
    let g_single = single_paint_graph(2, p_single.clone(), true);
    let g_chunks = single_paint_graph(2, p_chunks.clone(), true);
    let shapes = BTreeMap::from([(InputId(0), val.shape())]);
    let plan_s = match engine.compile(&g_single, &shapes) {
        Ok(p) => p,
        Err(_) => return Ok(M23Outcome::Refused),
    };
    if let Some(reason) = out_of_frozen_range(2, fmt, &p_single) {
        return Err(EngineError::Internal(format!(
            "チャンク分割検証で範囲外が受理: {reason}"
        )));
    }
    let plan_c = engine
        .compile(&g_chunks, &shapes)
        .map_err(EngineError::Invalid)?;
    let src = Digest([head.seed; 32]);
    let ins = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: val,
            source: src,
        },
    )]);
    let rs = engine.render(&plan_s, &ins, &NoMonitor)?;
    let rc = engine.render(&plan_c, &ins, &NoMonitor)?;
    if rs.outputs[0].value.digest()? != rc.outputs[0].value.digest()? {
        return Err(EngineError::Internal(format!(
            "修正チャンク分割（0 ダブ区間込み）が単一ストロークと 1 ビット不一致（{kind:?}, fmt={fmt:?}）"
        )));
    }
    Ok(M23Outcome::Passed)
}

/// 系統 4：`paint.actions` v1 の `Op::migrate(1)`（正当 v1 移行 vs v2 専用動作拒否）。
fn run_migrate_v1_case(head: &M23ArgsHead, body: &[u8]) -> Result<M23Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let fmt = head.pixel_format();
    let (w, h) = head.dims();
    let val = make_image(fmt, w, h, head.pattern, head.seed)?;
    let params = if body.first() == Some(&b'{') {
        match serde_json::from_slice::<J>(body) {
            Ok(v) => v,
            Err(_) => return Ok(M23Outcome::Refused),
        }
    } else {
        match head.aux0 % 5 {
            0 => {
                // 正当 v1 Stroke
                let col = if fmt == PixelFormat::Indexed8 {
                    json!({ "index": 1 })
                } else {
                    json!({ "rgba": [128, 128, 128, 255] })
                };
                json!({
                    "actions": [{
                        "type": "stroke",
                        "tool": "pen",
                        "color": col,
                        "blend": "replace",
                        "brush": { "shape": "circle", "size": 3 },
                        "pixelPerfect": false,
                        "frame": 0,
                        "points": serde_json::to_value(kura_engine::paint::PointList(vec![
                            IPoint { x: 0, y: 0 },
                            IPoint { x: i64::from(w.saturating_sub(1)), y: i64::from(h.saturating_sub(1)) },
                        ])).unwrap_or_else(|_| json!("")),
                    }]
                })
            }
            1 => {
                // 正当 v1 Fill
                let col = if fmt == PixelFormat::Indexed8 {
                    json!({ "index": 1 })
                } else {
                    json!({ "rgba": [64, 64, 64, 255] })
                };
                json!({
                    "actions": [{
                        "type": "fill",
                        "at": { "x": 0, "y": 0 },
                        "color": col,
                        "tolerance": 0,
                        "connectivity": "four",
                        "contiguous": true,
                        "frame": 0,
                    }]
                })
            }
            2 => build_soft_stroke_params(head, fmt, w, h, body), // v1 で v2 SoftStroke → UnknownVersion 拒否必須
            3 => build_gradient_params(head, fmt, w, h, body), // v1 で v2 Gradient → UnknownVersion 拒否必須
            _ => build_retouch_params(head, w, h, body), // v1 で v2 Retouch → UnknownVersion 拒否必須
        }
    };

    let structured = body.first() != Some(&b'{');
    let expect_v2_only_reject = structured && (head.aux0 % 5) >= 2;
    let g_v1 = single_paint_graph(1, params.clone(), true);
    let raw_v1 = serde_json::to_vec(&g_v1)
        .map_err(|e| EngineError::Internal(format!("v1 グラフ JSON 化失敗: {e}")))?;
    let loaded_v1 = match engine.load(&raw_v1) {
        Ok(g) => {
            if expect_v2_only_reject {
                return Err(EngineError::Internal(format!(
                    "paint.actions v1 の engine.load が v2 専用動作を受理しました (params={params})"
                )));
            }
            g
        }
        Err(EngineError::Invalid(issues)) => {
            if expect_v2_only_reject
                && !issues.0.iter().any(|i| i.code == IssueCode::UnknownVersion)
            {
                return Err(EngineError::Internal(format!(
                    "paint.actions v1 の v2 専用動作が UnknownVersion 以外で拒否されました (load issues={issues:?})"
                )));
            }
            return Ok(M23Outcome::Refused);
        }
        Err(EngineError::Limit(_)) => return Ok(M23Outcome::Refused),
        Err(e) => return Err(e),
    };
    let shapes = BTreeMap::from([(InputId(0), val.shape())]);
    let plan_v1 = match engine.compile(&loaded_v1, &shapes) {
        Ok(p) => p,
        Err(issues) => {
            if expect_v2_only_reject
                && !issues.0.iter().any(|i| i.code == IssueCode::UnknownVersion)
            {
                return Err(EngineError::Internal(format!(
                    "paint.actions v1 の v2 専用動作が UnknownVersion 以外で拒否されました (compile issues={issues:?})"
                )));
            }
            return Ok(M23Outcome::Refused);
        }
    };
    if let Some(reason) = out_of_frozen_range(1, fmt, &params) {
        return Err(EngineError::Internal(format!(
            "paint.actions v1 移行で範囲外／v2 専用動作が受理されました: {reason}"
        )));
    }
    let g_v2 = single_paint_graph(2, params, true);
    let plan_v2 = engine
        .compile(&g_v2, &shapes)
        .map_err(EngineError::Invalid)?;
    let ins = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: val,
            source: Digest([head.seed; 32]),
        },
    )]);
    let r1 = engine.render(&plan_v1, &ins, &NoMonitor)?;
    let r2 = engine.render(&plan_v2, &ins, &NoMonitor)?;
    if r1.outputs[0].value.digest()? != r2.outputs[0].value.digest()? {
        return Err(EngineError::Internal(
            "paint.actions v1 移行描画が v2 描画と 1 ビット一致しません".into(),
        ));
    }
    Ok(M23Outcome::Passed)
}

/// 系統 5：`EditSession::preview_continue_if` ランダム編集列（`merge == None`・`created` 引き継ぎ・
/// `same_content(head)` 仮値消去・エラー無汚染・E4 描画一致）。
fn run_preview_continue_session_case(
    head: &M23ArgsHead,
    body: &[u8],
) -> Result<M23Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let w = 8 + u32::from(head.w % 12);
    let h = 8 + u32::from(head.h % 12);
    let val = make_image(PixelFormat::Rgba8, w, h, head.pattern % 2, head.seed)?;
    let shapes = BTreeMap::from([(InputId(0), val.shape())]);
    let base_graph = single_paint_graph(2, json!({ "actions": [] }), true);
    let mut session = EditSession::open(
        &engine,
        &base_graph,
        Digest([head.seed; 32]),
        HistoryLimits::default(),
    )?;
    let mut saw_refused = false;
    let mut saw_passed = false;
    let mut used_continue = false;

    let stroke_val = |k: usize, bad: bool| -> J {
        if bad {
            json!({
                "type": "softStroke",
                "tool": "brush",
                "color": { "rgba": [255, 0, 0, 255] },
                "blend": "normal",
                "brush": { "shape": "circle", "size": 0, "hardness": 50, "spacing": 15 },
                "flow": 50,
                "opacity": 80,
                "frame": 0,
                "points": "",
            })
        } else {
            let x = i64::from((k as u32 * 3) % w) * FIXED_SCALE;
            let y = i64::from((k as u32 * 5) % h) * FIXED_SCALE;
            serde_json::to_value(PaintAction::SoftStroke {
                tool: SoftTool::Brush,
                color: Some(PaintColor::Rgba([(k * 31) as u8, 120, 200, 255])),
                blend: SoftBlendMode::Normal,
                brush: SoftBrush {
                    shape: BrushShape::Circle,
                    size: 4,
                    hardness: 50,
                    spacing: 25,
                },
                flow: 70,
                opacity: 90,
                frame: 0,
                points: FixedPointList(vec![IPoint { x, y }]),
            })
            .unwrap_or_else(|_| json!({}))
        }
    };

    let steps = body.len().clamp(1, 24);
    for idx in 0..steps {
        let op = body
            .get(idx)
            .copied()
            .unwrap_or(head.aux0.wrapping_add(idx as u8));
        let target_paint = session
            .current()
            .nodes()
            .filter(|n| n.op == "paint.actions")
            .last()
            .map(|n| n.id);
        let prev_rev = session.rev();
        let prev_prov = session.is_provisional();
        let prev_json = session.current().to_canonical_json()?;

        match op % 8 {
            0 | 1 => {
                // preview_continue_if（正常追記）
                let Some(nid) = target_paint else { continue };
                let edit = Edit::AppendItems {
                    node: nid,
                    field: "actions".into(),
                    items: vec![stroke_val(idx, false)],
                };
                let r = session.preview_continue_if(&engine, edit, |snap| {
                    engine
                        .compile_snapshot(snap, &shapes, None)
                        .map(|_| ())
                        .map_err(EngineError::Invalid)
                });
                match r {
                    Ok((_rev, ())) => {
                        saw_passed = true;
                        let cur_json = session.current().to_canonical_json()?;
                        let head_json = session.head().to_canonical_json()?;
                        if cur_json != head_json && !session.is_provisional() {
                            return Err(EngineError::Internal(
                                "preview_continue_if 後に provisional になっていません".into(),
                            ));
                        }
                        used_continue = session.is_provisional();
                    }
                    Err(e) if is_refusable_error(&e) => {
                        saw_refused = true;
                        if session.rev() != prev_rev
                            || session.is_provisional() != prev_prov
                            || session.current().to_canonical_json()? != prev_json
                        {
                            return Err(EngineError::Internal(
                                "preview_continue_if 拒否時にセッションが汚染されました".into(),
                            ));
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
            2 => {
                // preview_continue_if（不正動作で拒否 → セッション無汚染検証）
                let Some(nid) = target_paint else { continue };
                let edit = Edit::AppendItems {
                    node: nid,
                    field: "actions".into(),
                    items: vec![stroke_val(idx, true)],
                };
                let r = session.preview_continue_if(&engine, edit, |snap| {
                    engine
                        .compile_snapshot(snap, &shapes, None)
                        .map(|_| ())
                        .map_err(EngineError::Invalid)
                });
                match r {
                    Ok(_) => {
                        return Err(EngineError::Internal(
                            "不正な SoftStroke(size=0) が preview_continue_if で受理されました"
                                .into(),
                        ));
                    }
                    Err(e) if is_refusable_error(&e) => {
                        saw_refused = true;
                        if session.rev() != prev_rev
                            || session.is_provisional() != prev_prov
                            || session.current().to_canonical_json()? != prev_json
                        {
                            return Err(EngineError::Internal(
                                "preview_continue_if 失敗時にセッションが汚染されました".into(),
                            ));
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
            3 => {
                // preview_continue_if で新規 paint.actions 追加 → created 引き継ぎ確認
                let edit = Edit::AddNode {
                    at: session.current().nodes().count(),
                    op: "paint.actions".into(),
                    v: 2,
                    params: json!({ "actions": [] }),
                    seed: Some(idx as u64),
                    extra_inputs: Vec::new(),
                };
                let r = session.preview_continue_if(&engine, edit, |snap| {
                    engine
                        .compile_snapshot(snap, &shapes, None)
                        .map(|_| ())
                        .map_err(EngineError::Invalid)
                });
                match r {
                    Ok(_) => {
                        saw_passed = true;
                        used_continue = session.is_provisional();
                    }
                    Err(e) if is_refusable_error(&e) => {
                        saw_refused = true;
                        if session.rev() != prev_rev
                            || session.is_provisional() != prev_prov
                            || session.current().to_canonical_json()? != prev_json
                        {
                            return Err(EngineError::Internal(
                                "preview_continue_if(AddNode) 拒否時にセッションが汚染されました"
                                    .into(),
                            ));
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
            4 => {
                // preview_continue_if で新規ノード削除（created 除外および head 復元時の same_content(head) 仮値消去）
                if session.current().nodes().count() > 1
                    && let Some(last) = session.current().nodes().last().map(|n| n.id)
                {
                    let r = session.preview_continue_if(
                        &engine,
                        Edit::RemoveNode { node: last },
                        |snap| {
                            engine
                                .compile_snapshot(snap, &shapes, None)
                                .map(|_| ())
                                .map_err(EngineError::Invalid)
                        },
                    );
                    match r {
                        Ok((rev, ())) => {
                            saw_passed = true;
                            if session.current().to_canonical_json()?
                                == session.head().to_canonical_json()?
                            {
                                if session.is_provisional() || rev != session.head_rev() {
                                    return Err(EngineError::Internal(
                                        "same_content(head) 時に provisional が消去されませんでした"
                                            .into(),
                                    ));
                                }
                                used_continue = false;
                            } else {
                                used_continue = session.is_provisional();
                            }
                        }
                        Err(e) if is_refusable_error(&e) => {
                            saw_refused = true;
                            if session.rev() != prev_rev
                                || session.is_provisional() != prev_prov
                                || session.current().to_canonical_json()? != prev_json
                            {
                                return Err(EngineError::Internal(
                                    "preview_continue_if(RemoveNode) 拒否時にセッションが汚染されました"
                                        .into(),
                                ));
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            5 => {
                // commit_preview（Step または Merge）：preview_continue_if 経由時は merge == None で履歴が 1 操作増える
                if session.is_provisional() {
                    let len_before = session.history_len();
                    let can_grow = len_before < session.limits().max_steps && !session.can_redo();
                    let mode = if (op & 8) == 0 {
                        CommitMode::Step
                    } else {
                        CommitMode::Merge
                    };
                    let committed = session.commit_preview(mode)?;
                    if used_continue && can_grow && session.history_len() != len_before + 1 {
                        return Err(EngineError::Internal(format!(
                            "preview_continue_if 経由の commit_preview({mode:?}) で merge=None が維持されませんでした（len {} -> {}）",
                            len_before,
                            session.history_len()
                        )));
                    }
                    used_continue = false;
                    saw_passed = true;
                    // created に記録されたノードは確定後グラフに実在すること
                    if let Some(cid) = committed.created
                        && !session.current().nodes().any(|n| n.id == cid)
                    {
                        return Err(EngineError::Internal(format!(
                            "commit_preview の created {:?} が確定後グラフに存在しません",
                            cid
                        )));
                    }
                }
            }
            6 => {
                // cancel_preview（head へ完全復元）
                let head_before = session.head().to_canonical_json()?;
                let _ = session.cancel_preview();
                used_continue = false;
                if session.is_provisional() || session.current().to_canonical_json()? != head_before
                {
                    return Err(EngineError::Internal(
                        "cancel_preview が head を正確に復元しませんでした".into(),
                    ));
                }
                saw_passed = true;
            }
            _ => {
                // undo / redo
                if (op & 8) == 0 {
                    let _ = session.undo();
                } else {
                    let _ = session.redo();
                }
                used_continue = false;
                saw_passed = true;
            }
        }
    }

    // E4：最終グラフを compile_snapshot 経路と新規 Engine::compile＋render で比較し 1 ビット一致
    let plan_snap = engine
        .compile_snapshot(session.current(), &shapes, None)
        .map_err(EngineError::Invalid)?;
    let fresh = fuzz_engine()?;
    let final_json = session.current().to_canonical_json()?;
    let reloaded = fresh.load(&final_json)?;
    let plan_fresh = fresh
        .compile(&reloaded, &shapes)
        .map_err(EngineError::Invalid)?;
    let ins = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: val,
            source: Digest([head.seed; 32]),
        },
    )]);
    let r_snap = engine.render(&plan_snap, &ins, &NoMonitor)?;
    let r_fresh = fresh.render(&plan_fresh, &ins, &NoMonitor)?;
    if r_snap.outputs[0].value.digest()? != r_fresh.outputs[0].value.digest()? {
        return Err(EngineError::Internal(
            "preview_continue_if セッション最終状態が新規 compile と 1 ビット一致しません".into(),
        ));
    }

    if saw_refused && !saw_passed {
        Ok(M23Outcome::Refused)
    } else {
        Ok(M23Outcome::Passed)
    }
}

/// 1 入力の検査本体（種検証テスト・[`fuzz_m23_args`] の両方から呼ぶ）。
pub fn m23_args_case(data: &[u8]) -> Result<M23Outcome, EngineError> {
    let head = M23ArgsHead::read(data);
    let body = data.get(M23_ARGS_HEADER..).unwrap_or(&[]);
    match head.case() {
        M23Case::SoftStroke => run_soft_stroke_case(&head, body),
        M23Case::Gradient => run_gradient_case(&head, body),
        M23Case::Retouch => run_retouch_case(&head, body),
        M23Case::MigrateV1 => run_migrate_v1_case(&head, body),
        M23Case::PreviewContinueSession => run_preview_continue_session_case(&head, body),
    }
}

/// ファズの入口（`fuzz/fuzz_targets/m23_args.rs` および `tests/fuzz_smoke.rs`）。
pub fn fuzz_m23_args(data: &[u8]) -> Result<(), String> {
    let r = super::catch_own_panic(|| m23_args_case(data));
    match r {
        Err(at) => Err(format!("m23_args: 自前のコードの panic（{at}）")),
        Ok(Err(EngineError::Internal(m))) => Err(format!("m23_args: {m}")),
        Ok(Err(e)) => Err(format!("m23_args: 想定外エラー {e}")),
        Ok(Ok(_)) => Ok(()),
    }
}

/// 全 5 系統（柔らかいブラシ／消しゴム全 15 モード・グラデーション 3 種＆32 点＆同位置ハードステップ・
/// 修正 6 種＆チャンク分割 E21＆`Heal` トポロジ＆`MAX_HEAL_BBOX_AREA`・`Op::migrate(1)`・
/// `EditSession::preview_continue_if`）で `Passed` と `Refused` の両側へ届くシードを返す。
pub fn m23_args_seeds() -> Result<Vec<Vec<u8>>, EngineError> {
    let mut seeds = Vec::new();
    let push_json = |seeds: &mut Vec<Vec<u8>>, head: M23ArgsHead, j: &J| {
        let mut buf = head.bytes().to_vec();
        if let Ok(s) = serde_json::to_vec(j) {
            buf.extend_from_slice(&s);
        }
        seeds.push(buf);
    };
    let push_raw = |seeds: &mut Vec<Vec<u8>>, head: M23ArgsHead, raw: &[u8]| {
        let mut buf = head.bytes().to_vec();
        buf.extend_from_slice(raw);
        seeds.push(buf);
    };

    let pts2 = FixedPointList(vec![
        IPoint {
            x: 2 * FIXED_SCALE,
            y: 2 * FIXED_SCALE,
        },
        IPoint {
            x: 9 * FIXED_SCALE,
            y: 7 * FIXED_SCALE,
        },
    ]);
    let pts2_j = serde_json::to_value(&pts2)
        .map_err(|e| EngineError::Internal(format!("種点列の変換に失敗: {e}")))?;

    // 1. SoftStroke：全 15 合成モード × ブラシ／消しゴム × 全 9 形式 × 複数タイル 260×260 ＋ 拒否境界
    for (idx, mode) in SOFT_BLEND_MODES.iter().enumerate() {
        let fmt_idx = (idx % 8) as u8; // Indexed8 以外の 8 形式
        let is_gray = fmt_idx >= 4;
        let col = if is_gray {
            [180, 180, 180, 220]
        } else {
            [200, 90, 50, 220]
        };
        push_json(
            &mut seeds,
            M23ArgsHead {
                case: M23Case::SoftStroke.code(),
                fmt: fmt_idx,
                w: 12,
                h: 10,
                pattern: (idx % 6) as u8,
                seed: (idx as u8).wrapping_mul(13),
                region: idx as u8,
                flags: if idx == 0 { 4 } else { 0 }, // idx=0 で 260×260 複数タイル境界
                ..M23ArgsHead::default()
            },
            &json!({
                "actions": [{
                    "type": "softStroke",
                    "tool": "brush",
                    "color": { "rgba": col },
                    "blend": mode,
                    "brush": {
                        "shape": if idx % 2 == 0 { "circle" } else { "square" },
                        "size": if idx == 0 { 16 } else { 1 + (idx % 9) },
                        "hardness": if idx % 3 == 0 { 100 } else { 50 },
                        "spacing": 15,
                    },
                    "flow": 60,
                    "opacity": 80,
                    "frame": 0,
                    "points": pts2_j,
                }]
            }),
        );
    }
    // 柔らかい消しゴム（Rgba8 正常・Rgb8 拒否・Indexed8 拒否・size=0 拒否）
    for (fmt_idx, size) in [(1u8, 6u16), (0, 6), (8, 6), (1, 0)] {
        push_json(
            &mut seeds,
            M23ArgsHead {
                case: M23Case::SoftStroke.code(),
                fmt: fmt_idx,
                w: 10,
                h: 10,
                ..M23ArgsHead::default()
            },
            &json!({
                "actions": [{
                    "type": "softStroke",
                    "tool": "eraser",
                    "color": null,
                    "blend": "normal",
                    "brush": { "shape": "circle", "size": size, "hardness": 50, "spacing": 15 },
                    "flow": 70,
                    "opacity": 100,
                    "frame": 0,
                    "points": pts2_j,
                }]
            }),
        );
    }

    // 2. Gradient：線形・円形・角度（ディザ ON/OFF・3 点同位置ハードステップ・32 点）＋ 拒否（Indexed8 / 1 ストップ / 逆順）
    for (kidx, kind) in ["linear", "radial", "angular"].iter().enumerate() {
        push_json(
            &mut seeds,
            M23ArgsHead {
                case: M23Case::Gradient.code(),
                fmt: (kidx as u8) % 4,
                w: 12,
                h: 10,
                pattern: kidx as u8,
                seed: 21 + kidx as u8,
                ..M23ArgsHead::default()
            },
            &json!({
                "actions": [{
                    "type": "gradient",
                    "kind": kind,
                    "start": { "x": 256, "y": 256 },
                    "end": { "x": 2048, "y": 1792 },
                    "stops": [
                        { "pos": 0, "color": [10, 20, 30, 255] },
                        { "pos": 32768, "color": [120, 180, 240, 200] },
                        { "pos": 32768, "color": [240, 80, 40, 255] },
                        { "pos": 65535, "color": [250, 245, 240, 255] },
                    ],
                    "opacity": 90,
                    "blend": "overlay",
                    "dither": kidx % 2 == 0,
                    "frame": 0,
                }]
            }),
        );
    }
    // Gradient 32 点正常＋1 ストップ拒否＋Indexed8 拒否
    let stops32: Vec<GradientStop> = (0..32u32)
        .map(|i| GradientStop {
            pos: ((i * 65_535) / 31) as u16,
            color: [(i * 8) as u8, (255 - i * 8) as u8, 128, 255],
        })
        .collect();
    push_json(
        &mut seeds,
        M23ArgsHead {
            case: M23Case::Gradient.code(),
            fmt: 1,
            w: 10,
            h: 10,
            ..M23ArgsHead::default()
        },
        &json!({
            "actions": [PaintAction::Gradient {
                kind: GradientKind::Linear,
                start: IPoint { x: 0, y: 0 },
                end: IPoint { x: 2560, y: 2560 },
                stops: stops32,
                opacity: 100,
                blend: SoftBlendMode::Normal,
                dither: true,
                frame: 0,
            }]
        }),
    );
    push_raw(
        &mut seeds,
        M23ArgsHead {
            case: M23Case::Gradient.code(),
            fmt: 8, // Indexed8 拒否
            aux0: 0,
            w: 8,
            h: 8,
            ..M23ArgsHead::default()
        },
        &[1, 1, 8, 8, 2, 1, 10, 20, 30, 255],
    );
    push_raw(
        &mut seeds,
        M23ArgsHead {
            case: M23Case::Gradient.code(),
            fmt: 1,
            aux0: 0,
            w: 8,
            h: 8,
            ..M23ArgsHead::default()
        },
        &[1, 1, 8, 8, 1, 1], // 1 ストップ拒否
    );

    // 3. Retouch：修正 6 種（正常・チャンク分割 E21 5 種・Heal 透明隣接 Neumann／狭ネック／孤立島・MAX_HEAL_BBOX_AREA 通過＆拒否・不正 skipFirst）
    for tool_idx in 0..6u8 {
        push_raw(
            &mut seeds,
            M23ArgsHead {
                case: M23Case::Retouch.code(),
                fmt: 1, // Rgba8
                w: 16,
                h: 16,
                pattern: if tool_idx == 2 { 2 } else { 0 }, // Heal は透明隣接 Neumann
                seed: 40 + tool_idx,
                aux0: tool_idx,
                aux1: 0,
                aux2: 0,
                aux3: 0,
                ..M23ArgsHead::default()
            },
            &[0, 4, 1, 2, 2, 3, 2, 0, 2, 4, 4, 10, 10],
        );
    }
    // Heal 狭ネック（pattern=3）＆孤立島（pattern=4）＆Source モード
    for (pat, aux2) in [(3u8, 0u8), (4, 0), (2, 1)] {
        push_raw(
            &mut seeds,
            M23ArgsHead {
                case: M23Case::Retouch.code(),
                fmt: 1,
                w: 10,
                h: 10,
                pattern: pat,
                seed: 55 + pat,
                aux0: 2, // Heal
                aux2,
                ..M23ArgsHead::default()
            },
            &[0, 4, 1, 2, 2, 4, 4, 0, 2, 12, 12, 16, 16],
        );
    }
    // チャンク分割 E21 1 ビット一致（5 種すべて）
    for tool_idx in 0..5u8 {
        push_raw(
            &mut seeds,
            M23ArgsHead {
                case: M23Case::Retouch.code(),
                fmt: 1,
                w: 16,
                h: 16,
                pattern: 0,
                seed: 70 + tool_idx,
                flags: 8, // bit 3: チャンク分割 E21
                aux0: tool_idx,
                ..M23ArgsHead::default()
            },
            &[2, 5, 0, 50, 60],
        );
    }
    // MAX_HEAL_BBOX_AREA 通過（aux0=1）＆TooLarge 拒否（aux0=0）
    for aux0 in [0u8, 1u8] {
        push_raw(
            &mut seeds,
            M23ArgsHead {
                case: M23Case::Retouch.code(),
                fmt: 1,
                flags: 16, // bit 4: MAX_HEAL_BBOX_AREA
                aux0,
                ..M23ArgsHead::default()
            },
            &[],
        );
    }
    // Retouch 拒否境界（Heal で skipFirst=true・Sponge で Gray8）
    push_raw(
        &mut seeds,
        M23ArgsHead {
            case: M23Case::Retouch.code(),
            fmt: 4, // Gray8 で Sponge 拒否
            w: 12,
            h: 12,
            aux0: 4, // Sponge
            ..M23ArgsHead::default()
        },
        &[0, 3, 1, 2, 2, 0, 0, 0, 2, 4, 4, 8, 8],
    );
    push_raw(
        &mut seeds,
        M23ArgsHead {
            case: M23Case::Retouch.code(),
            fmt: 1,
            w: 12,
            h: 12,
            aux0: 2, // Heal + skipFirst=true 拒否
            aux3: 1,
            ..M23ArgsHead::default()
        },
        &[0, 3, 1, 2, 2, 0, 0, 0, 2, 4, 4, 8, 8],
    );

    // 4. Op::migrate(1)（正当 v1 Stroke / Fill ＋ v2 専用 SoftStroke / Gradient / Retouch の UnknownVersion 拒否）
    for aux0 in 0..5u8 {
        push_raw(
            &mut seeds,
            M23ArgsHead {
                case: M23Case::MigrateV1.code(),
                fmt: 1,
                w: 10,
                h: 10,
                seed: 80 + aux0,
                aux0,
                ..M23ArgsHead::default()
            },
            &[0, 3, 1, 2, 80, 90, 100, 255, 2, 2, 2, 2, 2, 6, 6],
        );
    }

    // 5. EditSession::preview_continue_if（正常確定・取り消し・same_content(head) 消去 ＋ 拒否のみ列）
    push_raw(
        &mut seeds,
        M23ArgsHead {
            case: M23Case::PreviewContinueSession.code(),
            w: 6,
            h: 6,
            seed: 91,
            ..M23ArgsHead::default()
        },
        &[0, 1, 3, 4, 0, 5, 7, 15, 0, 6],
    );
    push_raw(
        &mut seeds,
        M23ArgsHead {
            case: M23Case::PreviewContinueSession.code(),
            w: 6,
            h: 6,
            seed: 92,
            ..M23ArgsHead::default()
        },
        &[2], // 不正追記拒否のみ → Refused 到達
    );

    Ok(seeds)
}

const _: () = assert!(SOFT_BLEND_MODES.len() == SoftBlendMode::ALL.len());
