//! ファズの対象 `m22_args`（M22 段 7。`fuzz/` の cargo-fuzz と `tests/fuzz_smoke.rs` の `m22_args`）：
//! M22 段 1 で導入した `layer.blend` v2（全 20 合成モード × 3 `composite`［`over`/`atop`/`mix`］× 全 9 画素形式
//! × オフセット × マスク）・`Op::migrate(1)`（v1 正当移行 vs v2 専用キー `UnknownVersion` 拒否）・スキーマ 5 非描画
//! `NodeMeta`（`name` 128 文字／512 バイト／制御文字・`locked`・`role`・空正規化・`Edit::SetNodeMeta` の
//! `Engine::delta == Area::Empty`）・`Edit::SetMultiParams`（原子的複数ノード更新・重複拒否・無汚染ロールバック）を
//! 構造化入力および生 JSON の両面から網羅検査する。
//!
//! 入力の並び：
//! - 先頭 12 バイト（[`M22ArgsHead`]）：検査種別（[`M22Case`]）・`base`/`top` 各 9 画素形式・幅/高さ（1〜24 px、
//!   および `flags & 4` で複数タイル角境界 `260×260`）・絵柄・シード・切り出し矩形・フラグ・マスク種別・予備バイト。
//! - 残り：本文が `{` で始まれば引数の JSON テキストそのもの、そうでなければ構造化バイト列から JSON／メタデータ／
//!   複数更新を組み立てる。

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use rand_chacha::rand_core::Rng;

use kura_engine::determinism;
use kura_engine::digest::Digest;
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, LayerRole,
    MAX_NODE_META_NAME_BYTES, MAX_NODE_META_NAME_CHARS, Node, NodeId, NodeMeta, OutputId,
    OutputSpec, PortRef, RULES, SCHEMA,
};
use kura_engine::error::{EngineError, IssueCode};
use kura_engine::geom::{COORD_LIMIT, IRect, coord_ok};
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::op::Op;
use kura_engine::ops::layer::blend::{Blend, LayerBlendMode};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::Area;
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits, NodeParamUpdate};
use kura_engine::shape::{Dim, Shape};
use kura_engine::value::{Image, ImageMeta, Palette, PixelFormat, Raster, Value};

/// 見出しのバイト数。
pub const M22_ARGS_HEADER: usize = 12;

/// ファズで使うエンジンの上限（`260×260` の複数タイル角境界を収める）。
const FUZZ_MAX_DIM: u64 = 512;
const FUZZ_MAX_PIXELS: u64 = 512 * 512;

/// `layer.blend` v2 の全 20 合成モード JSON 名。
pub const BLEND_MODES_V2: [&str; 20] = [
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
    "softLight",
    "hardLight",
    "difference",
    "exclusion",
    "subtract",
    "divide",
    "hue",
    "saturation",
    "color",
    "luminosity",
];

/// `layer.blend` v2 の全 3 合成方式 JSON 名。
pub const COMPOSITE_MODES_V2: [&str; 3] = ["over", "atop", "mix"];

/// `LayerRole` の全 7 種。
const ALL_ROLES: [LayerRole; 7] = [
    LayerRole::Pixel,
    LayerRole::Image,
    LayerRole::Adjustment,
    LayerRole::IsolatedGroup,
    LayerRole::PassThroughGroup,
    LayerRole::ClippedBase,
    LayerRole::Background,
];

/// `m22_args` の検査対象 4 系統。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum M22Case {
    /// `layer.blend` v2（全 20 モード × 3 `composite` × 全 9 形式 × オフセット × マスク × `AtMost` × 複数タイル角）。
    BlendV2,
    /// `layer.blend` v1 の `Op::migrate(1)`（正当移行の v2 1 ビット一致 vs v2 専用キー `UnknownVersion` 拒否）。
    MigrateV1,
    /// スキーマ 5 非描画 `NodeMeta`（境界・制御文字・空正規化）と `Edit::SetNodeMeta`（`delta == Area::Empty`・0 ミス）。
    NodeMetaSession,
    /// `Edit::SetMultiParams`（原子的複数ノード×複数キー更新・重複拒否・失敗時無汚染ロールバック）。
    SetMultiParamsSession,
}

impl M22Case {
    /// 全 4 系統。
    pub const ALL: [Self; 4] = [
        Self::BlendV2,
        Self::MigrateV1,
        Self::NodeMetaSession,
        Self::SetMultiParamsSession,
    ];

    /// 番号から系統を選ぶ。
    pub fn from_byte(b: u8) -> Self {
        Self::ALL[usize::from(b) % Self::ALL.len()]
    }

    /// 種生成用の番号。
    pub fn code(self) -> u8 {
        match self {
            Self::BlendV2 => 0,
            Self::MigrateV1 => 1,
            Self::NodeMetaSession => 2,
            Self::SetMultiParamsSession => 3,
        }
    }

    /// 診断用ラベル。
    pub fn name(self) -> &'static str {
        match self {
            Self::BlendV2 => "layer.blend/v2",
            Self::MigrateV1 => "layer.blend/v1-migrate",
            Self::NodeMetaSession => "schema5/node-meta",
            Self::SetMultiParamsSession => "session/set-multi-params",
        }
    }
}

/// 入力先頭 12 バイトの見出し。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct M22ArgsHead {
    /// 検査系統（[`M22Case::from_byte`]）。
    pub case: u8,
    /// `base` の画素形式（全 9 形式）。
    pub fmt_base: u8,
    /// `top` の画素形式（全 9 形式）。
    pub fmt_top: u8,
    /// 幅（1〜24 px。複数タイル時は 260）。
    pub w: u8,
    /// 高さ（1〜24 px。複数タイル時は 260）。
    pub h: u8,
    /// 絵柄種別（乱数・全ゼロ `Tile::Zero`・全最大・Straight Alpha グラデ・市松）。
    pub pattern: u8,
    /// 乱数種。
    pub seed: u8,
    /// 切り出し矩形の選択。
    pub region: u8,
    /// bit 0: `top` を別サイズにする、bit 1: `enabled = false` パススルー、
    /// bit 2: 複数タイル角境界 `260×260`（`(flags & 0x74) == 0x04` で低頻度発火）、
    /// bit 3: `Dim::AtMost` 曖昧サイズ検証（`image.trim_alpha` 経由で `mix` の `BadInput` 境界を踏む）。
    pub flags: u8,
    /// マスクモード（0: なし、1: `Gray8` 同サイズ、2: `Gray16` 小サイズ、3: `Gray8` 全ゼロ、4: 不正 `Rgb8`）。
    pub mask_mode: u8,
    /// 補助バイト 0。
    pub aux0: u8,
    /// 補助バイト 1。
    pub aux1: u8,
}

impl M22ArgsHead {
    /// 先頭 12 バイトから読む（足りないバイトは 0）。
    pub fn read(data: &[u8]) -> Self {
        let g = |i: usize| data.get(i).copied().unwrap_or(0);
        Self {
            case: g(0),
            fmt_base: g(1),
            fmt_top: g(2),
            w: g(3),
            h: g(4),
            pattern: g(5),
            seed: g(6),
            region: g(7),
            flags: g(8),
            mask_mode: g(9),
            aux0: g(10),
            aux1: g(11),
        }
    }

    /// 12 バイトへ詰める。
    pub fn bytes(&self) -> [u8; M22_ARGS_HEADER] {
        [
            self.case,
            self.fmt_base,
            self.fmt_top,
            self.w,
            self.h,
            self.pattern,
            self.seed,
            self.region,
            self.flags,
            self.mask_mode,
            self.aux0,
            self.aux1,
        ]
    }

    /// 検査系統を返す。
    pub fn case(&self) -> M22Case {
        M22Case::from_byte(self.case)
    }

    fn format_of(code: u8) -> PixelFormat {
        PixelFormat::ALL[usize::from(code) % PixelFormat::ALL.len()]
    }

    fn multi_tile(&self) -> bool {
        (self.flags & 0x74) == 0x04 && matches!(self.case(), M22Case::BlendV2 | M22Case::MigrateV1)
    }

    fn dims(&self) -> (u32, u32) {
        if self.multi_tile() {
            (260, 260)
        } else {
            ((u32::from(self.w) % 24) + 1, (u32::from(self.h) % 24) + 1)
        }
    }
}

/// 1 回のファズ結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum M22Outcome {
    /// 有効入力として実行・全不変条件を通過した。
    Passed,
    /// 不正入力として想定どおり安全に拒否された。
    Refused,
}

fn palette16(pattern: u8) -> Palette {
    let mut colors = Vec::with_capacity(16);
    for i in 0..16u8 {
        let a = if i == 0 && (pattern & 1) != 0 {
            0
        } else if i == 1 && (pattern & 2) != 0 {
            128
        } else {
            255
        };
        colors.push([
            i.wrapping_mul(17),
            i.wrapping_mul(37).wrapping_add(40),
            255u8.saturating_sub(i.wrapping_mul(15)),
            a,
        ]);
    }
    Palette { colors }
}

fn build_image(
    fmt: PixelFormat,
    w: u32,
    h: u32,
    pattern: u8,
    seed: u8,
) -> Result<Value, EngineError> {
    let palette = (fmt == PixelFormat::Indexed8).then(|| palette16(pattern));
    if pattern % 5 == 1 {
        let px = Raster::zeroed(w, h, fmt, palette)?;
        return Ok(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        })));
    }
    if w > 64 || h > 64 {
        // 複数タイル（260×260）はタイル境界 [248..260] に非ゼロ画素を置き、角タイル (1,1) の疎／密両経路を踏む
        let bpp = fmt.bytes_per_pixel();
        let mut px = Raster::zeroed(w, h, fmt, palette)?;
        let mut rng = determinism::rng_stream(u64::from(seed), u64::from(pattern) + 2201);
        for ty in 0..px.tiles_y() {
            for tx in 0..px.tiles_x() {
                if pattern % 5 == 2 && tx == 1 && ty == 1 {
                    continue;
                }
                let tr = px.tile_rect(tx, ty);
                let tw = tr.w as usize;
                let th = tr.h as usize;
                let tile = px.try_tile_mut(tx, ty)?;
                for y in 0..th {
                    if y >= 10 && y < th.saturating_sub(10) {
                        continue;
                    }
                    for x in 0..tw {
                        if x >= 10 && x < tw.saturating_sub(10) {
                            continue;
                        }
                        let off = (y * tw + x) * bpp;
                        for b in 0..bpp {
                            let v = (rng.next_u32() & 0xFF) as u8;
                            tile[off + b] = if fmt == PixelFormat::Indexed8 {
                                v & 0x0F
                            } else {
                                v
                            };
                        }
                    }
                }
            }
        }
        return Ok(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        })));
    }

    let bpp = fmt.bytes_per_pixel();
    let mut raw = vec![0u8; (w as usize) * (h as usize) * bpp];
    let mut rng = determinism::rng_stream(u64::from(seed), u64::from(pattern) + 221);
    match pattern % 5 {
        0 => {
            for b in &mut raw {
                let v = (rng.next_u32() & 0xFF) as u8;
                *b = if fmt == PixelFormat::Indexed8 {
                    v & 0x0F
                } else {
                    v
                };
            }
        }
        2 => {
            raw.fill(if fmt == PixelFormat::Indexed8 {
                15
            } else {
                255
            });
        }
        3 => {
            for y in 0..h {
                for x in 0..w {
                    let off = ((y * w + x) as usize) * bpp;
                    let gx = if w > 1 { (x * 255) / (w - 1) } else { 128 } as u8;
                    let gy = if h > 1 { (y * 255) / (h - 1) } else { 128 } as u8;
                    let a = match (x + y) % 3 {
                        0 => 0,
                        1 => 128,
                        _ => 255,
                    };
                    match fmt {
                        PixelFormat::Indexed8 => raw[off] = (gx >> 4).min(15),
                        PixelFormat::Gray8 => raw[off] = gx,
                        PixelFormat::GrayA8 => {
                            raw[off] = gx;
                            raw[off + 1] = a;
                        }
                        PixelFormat::Rgb8 => {
                            raw[off] = gx;
                            raw[off + 1] = gy;
                            raw[off + 2] = gx ^ gy;
                        }
                        PixelFormat::Rgba8 => {
                            raw[off] = gx;
                            raw[off + 1] = gy;
                            raw[off + 2] = gx ^ gy;
                            raw[off + 3] = a;
                        }
                        PixelFormat::Gray16 => {
                            raw[off..off + 2].copy_from_slice(&(u16::from(gx) * 257).to_le_bytes());
                        }
                        PixelFormat::GrayA16 => {
                            raw[off..off + 2].copy_from_slice(&(u16::from(gx) * 257).to_le_bytes());
                            raw[off + 2..off + 4]
                                .copy_from_slice(&(u16::from(a) * 257).to_le_bytes());
                        }
                        PixelFormat::Rgb16 => {
                            raw[off..off + 2].copy_from_slice(&(u16::from(gx) * 257).to_le_bytes());
                            raw[off + 2..off + 4]
                                .copy_from_slice(&(u16::from(gy) * 257).to_le_bytes());
                            raw[off + 4..off + 6]
                                .copy_from_slice(&(u16::from(gx ^ gy) * 257).to_le_bytes());
                        }
                        PixelFormat::Rgba16 => {
                            raw[off..off + 2].copy_from_slice(&(u16::from(gx) * 257).to_le_bytes());
                            raw[off + 2..off + 4]
                                .copy_from_slice(&(u16::from(gy) * 257).to_le_bytes());
                            raw[off + 4..off + 6]
                                .copy_from_slice(&(u16::from(gx ^ gy) * 257).to_le_bytes());
                            raw[off + 6..off + 8]
                                .copy_from_slice(&(u16::from(a) * 257).to_le_bytes());
                        }
                    }
                }
            }
        }
        _ => {
            for y in 0..h {
                for x in 0..w {
                    let off = ((y * w + x) as usize) * bpp;
                    let v = if (x + y) % 2 == 0 {
                        0
                    } else if fmt == PixelFormat::Indexed8 {
                        15
                    } else {
                        255
                    };
                    raw[off..off + bpp].fill(v);
                }
            }
        }
    }
    let px = Raster::from_rows(w, h, fmt, palette, &raw)?;
    Ok(Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    })))
}

fn fuzz_engine() -> Result<Engine, EngineError> {
    Engine::with_limits(Limits {
        max_dim: FUZZ_MAX_DIM,
        max_pixels: FUZZ_MAX_PIXELS,
        max_value_bytes: 16 << 20,
        max_nodes: 128,
        ..Limits::default()
    })
}

fn digest_of(tag: u8, seed: u8) -> Digest {
    Digest(*blake3::hash(&[0x22, tag, seed]).as_bytes())
}

fn pick_rect(out: &Shape, code: u8) -> Option<IRect> {
    let Shape::Image {
        w: Dim::Exact(w),
        h: Dim::Exact(h),
        ..
    } = *out
    else {
        return None;
    };
    let (w, h) = (u32::try_from(w).ok()?, u32::try_from(h).ok()?);
    if w == 0 || h == 0 {
        return None;
    }
    if w > 256 && h > 256 {
        // 複数タイル角境界 (256, 256) を跨ぐ 4 パターン
        return Some(match code % 4 {
            0 => IRect::new(256, 256, (w - 256).max(1), (h - 256).max(1)),
            1 => IRect::new(250, 250, (w - 250).clamp(1, 10), (h - 250).clamp(1, 10)),
            2 => IRect::new(256, 0, (w - 256).max(1), 16u32.min(h)),
            _ => IRect::new(0, 256, 16u32.min(w), (h - 256).max(1)),
        });
    }
    let x = u32::from(code & 7) % w;
    let y = u32::from((code >> 3) & 7) % h;
    let rw = (u32::from((code >> 6) & 3) + 1).min(w - x).max(1);
    let rh = (u32::from((code >> 1) & 3) + 1).min(h - y).max(1);
    Some(IRect::new(i64::from(x), i64::from(y), rw, rh))
}

fn as_exact_i64(val: &serde_json::Value) -> Option<i64> {
    if let Some(i) = val.as_i64() {
        Some(i)
    } else if let Some(f) = val.as_f64() {
        if !f.is_finite() || f < (i64::MIN as f64) || f > (i64::MAX as f64) || f.fract() != 0.0 {
            return None;
        }
        let i = f as i64;
        ((i as f64) == f).then_some(i)
    } else {
        None
    }
}

/// `layer.blend` v2（および v1 移行）の独立凍結範囲オラクル。
/// `version == 1` のときは v2 専用キー（`composite`・非 `"normal"` の `mode`）も範囲外として報告する。
pub fn out_of_frozen_range(version: u16, params: &serde_json::Value) -> Option<&'static str> {
    let Some(obj) = params.as_object() else {
        return Some("params がオブジェクトではありません");
    };
    for k in obj.keys() {
        let ok = match version {
            1 => matches!(k.as_str(), "mode" | "opacity" | "offset"),
            _ => matches!(k.as_str(), "mode" | "opacity" | "offset" | "composite"),
        };
        if !ok {
            return Some("知らないまたは未対応の項目があります");
        }
    }
    if let Some(m) = obj.get("mode") {
        let Some(s) = m.as_str() else {
            return Some("mode が文字列ではありません");
        };
        if version == 1 {
            if s != "normal" {
                return Some("v1 で normal 以外の mode が指定されています");
            }
        } else if !BLEND_MODES_V2.contains(&s) {
            return Some("未知の mode です");
        }
    }
    if let Some(op) = obj.get("opacity") {
        let Some(v) = op.as_f64() else {
            return Some("opacity が数値ではありません");
        };
        if !v.is_finite() || !(0.0..=1.0).contains(&v) {
            return Some("opacity が [0, 1] の外です");
        }
    }
    if let Some(off) = obj.get("offset") {
        let Some(mo) = off.as_object() else {
            return Some("offset がオブジェクトではありません");
        };
        if mo.len() != 2 || !mo.contains_key("x") || !mo.contains_key("y") {
            return Some("offset は x, y のちょうど 2 項目が必要です");
        }
        let (Some(x), Some(y)) = (
            mo.get("x").and_then(as_exact_i64),
            mo.get("y").and_then(as_exact_i64),
        ) else {
            return Some("offset の x/y が整数ではありません");
        };
        if !coord_ok(x) || !coord_ok(y) {
            return Some("offset が COORD_LIMIT の外です");
        }
    }
    let composite = if let Some(c) = obj.get("composite") {
        let Some(s) = c.as_str() else {
            return Some("composite が文字列ではありません");
        };
        if !COMPOSITE_MODES_V2.contains(&s) {
            return Some("未知の composite です");
        }
        s
    } else {
        "over"
    };
    if composite == "mix" {
        let mode = obj.get("mode").and_then(|v| v.as_str()).unwrap_or("normal");
        if mode != "normal" {
            return Some("composite=mix は mode=normal 限定です");
        }
        if let Some(mo) = obj.get("offset").and_then(|v| v.as_object()) {
            let x = mo.get("x").and_then(as_exact_i64).unwrap_or(0);
            let y = mo.get("y").and_then(as_exact_i64).unwrap_or(0);
            if x != 0 || y != 0 {
                return Some("composite=mix は offset=(0,0) 限定です");
            }
        }
    }
    None
}

fn synth_blend_json(version: u16, body: &[u8]) -> String {
    if body.first() == Some(&b'{') {
        return String::from_utf8_lossy(body).into_owned();
    }
    let g = |i: usize| body.get(i).copied().unwrap_or(0);
    let mut s = String::from("{");
    let mut first = true;
    let mut sep = |s: &mut String| {
        if !first {
            s.push(',');
        }
        first = false;
    };

    // mode
    let m_sel = g(0);
    if m_sel != 255 {
        sep(&mut s);
        let mode = match m_sel {
            0..=19 => BLEND_MODES_V2[usize::from(m_sel)],
            20 => "dissolve",
            21 => "pass",
            _ if version == 1 && (m_sel & 1) == 0 => "normal",
            _ => BLEND_MODES_V2[usize::from(m_sel) % BLEND_MODES_V2.len()],
        };
        let _ = write!(s, "\"mode\":\"{mode}\"");
    }

    // opacity
    let o_sel = g(1);
    if o_sel != 255 {
        sep(&mut s);
        match o_sel % 16 {
            0 => s.push_str("\"opacity\":0.0"),
            1 => s.push_str("\"opacity\":1.0"),
            2 => s.push_str("\"opacity\":-0.01"),
            3 => s.push_str("\"opacity\":1.01"),
            4 => s.push_str("\"opacity\":1e999"),
            5 => s.push_str("\"opacity\":\"half\""),
            6 => s.push_str("\"opacity\":null"),
            _ => {
                let v = f64::from(g(2)) / 255.0;
                let _ = write!(s, "\"opacity\":{v:.6}");
            }
        }
    }

    // offset
    let off_sel = g(3);
    if off_sel != 255 {
        sep(&mut s);
        let (x, y) = match off_sel % 12 {
            0 => (0i64, 0i64),
            1 => (-3, 2),
            2 => (4, -5),
            3 => (30, 30),
            4 => (COORD_LIMIT, -COORD_LIMIT),
            5 => (COORD_LIMIT + 1, 0),
            6 => (0, -COORD_LIMIT - 1),
            _ => (i64::from(g(4) as i8) / 4, i64::from(g(5) as i8) / 4),
        };
        if off_sel == 11 {
            s.push_str("\"offset\":{\"x\":0}");
        } else {
            let _ = write!(s, "\"offset\":{{\"x\":{x},\"y\":{y}}}");
        }
    }

    // composite（v1 のときも時々混ぜて UnknownVersion 拒否を踏む）
    let c_sel = g(6);
    if c_sel != 255 && (version >= 2 || c_sel % 4 == 0) {
        sep(&mut s);
        let comp = match c_sel % 5 {
            0 => "over",
            1 => "atop",
            2 => "mix",
            3 => "over",
            _ => "in",
        };
        let _ = write!(s, "\"composite\":\"{comp}\"");
    }

    // 時折未知キーを混ぜる
    if g(7) == 0xAA {
        sep(&mut s);
        s.push_str("\"unknownKey\":1");
    }
    s.push('}');
    s
}

type BlendInputs = (
    BTreeMap<InputId, Value>,
    BTreeMap<InputId, FingerprintedInput>,
    bool,
);

fn build_blend_inputs(head: &M22ArgsHead) -> Result<BlendInputs, EngineError> {
    let (w, h) = head.dims();
    let fmt_base = M22ArgsHead::format_of(head.fmt_base);
    let fmt_top = M22ArgsHead::format_of(head.fmt_top);
    let base = build_image(fmt_base, w, h, head.pattern, head.seed)?;
    let (tw, th) = if (head.flags & 1) != 0 {
        ((w / 2).max(1), (h * 3 / 4).max(1))
    } else {
        (w, h)
    };
    let top = build_image(
        fmt_top,
        tw,
        th,
        head.pattern.wrapping_add(1),
        head.seed.wrapping_add(7),
    )?;
    let mut plain = BTreeMap::from([(InputId(0), base), (InputId(1), top)]);
    let has_mask = !head.mask_mode.is_multiple_of(5);
    if has_mask {
        let mask = match head.mask_mode % 5 {
            1 => build_image(
                PixelFormat::Gray8,
                w,
                h,
                head.pattern.wrapping_add(2),
                head.seed.wrapping_add(13),
            )?,
            2 => build_image(
                PixelFormat::Gray16,
                (w / 2).max(1),
                (h / 2).max(1),
                head.pattern.wrapping_add(3),
                head.seed.wrapping_add(19),
            )?,
            3 => build_image(PixelFormat::Gray8, w, h, 1, head.seed.wrapping_add(23))?, // 全ゼロ Tile::Zero
            _ => build_image(PixelFormat::Rgb8, w, h, 0, head.seed.wrapping_add(29))?, // 不正マスク形式
        };
        plain.insert(InputId(2), mask);
    }
    let mut fp = BTreeMap::new();
    for (&id, v) in &plain {
        fp.insert(
            id,
            FingerprintedInput::new(v.clone(), digest_of(id.0 as u8, head.seed))?,
        );
    }
    Ok((plain, fp, has_mask))
}

fn run_blend_case(
    head: &M22ArgsHead,
    version: u16,
    body: &[u8],
) -> Result<M22Outcome, EngineError> {
    let text = synth_blend_json(version, body);
    let parsed: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return Ok(M22Outcome::Refused),
    };
    let engine = fuzz_engine()?;
    let (plain, fp_inputs, has_mask) = build_blend_inputs(head)?;
    let enabled = (head.flags & 2) == 0;
    let at_most_ambiguous = (head.flags & 8) != 0 && version >= 2 && enabled;

    let mut inputs_slots = vec![
        InputSlot {
            id: InputId(0),
            role: InputRole::Primary,
            decode: DecodeOptions::default(),
        },
        InputSlot {
            id: InputId(1),
            role: InputRole::Primary,
            decode: DecodeOptions::default(),
        },
    ];
    if has_mask {
        inputs_slots.push(InputSlot {
            id: InputId(2),
            role: InputRole::Primary,
            decode: DecodeOptions::default(),
        });
    }

    let mut nodes = Vec::new();
    let (base_ref, top_ref, blend_id) = if at_most_ambiguous {
        // image.trim_alpha を前段に置き Dim::AtMost を生成して composite=mix の不透明曖昧拒否境界を踏む
        nodes.push(Node {
            id: NodeId(1),
            op: "image.trim_alpha".into(),
            v: 1,
            params: serde_json::json!({}),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        });
        nodes.push(Node {
            id: NodeId(2),
            op: "image.trim_alpha".into(),
            v: 1,
            params: serde_json::json!({}),
            inputs: vec![PortRef::Input { id: InputId(1) }],
            seed: 2,
            enabled: true,
            meta: None,
        });
        (
            PortRef::Node { id: NodeId(1) },
            PortRef::Node { id: NodeId(2) },
            NodeId(3),
        )
    } else {
        (
            PortRef::Input { id: InputId(0) },
            PortRef::Input { id: InputId(1) },
            NodeId(1),
        )
    };
    let mut blend_ins = vec![base_ref, top_ref];
    if has_mask {
        blend_ins.push(PortRef::Input { id: InputId(2) });
    }
    nodes.push(Node {
        id: blend_id,
        op: Blend::ID.into(),
        v: version,
        params: parsed.clone(),
        inputs: blend_ins,
        seed: u64::from(head.seed) + 1,
        enabled,
        meta: None,
    });
    let g = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: inputs_slots,
        nodes,
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: blend_id },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: blend_id.0 + 1,
        working_color_space: None,
    };

    let raw_json = serde_json::to_vec(&g)
        .map_err(|e| EngineError::Internal(format!("グラフ JSON 化失敗: {e}")))?;
    let loaded = match engine.load(&raw_json) {
        Ok(l) => l,
        Err(EngineError::Invalid(issues)) => {
            // v1 で v2 専用引数があるときは UnknownVersion であることを確認
            if version == 1
                && let Some(obj) = parsed.as_object()
            {
                let has_v2_only = obj.contains_key("composite")
                    || obj
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .is_some_and(|m| m != "normal" && BLEND_MODES_V2.contains(&m));
                if has_v2_only
                    && !issues.0.iter().any(|i| {
                        i.code == IssueCode::UnknownVersion || i.code == IssueCode::BadParams
                    })
                {
                    return Err(EngineError::Internal(format!(
                        "v1 v2専用キーのエラー種別が想定外です: {issues:?}"
                    )));
                }
            }
            return Ok(M22Outcome::Refused);
        }
        Err(EngineError::Limit(_)) => return Ok(M22Outcome::Refused),
        Err(e) => return Err(e),
    };

    let shapes: BTreeMap<InputId, Shape> = plain.iter().map(|(&id, v)| (id, v.shape())).collect();
    let plan = match engine.compile(&loaded, &shapes) {
        Ok(p) => p,
        Err(_) => return Ok(M22Outcome::Refused),
    };

    // 凍結範囲外オラクル：compile を通ったなら範囲内のはず
    if let Some(why) = out_of_frozen_range(version, &parsed) {
        return Err(EngineError::Internal(format!(
            "凍結範囲外 ({why}) が v{version} で受理されました: {text}"
        )));
    }
    // 不正マスク形式（Rgb8）は有効ノードなら compile で弾かれているはず
    if enabled && head.mask_mode % 5 == 4 {
        return Err(EngineError::Internal(
            "不正な Rgb8 マスクが受理されました".into(),
        ));
    }

    let in_map: BTreeMap<InputId, InputValue> = plain
        .iter()
        .map(|(&id, v)| {
            (
                id,
                InputValue {
                    value: v.clone(),
                    source: digest_of(id.0 as u8, head.seed),
                },
            )
        })
        .collect();

    // 1. 全体描画 ＋ 推論形一致 ＋ 見積もり
    let spec = EstimateSpec::new(1).all_inputs(&plan, Source::Held);
    let _est = engine.estimate(&plan, &spec, None)?;
    let out1 = match engine.render(&plan, &in_map, &NoMonitor) {
        Ok(r) => r,
        Err(EngineError::Limit(_)) => return Ok(M22Outcome::Refused),
        Err(e) => return Err(e),
    };
    let d1 = out1.outputs[0].value.digest()?;
    let expected_shape = &plan.output_shapes()[0].1;
    let actual_shape = out1.outputs[0].value.shape();
    if !expected_shape.admits(&actual_shape) {
        return Err(EngineError::Internal(format!(
            "推論形 {expected_shape:?} と実出力形 {actual_shape:?} が不一致"
        )));
    }

    // 2. 決定性（別エンジンで再描画してダイジェスト・警告完全一致）
    let engine2 = fuzz_engine()?;
    let plan2 = engine2.compile(&loaded, &shapes)?;
    let out2 = engine2.render(&plan2, &in_map, &NoMonitor)?;
    if out2.outputs[0].value.digest()? != d1 || out2.warnings != out1.warnings {
        return Err(EngineError::Internal(
            "別エンジン再描画でダイジェストまたは警告が不一致".into(),
        ));
    }

    // 3. v1 移行なら明示的 v2 と 1 ビット完全一致を検証
    if version == 1 {
        let mut g_v2 = loaded.clone();
        if let Some(n) = g_v2.nodes.iter_mut().find(|n| n.id == blend_id) {
            n.v = 2;
        }
        let p_v2 = engine2.compile(&g_v2, &shapes)?;
        let o_v2 = engine2.render(&p_v2, &in_map, &NoMonitor)?;
        if o_v2.outputs[0].value.digest()? != d1 {
            return Err(EngineError::Internal(
                "v1 Op::migrate(1) と明示 v2 の出力が一致しません".into(),
            ));
        }
    }

    // 4. render_cached（冷えた状態 + 温まった verify_hits）
    let mut cache = NodeCache::new(8 << 20);
    let cold = engine.render_cached(
        &plan,
        &fp_inputs,
        &mut cache,
        &RenderOptions {
            digests: true,
            focus: Some(blend_id),
            verify_hits: false,
        },
        &NoMonitor,
    )?;
    if cold.outputs[0].digest != Some(d1) || cold.warnings != out1.warnings {
        return Err(EngineError::Internal(
            "render_cached（冷）と render が不一致".into(),
        ));
    }
    let warm = engine.render_cached(
        &plan,
        &fp_inputs,
        &mut cache,
        &RenderOptions {
            digests: true,
            focus: Some(blend_id),
            verify_hits: true,
        },
        &NoMonitor,
    )?;
    if warm.outputs[0].digest != Some(d1) || warm.warnings != out1.warnings {
        return Err(EngineError::Internal(
            "render_cached（温・verify_hits）と render が不一致".into(),
        ));
    }

    // 5. apply == apply_region（fallbacks == 0、260×260 複数タイル角含む）
    if let Value::Image(img) = &out1.outputs[0].value
        && let Some(rect) = pick_rect(&actual_shape, head.region)
    {
        let mut area_cache = NodeCache::new(8 << 20);
        let req = AreaRequest {
            output: OutputId(0),
            area: Area::rect(0, rect),
        };
        let ar = engine.render_area(&plan, &fp_inputs, &mut area_cache, &req, None, &NoMonitor)?;
        if !at_most_ambiguous && ar.stats.fallbacks != 0 {
            return Err(EngineError::Internal(format!(
                "layer.blend v{version} で render_area がフォールバックしました（fallbacks={}）",
                ar.stats.fallbacks
            )));
        }
        let bpp = img.px.format().bytes_per_pixel();
        let mut full_buf = vec![0u8; (rect.w as usize) * (rect.h as usize) * bpp];
        let mut part_buf = vec![0u8; (rect.w as usize) * (rect.h as usize) * bpp];
        img.px.read_rect(rect, &mut full_buf)?;
        ar.value.read_rect(0, rect, &mut part_buf)?;
        if full_buf != part_buf || img.px.palette().map(Arc::as_ref) != ar.value.palette() {
            return Err(EngineError::Internal(format!(
                "layer.blend render_area {rect:?} が全体と不一致"
            )));
        }
    }

    // 6. plan_level(1) / plan_level(2) の計画と描画が無パニック完了
    for level in [1u8, 2u8] {
        let lp = engine.plan_level(&plan, level)?;
        let lp_in: BTreeMap<InputId, FingerprintedInput> = lp
            .plan
            .input_ids()
            .into_iter()
            .filter_map(|id| fp_inputs.get(&id).cloned().map(|v| (id, v)))
            .collect();
        let mut lvl_cache = NodeCache::new(8 << 20);
        let _ = engine.render_cached(
            &lp.plan,
            &lp_in,
            &mut lvl_cache,
            &RenderOptions {
                digests: false,
                focus: Some(blend_id),
                verify_hits: false,
            },
            &NoMonitor,
        )?;
    }

    Ok(M22Outcome::Passed)
}

fn synth_meta_from_body(body: &[u8]) -> (Option<NodeMeta>, bool) {
    if body.first() == Some(&b'{') {
        return match serde_json::from_slice::<NodeMeta>(body) {
            Ok(m) => (Some(m), true),
            Err(_) => (None, false),
        };
    }
    let g = |i: usize| body.get(i).copied().unwrap_or(0);
    let name = match g(0) % 10 {
        0 => None,
        1 => Some(String::new()),                // 空文字列 → None 正規化
        2 => Some("レイヤー背景🎨".to_string()), // 日本語＋絵文字
        3 => Some("a".repeat(MAX_NODE_META_NAME_CHARS)), // ちょうど 128 文字（境界 OK）
        4 => Some("a".repeat(MAX_NODE_META_NAME_CHARS + 1)), // 129 文字（拒否）
        5 => Some("😀".repeat(MAX_NODE_META_NAME_BYTES / 4)), // 128 文字 × 4B = 512B（境界 OK）
        6 => Some("😀".repeat(MAX_NODE_META_NAME_BYTES / 4 + 1)), // 516B（拒否）
        7 => Some("bad\nname".to_string()),      // 制御文字 \n（拒否）
        8 => Some("bad\0name".to_string()),      // 制御文字 \0（拒否）
        _ => Some("bad\x7fname".to_string()),    // 制御文字 DEL（拒否）
    };
    let locked = (g(1) & 1) != 0;
    let role = match g(2) % 9 {
        0 => None,
        n => Some(ALL_ROLES[(usize::from(n) - 1) % ALL_ROLES.len()]),
    };
    (Some(NodeMeta { name, locked, role }), true)
}

fn run_node_meta_case(head: &M22ArgsHead, body: &[u8]) -> Result<M22Outcome, EngineError> {
    let (meta_opt, parsed_ok) = synth_meta_from_body(body);
    if !parsed_ok {
        // 生バイト列のテンプレート連結による JSON 構文インジェクションを防ぐため、
        // 単一の JSON 値として解釈でき、かつ NodeMeta として不正な値のみ構造化して Engine::load の拒否を検証する。
        let Ok(bad_val) = serde_json::from_slice::<serde_json::Value>(body) else {
            return Ok(M22Outcome::Refused);
        };
        if serde_json::from_value::<NodeMeta>(bad_val.clone()).is_ok() {
            // 重複キー等の生 JSON 構文のみが原因で from_slice が落ちたケースは安全に拒否扱いとする
            return Ok(M22Outcome::Refused);
        }
        let raw_doc = serde_json::json!({
            "schema": SCHEMA,
            "rules": RULES,
            "inputs": [{ "id": 0, "role": "primary" }],
            "nodes": [{
                "id": 1,
                "op": "adjust.exposure",
                "v": 1,
                "params": { "ev": 0.1 },
                "inputs": [{ "input": 0 }],
                "seed": "1",
                "meta": bad_val,
            }],
            "outputs": [{ "id": 0, "from": { "node": 1 } }],
            "nextId": 2,
        });
        let raw_bytes = serde_json::to_vec(&raw_doc)
            .map_err(|e| EngineError::Internal(format!("NodeMeta 検証 JSON 化失敗: {e}")))?;
        let engine = fuzz_engine()?;
        return match engine.load(&raw_bytes) {
            Ok(_) => Err(EngineError::Internal(
                "不正な NodeMeta JSON が Engine::load で受理されました".into(),
            )),
            Err(EngineError::Invalid(_)) | Err(EngineError::Limit(_)) => Ok(M22Outcome::Refused),
            Err(e) => Err(e),
        };
    }

    let engine = fuzz_engine()?;
    let (w, h) = ((u32::from(head.w) % 12) + 2, (u32::from(head.h) % 12) + 2);
    let base_img = build_image(PixelFormat::Rgba8, w, h, head.pattern, head.seed)?;
    let top_img = build_image(
        PixelFormat::Rgba8,
        w,
        h,
        head.pattern.wrapping_add(1),
        head.seed.wrapping_add(3),
    )?;
    let shapes = BTreeMap::from([
        (InputId(0), base_img.shape()),
        (InputId(1), top_img.shape()),
    ]);
    let fp_inputs = BTreeMap::from([
        (
            InputId(0),
            FingerprintedInput::new(base_img, digest_of(0, head.seed))?,
        ),
        (
            InputId(1),
            FingerprintedInput::new(top_img, digest_of(1, head.seed))?,
        ),
    ]);

    let g0 = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![
            InputSlot {
                id: InputId(0),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            },
            InputSlot {
                id: InputId(1),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            },
        ],
        nodes: vec![Node {
            id: NodeId(1),
            op: Blend::ID.into(),
            v: 2,
            params: serde_json::json!({
                "mode": "multiply",
                "opacity": 0.8,
                "offset": { "x": 0, "y": 0 },
                "composite": "over"
            }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Input { id: InputId(1) },
            ],
            seed: 1,
            enabled: true,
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
    };

    let mut session = EditSession::open(
        &engine,
        &g0,
        digest_of(9, head.seed),
        HistoryLimits::default(),
    )?;
    let plan0 = engine.compile_snapshot(session.current(), &shapes, None)?;
    let mut cache = NodeCache::new(8 << 20);
    let r0 = engine.render_cached(
        &plan0,
        &fp_inputs,
        &mut cache,
        &RenderOptions {
            digests: true,
            focus: Some(NodeId(1)),
            verify_hits: false,
        },
        &NoMonitor,
    )?;
    let expected_invalid = meta_opt
        .as_ref()
        .is_some_and(|m| m.validate(NodeId(1)).is_err());
    let before_json = session.current().to_canonical_json()?;

    let res = session.commit(
        &engine,
        Edit::SetNodeMeta {
            node: NodeId(1),
            meta: meta_opt.clone(),
        },
        CommitMode::Step,
    );
    match res {
        Err(EngineError::Invalid(_)) => {
            if !expected_invalid {
                return Err(EngineError::Internal(format!(
                    "正当な NodeMeta {meta_opt:?} が拒否されました"
                )));
            }
            if session.current().to_canonical_json()? != before_json {
                return Err(EngineError::Internal(
                    "不正 SetNodeMeta 失敗後に文書が汚染されました".into(),
                ));
            }
            return Ok(M22Outcome::Refused);
        }
        Err(e) => return Err(e),
        Ok(_) => {
            if expected_invalid {
                return Err(EngineError::Internal(format!(
                    "不正な NodeMeta {meta_opt:?} が受理されました"
                )));
            }
        }
    }

    // 空正規化検証：全項目既定なら正規 JSON に "meta" が出ないこと
    let normalized = NodeMeta::normalize(meta_opt, NodeId(1))
        .map_err(|i| EngineError::Internal(format!("正規化不一致: {i:?}")))?;
    let json1 = session.current().to_canonical_json()?;
    let json1_str = String::from_utf8_lossy(&json1);
    if normalized.is_none() && json1_str.contains("\"meta\"") {
        return Err(EngineError::Internal(
            "空の NodeMeta が JSON から省略されていません（E34 違反）".into(),
        ));
    }

    // 計画共有・Engine::delta == Area::Empty・render_cached ミス 0 回・出力ダイジェスト不変を検証
    let plan1 = engine.compile_snapshot(session.current(), &shapes, Some(&plan0))?;
    if !plan1.shares_node(&plan0, NodeId(1)) {
        return Err(EngineError::Internal(
            "SetNodeMeta 後に Plan::shares_node が false です".into(),
        ));
    }
    let delta = engine.delta(&plan0, &fp_inputs, &plan1, &fp_inputs)?;
    if delta.outputs != vec![(OutputId(0), Area::Empty)] {
        return Err(EngineError::Internal(format!(
            "SetNodeMeta の Engine::delta が Area::Empty ではありません: {:?}",
            delta.outputs
        )));
    }
    let misses_before = cache.stats().misses;
    let r1 = engine.render_cached(
        &plan1,
        &fp_inputs,
        &mut cache,
        &RenderOptions {
            digests: true,
            focus: Some(NodeId(1)),
            verify_hits: true,
        },
        &NoMonitor,
    )?;
    if cache.stats().misses != misses_before || r1.outputs[0].digest != r0.outputs[0].digest {
        return Err(EngineError::Internal(format!(
            "SetNodeMeta で再描画または出力変化が発生（misses={} -> {}）",
            misses_before,
            cache.stats().misses
        )));
    }
    // 正規 JSON の load 往復も不変
    let reloaded = engine.load(&json1)?;
    if reloaded.to_canonical_json()? != json1 {
        return Err(EngineError::Internal(
            "NodeMeta 付き文書の load 往復で正規 JSON が変化しました".into(),
        ));
    }
    Ok(M22Outcome::Passed)
}

fn run_set_multi_params_case(head: &M22ArgsHead, body: &[u8]) -> Result<M22Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let (w, h) = ((u32::from(head.w) % 12) + 2, (u32::from(head.h) % 12) + 2);
    let base_img = build_image(PixelFormat::Rgba8, w, h, head.pattern, head.seed)?;
    let top1_img = build_image(
        PixelFormat::Rgba8,
        w,
        h,
        head.pattern.wrapping_add(1),
        head.seed.wrapping_add(5),
    )?;
    let top2_img = build_image(
        PixelFormat::Rgba8,
        w,
        h,
        head.pattern.wrapping_add(2),
        head.seed.wrapping_add(11),
    )?;
    let shapes = BTreeMap::from([
        (InputId(0), base_img.shape()),
        (InputId(1), top1_img.shape()),
        (InputId(2), top2_img.shape()),
    ]);
    let fp_inputs = BTreeMap::from([
        (
            InputId(0),
            FingerprintedInput::new(base_img.clone(), digest_of(0, head.seed))?,
        ),
        (
            InputId(1),
            FingerprintedInput::new(top1_img.clone(), digest_of(1, head.seed))?,
        ),
        (
            InputId(2),
            FingerprintedInput::new(top2_img.clone(), digest_of(2, head.seed))?,
        ),
    ]);
    let in_map = BTreeMap::from([
        (
            InputId(0),
            InputValue {
                value: base_img,
                source: digest_of(0, head.seed),
            },
        ),
        (
            InputId(1),
            InputValue {
                value: top1_img,
                source: digest_of(1, head.seed),
            },
        ),
        (
            InputId(2),
            InputValue {
                value: top2_img,
                source: digest_of(2, head.seed),
            },
        ),
    ]);

    let g0 = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![
            InputSlot {
                id: InputId(0),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            },
            InputSlot {
                id: InputId(1),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            },
            InputSlot {
                id: InputId(2),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            },
        ],
        nodes: vec![
            Node {
                id: NodeId(1),
                op: Blend::ID.into(),
                v: 2,
                params: serde_json::json!({
                    "mode": "multiply",
                    "opacity": 0.75,
                    "offset": { "x": 0, "y": 0 },
                    "composite": "over"
                }),
                inputs: vec![
                    PortRef::Input { id: InputId(0) },
                    PortRef::Input { id: InputId(1) },
                ],
                seed: 1,
                enabled: true,
                meta: Some(NodeMeta {
                    name: Some("層1".into()),
                    locked: false,
                    role: Some(LayerRole::Image),
                }),
            },
            Node {
                id: NodeId(2),
                op: Blend::ID.into(),
                v: 2,
                params: serde_json::json!({
                    "mode": "screen",
                    "opacity": 0.65,
                    "offset": { "x": 1, "y": -1 },
                    "composite": "over"
                }),
                inputs: vec![
                    PortRef::Node { id: NodeId(1) },
                    PortRef::Input { id: InputId(2) },
                ],
                seed: 2,
                enabled: true,
                meta: Some(NodeMeta {
                    name: Some("層2".into()),
                    locked: false,
                    role: Some(LayerRole::Image),
                }),
            },
        ],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(2) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 3,
        working_color_space: None,
    };

    let mut session = EditSession::open(
        &engine,
        &g0,
        digest_of(10, head.seed),
        HistoryLimits::default(),
    )?;
    let before_json = session.current().to_canonical_json()?;
    let g = |i: usize| body.get(i).copied().unwrap_or(0);

    let dx = i64::from(g(1) as i8) / 8;
    let dy = i64::from(g(2) as i8) / 8;
    let m1 = BLEND_MODES_V2[usize::from(g(3)) % BLEND_MODES_V2.len()];
    let m2 = BLEND_MODES_V2[usize::from(g(4)) % BLEND_MODES_V2.len()];
    let op1 = f64::from(g(5)) / 255.0;

    enum MultiExpect {
        Normal,
        Noop,
        SessionRefused,
        CompileRefused,
    }
    let (updates, expect): (Vec<NodeParamUpdate>, MultiExpect) = match g(0) % 6 {
        // 0: 正常な 2 ノード一括 offset 移動（通過グループ移動相当）
        0 => (
            vec![
                NodeParamUpdate {
                    node: NodeId(1),
                    key: "offset".into(),
                    value: serde_json::json!({ "x": dx, "y": dy }),
                },
                NodeParamUpdate {
                    node: NodeId(2),
                    key: "offset".into(),
                    value: serde_json::json!({ "x": 1 + dx, "y": -1 + dy }),
                },
            ],
            MultiExpect::Normal,
        ),
        // 1: 正常な複数ノード×複数キー（mode + opacity + offset）
        1 => (
            vec![
                NodeParamUpdate {
                    node: NodeId(1),
                    key: "mode".into(),
                    value: serde_json::json!(m1),
                },
                NodeParamUpdate {
                    node: NodeId(1),
                    key: "opacity".into(),
                    value: serde_json::json!(op1),
                },
                NodeParamUpdate {
                    node: NodeId(2),
                    key: "mode".into(),
                    value: serde_json::json!(m2),
                },
            ],
            MultiExpect::Normal,
        ),
        // 2: 空 updates（noop・履歴を追加せず非 dirty）
        2 => (Vec::new(), MultiExpect::Noop),
        // 3: 同一 (node, key) 重複（セッション即時拒否・無汚染）
        3 => (
            vec![
                NodeParamUpdate {
                    node: NodeId(1),
                    key: "opacity".into(),
                    value: serde_json::json!(0.5),
                },
                NodeParamUpdate {
                    node: NodeId(1),
                    key: "opacity".into(),
                    value: serde_json::json!(0.6),
                },
            ],
            MultiExpect::SessionRefused,
        ),
        // 4: 1 件目有効・2 件目不在ノード（原子的ロールバック）
        4 => (
            vec![
                NodeParamUpdate {
                    node: NodeId(1),
                    key: "offset".into(),
                    value: serde_json::json!({ "x": 5, "y": 5 }),
                },
                NodeParamUpdate {
                    node: NodeId(99),
                    key: "offset".into(),
                    value: serde_json::json!({ "x": 1, "y": 1 }),
                },
            ],
            MultiExpect::SessionRefused,
        ),
        // 5: 1 件目有効・2 件目不正値（compile 検証で拒否・cancel_preview で無汚染復元）
        _ => (
            vec![
                NodeParamUpdate {
                    node: NodeId(1),
                    key: "mode".into(),
                    value: serde_json::json!("overlay"),
                },
                NodeParamUpdate {
                    node: NodeId(2),
                    key: "opacity".into(),
                    value: serde_json::json!(2.5),
                },
            ],
            MultiExpect::CompileRefused,
        ),
    };

    let edit = Edit::SetMultiParams { updates };
    match expect {
        MultiExpect::Noop => {
            let c = session.commit(&engine, edit, CommitMode::Step)?;
            if !c.noop
                || session.is_dirty()
                || session.current().to_canonical_json()? != before_json
            {
                return Err(EngineError::Internal(
                    "空の SetMultiParams が noop になりませんでした".into(),
                ));
            }
            return Ok(M22Outcome::Passed);
        }
        MultiExpect::SessionRefused => {
            if session.preview(&engine, edit.clone()).is_ok()
                || session.commit(&engine, edit, CommitMode::Step).is_ok()
            {
                return Err(EngineError::Internal(
                    "重複または不在ノードの SetMultiParams がセッションで受理されました".into(),
                ));
            }
            if session.current().to_canonical_json()? != before_json || session.is_dirty() {
                return Err(EngineError::Internal(
                    "SetMultiParams 失敗後にセッション文書が汚染されました".into(),
                ));
            }
            return Ok(M22Outcome::Refused);
        }
        MultiExpect::CompileRefused => {
            session.preview(&engine, edit)?;
            let compiled = engine.compile_snapshot(session.current(), &shapes, None);
            let _ = session.cancel_preview();
            if compiled.is_ok() {
                return Err(EngineError::Internal(
                    "範囲外値を含む SetMultiParams が compile_snapshot を通過しました".into(),
                ));
            }
            if session.current().to_canonical_json()? != before_json || session.is_dirty() {
                return Err(EngineError::Internal(
                    "SetMultiParams compile 拒否後の cancel_preview で元文書へ戻りません".into(),
                ));
            }
            return Ok(M22Outcome::Refused);
        }
        MultiExpect::Normal => {}
    }

    // 正常経路：preview → commit_preview → render == render_cached → undo で完全復帰 → redo で再一致
    let plan0 = engine.compile_snapshot(session.current(), &shapes, None)?;
    session.preview(&engine, edit)?;
    let _committed = session.commit_preview(CommitMode::Step)?;
    let after_json = session.current().to_canonical_json()?;
    let plan1 = engine.compile_snapshot(session.current(), &shapes, Some(&plan0))?;
    let out1 = engine.render(&plan1, &in_map, &NoMonitor)?;
    let d1 = out1.outputs[0].value.digest()?;

    let mut cache = NodeCache::new(8 << 20);
    let rc = engine.render_cached(
        &plan1,
        &fp_inputs,
        &mut cache,
        &RenderOptions {
            digests: true,
            focus: Some(NodeId(1)),
            verify_hits: true,
        },
        &NoMonitor,
    )?;
    if rc.outputs[0].digest != Some(d1) {
        return Err(EngineError::Internal(
            "SetMultiParams 後の render_cached が render と不一致".into(),
        ));
    }

    // Undo / Redo 往復確認
    if after_json != before_json {
        let _ = session
            .undo()
            .ok_or_else(|| EngineError::Internal("SetMultiParams を Undo できません".into()))?;
        if session.current().to_canonical_json()? != before_json {
            return Err(EngineError::Internal(
                "SetMultiParams の Undo で元文書へ戻りません".into(),
            ));
        }
        let _ = session
            .redo()
            .ok_or_else(|| EngineError::Internal("SetMultiParams を Redo できません".into()))?;
        if session.current().to_canonical_json()? != after_json {
            return Err(EngineError::Internal(
                "SetMultiParams の Redo で更新後文書へ戻りません".into(),
            ));
        }
    }

    // plan_level(1) / plan_level(2) 完走確認
    for level in [1u8, 2u8] {
        let lp = engine.plan_level(&plan1, level)?;
        let lp_in: BTreeMap<InputId, FingerprintedInput> = lp
            .plan
            .input_ids()
            .into_iter()
            .filter_map(|id| fp_inputs.get(&id).cloned().map(|v| (id, v)))
            .collect();
        let mut lc = NodeCache::new(8 << 20);
        let _ = engine.render_cached(
            &lp.plan,
            &lp_in,
            &mut lc,
            &RenderOptions {
                digests: false,
                focus: Some(NodeId(1)),
                verify_hits: false,
            },
            &NoMonitor,
        )?;
    }

    Ok(M22Outcome::Passed)
}

/// 1 入力の検査本体（種検証テスト・`fuzz_m22_args` の両方から呼ぶ）。
pub fn m22_args_case(data: &[u8]) -> Result<M22Outcome, EngineError> {
    let head = M22ArgsHead::read(data);
    let body = data.get(M22_ARGS_HEADER..).unwrap_or(&[]);
    match head.case() {
        M22Case::BlendV2 => run_blend_case(&head, 2, body),
        M22Case::MigrateV1 => run_blend_case(&head, 1, body),
        M22Case::NodeMetaSession => run_node_meta_case(&head, body),
        M22Case::SetMultiParamsSession => run_set_multi_params_case(&head, body),
    }
}

/// ファズの入口（`fuzz/fuzz_targets/m22_args.rs` および `tests/fuzz_smoke.rs`）。
pub fn fuzz_m22_args(data: &[u8]) -> Result<(), String> {
    let r = super::catch_own_panic(|| m22_args_case(data));
    match r {
        Err(at) => Err(format!("m22_args: 自前のコードの panic（{at}）")),
        Ok(Err(EngineError::Internal(m))) => Err(format!("m22_args: {m}")),
        Ok(Err(e)) => Err(format!("m22_args: 想定外エラー {e}")),
        Ok(Ok(_)) => Ok(()),
    }
}

/// 全 4 系統（全 20 合成モード × 3 `composite` × 全 9 形式・`Op::migrate(1)`・スキーマ 5 `NodeMeta`・
/// `Edit::SetMultiParams`・`260×260` 複数タイル角境界・`AtMost` 曖昧拒否）を網羅するシードを返す。
pub fn m22_args_seeds() -> Result<Vec<Vec<u8>>, EngineError> {
    let mut seeds = Vec::new();
    let push_json = |seeds: &mut Vec<Vec<u8>>, head: M22ArgsHead, j: &serde_json::Value| {
        let mut buf = head.bytes().to_vec();
        if let Ok(s) = serde_json::to_vec(j) {
            buf.extend_from_slice(&s);
        }
        seeds.push(buf);
    };
    let push_raw = |seeds: &mut Vec<Vec<u8>>, head: M22ArgsHead, raw: &[u8]| {
        let mut buf = head.bytes().to_vec();
        buf.extend_from_slice(raw);
        seeds.push(buf);
    };

    // 1. layer.blend v2：全 20 モード × 全 9 形式 × マスク／異サイズ／全ゼロ
    for (idx, mode) in BLEND_MODES_V2.iter().enumerate() {
        let h = M22ArgsHead {
            case: M22Case::BlendV2.code(),
            fmt_base: (idx % 9) as u8,
            fmt_top: ((idx * 2 + 1) % 9) as u8,
            w: 10,
            h: 8,
            pattern: (idx % 5) as u8,
            seed: (idx as u8).wrapping_mul(11),
            region: (idx as u8).wrapping_mul(7),
            flags: if idx % 3 == 0 { 1 } else { 0 },
            mask_mode: (idx % 4) as u8,
            ..M22ArgsHead::default()
        };
        let comp = if idx % 5 == 0 { "atop" } else { "over" };
        push_json(
            &mut seeds,
            h,
            &serde_json::json!({
                "mode": mode,
                "opacity": 0.75,
                "offset": { "x": if idx % 2 == 0 { 2 } else { -2 }, "y": 1 },
                "composite": comp,
            }),
        );
    }

    // 2. composite = "mix" 正常（同サイズ・小サイズ・マスク・Tile::Zero・複数タイル角 260×260）＋拒否（非 normal / 非ゼロ offset / AtMost 曖昧）
    for (fmt_b, fmt_t, flags, mask_mode) in [
        (0u8, 0u8, 0u8, 1u8), // Rgb8 + Rgb8 同サイズ（不透明維持）
        (0, 1, 0, 2),         // Rgb8 + Rgba8（アルファ昇格）
        (0, 0, 1, 1),         // Rgb8 + 小 Rgb8（アルファ昇格）
        (1, 1, 4, 3),         // 260×260 複数タイル角＋Tile::Zero マスク
        (0, 0, 8, 0),         // Dim::AtMost 不透明同士（BadInput 拒否境界）
    ] {
        push_json(
            &mut seeds,
            M22ArgsHead {
                case: M22Case::BlendV2.code(),
                fmt_base: fmt_b,
                fmt_top: fmt_t,
                w: 12,
                h: 10,
                pattern: 3,
                seed: 77,
                region: 1,
                flags,
                mask_mode,
                ..M22ArgsHead::default()
            },
            &serde_json::json!({
                "mode": "normal",
                "opacity": 0.85,
                "offset": { "x": 0, "y": 0 },
                "composite": "mix",
            }),
        );
    }
    // mix 不正組（mode != normal / offset != (0,0)）＋ 260×260 複数タイル角（atop / color）＋不正マスク Rgb8
    push_json(
        &mut seeds,
        M22ArgsHead {
            case: M22Case::BlendV2.code(),
            w: 10,
            h: 10,
            ..M22ArgsHead::default()
        },
        &serde_json::json!({ "mode": "multiply", "opacity": 0.5, "offset": { "x": 0, "y": 0 }, "composite": "mix" }),
    );
    push_json(
        &mut seeds,
        M22ArgsHead {
            case: M22Case::BlendV2.code(),
            w: 10,
            h: 10,
            ..M22ArgsHead::default()
        },
        &serde_json::json!({ "mode": "normal", "opacity": 0.5, "offset": { "x": 1, "y": 0 }, "composite": "mix" }),
    );
    push_json(
        &mut seeds,
        M22ArgsHead {
            case: M22Case::BlendV2.code(),
            fmt_base: 3, // Rgba16
            fmt_top: 1,  // Rgba8
            pattern: 2,  // 角タイル Tile::Zero
            flags: 4,    // 260×260 複数タイル角境界
            mask_mode: 1,
            ..M22ArgsHead::default()
        },
        &serde_json::json!({ "mode": "color", "opacity": 0.9, "offset": { "x": -3, "y": 4 }, "composite": "atop" }),
    );
    push_json(
        &mut seeds,
        M22ArgsHead {
            case: M22Case::BlendV2.code(),
            w: 8,
            h: 8,
            mask_mode: 4, // 不正 Rgb8 マスク
            ..M22ArgsHead::default()
        },
        &serde_json::json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
    );
    // 構造化バイナリシード（layer.blend v2）
    push_raw(
        &mut seeds,
        M22ArgsHead {
            case: M22Case::BlendV2.code(),
            fmt_base: 1,
            fmt_top: 3,
            w: 10,
            h: 10,
            pattern: 0,
            seed: 9,
            ..M22ArgsHead::default()
        },
        &[10, 8, 180, 1, 4, 8, 1, 0], // softLight, atop
    );

    // 3. Op::migrate(1)（正当 v1 移行 vs v2 専用キー拒否）
    push_json(
        &mut seeds,
        M22ArgsHead {
            case: M22Case::MigrateV1.code(),
            fmt_base: 0,
            fmt_top: 1,
            w: 12,
            h: 9,
            pattern: 3,
            mask_mode: 1,
            ..M22ArgsHead::default()
        },
        &serde_json::json!({ "mode": "normal", "opacity": 0.6, "offset": { "x": 2, "y": -1 } }),
    );
    push_json(
        &mut seeds,
        M22ArgsHead {
            case: M22Case::MigrateV1.code(),
            w: 8,
            h: 8,
            ..M22ArgsHead::default()
        },
        &serde_json::json!({ "mode": "multiply", "opacity": 0.6, "offset": { "x": 0, "y": 0 } }),
    );
    push_json(
        &mut seeds,
        M22ArgsHead {
            case: M22Case::MigrateV1.code(),
            w: 8,
            h: 8,
            ..M22ArgsHead::default()
        },
        &serde_json::json!({ "mode": "normal", "opacity": 0.6, "offset": { "x": 0, "y": 0 }, "composite": "atop" }),
    );

    // 4. Schema 5 NodeMeta（正当各種・空正規化・128 文字 / 512B 境界・129 文字 / 制御文字 / 未知 role 拒否）
    for sel in 0..10u8 {
        push_raw(
            &mut seeds,
            M22ArgsHead {
                case: M22Case::NodeMetaSession.code(),
                w: 8,
                h: 6,
                seed: sel,
                ..M22ArgsHead::default()
            },
            &[sel, sel & 1, sel % 9],
        );
    }
    push_raw(
        &mut seeds,
        M22ArgsHead {
            case: M22Case::NodeMetaSession.code(),
            w: 6,
            h: 6,
            ..M22ArgsHead::default()
        },
        r#"{"name":"未知ロール","role":"nonExistent"}"#.as_bytes(),
    );

    // 5. Edit::SetMultiParams（正常 2 系統＋拒否 4 系統：空・重複・不在ノード・不正値ロールバック）
    for sel in 0..6u8 {
        push_raw(
            &mut seeds,
            M22ArgsHead {
                case: M22Case::SetMultiParamsSession.code(),
                w: 8,
                h: 6,
                seed: sel + 1,
                ..M22ArgsHead::default()
            },
            &[sel, 16, 240, sel + 2, sel + 10, 200],
        );
    }

    Ok(seeds)
}

const _: () = assert!(BLEND_MODES_V2.len() == LayerBlendMode::ALL.len());
