//! M21 で新設した全 8 マスク操作（`mask.shape`・`mask.paint`・`mask.combine`・`mask.refine`・`mask.wand`・
//! `mask.color_range`・`mask.fill`・`mask.erase`）の引数・形式組・`FixedRect`・`FixedPath`（不正文字列含む）・
//! `MaskStrokes`・`Indexed8` `wand` 制約・凍結範囲外拒否・決定性・`render_cached`（`verify_hits`）・
//! `apply == apply_region`（`mask.refine` の `morph`＋`feather` 併用角タイル含む）・`plan_level(1)`/`plan_level(2)`
//! （`Reach::Empty` ダミーキャリア含む）・`mask.paint` の `apply_appended` 一致を網羅検査する構造化ファズ（M21 段 7）。
//!
//! 入力の並び：
//! - 先頭 12 バイト（[`M21ArgsHead`]）：操作・主入力形式（全 9 形式）・副マスク形式（`Gray8`/`Gray16`/小サイズ/全ゼロ/不正 `Rgb8`）・
//!   大きさ（1〜24 px、および `flags & 4` で `mask.refine` 等の複数タイル角境界 `260×260`）・絵柄・シード・切り出し矩形・フラグ。
//! - 残り：本文が `{` で始まれば引数の JSON テキストそのもの、そうでなければ操作ごとの構造化バイト列から JSON を組む。

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use rand_chacha::rand_core::Rng;

use kura_engine::determinism;
use kura_engine::digest::Digest;
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, Node, NodeId,
    OutputId, OutputSpec, PortRef, RULES, SCHEMA,
};
use kura_engine::error::EngineError;
use kura_engine::geom::{FIXED_COORD_LIMIT, IPoint, IRect, coord_ok, fixed_coord_ok, fixed_len_ok};
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::paint::{FixedPointList, MAX_PATH_SUBPATHS, MAX_PATH_VERTICES, PointList};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::Area;
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits};
use kura_engine::shape::{Dim, Shape};
use kura_engine::value::{Image, ImageMeta, Palette, PixelFormat, Raster, Value};

/// 見出しのバイト数。
pub const M21_ARGS_HEADER: usize = 12;

/// ファズ用エンジンの寸法・画素数上限（`260×260` の複数タイル角テストも収める）。
const FUZZ_MAX_DIM: u64 = 512;
const FUZZ_MAX_PIXELS: u64 = 512 * 512;

/// M21 で新設した全 8 マスク操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum M21Op {
    Shape,
    Paint,
    Combine,
    Refine,
    Wand,
    ColorRange,
    Fill,
    Erase,
}

impl M21Op {
    /// 全 8 操作。
    pub const ALL: [Self; 8] = [
        Self::Shape,
        Self::Paint,
        Self::Combine,
        Self::Refine,
        Self::Wand,
        Self::ColorRange,
        Self::Fill,
        Self::Erase,
    ];

    /// 番号から操作を選ぶ。
    pub fn from_byte(b: u8) -> Self {
        Self::ALL[usize::from(b) % Self::ALL.len()]
    }

    /// 種生成用の番号。
    pub fn code(self) -> u8 {
        match self {
            Self::Shape => 0,
            Self::Paint => 1,
            Self::Combine => 2,
            Self::Refine => 3,
            Self::Wand => 4,
            Self::ColorRange => 5,
            Self::Fill => 6,
            Self::Erase => 7,
        }
    }

    /// 操作 ID。
    pub fn id(self) -> &'static str {
        match self {
            Self::Shape => "mask.shape",
            Self::Paint => "mask.paint",
            Self::Combine => "mask.combine",
            Self::Refine => "mask.refine",
            Self::Wand => "mask.wand",
            Self::ColorRange => "mask.color_range",
            Self::Fill => "mask.fill",
            Self::Erase => "mask.erase",
        }
    }

    /// 操作のバージョン。
    pub fn version(self) -> u16 {
        1
    }

    /// `REGION = true`（`apply_region` を持つ）か。
    pub fn is_regional(self) -> bool {
        !matches!(self, Self::Paint | Self::Wand)
    }
}

/// 入力先頭 12 バイトの見出し。
#[derive(Debug, Clone, Copy, Default)]
pub struct M21ArgsHead {
    pub op: u8,
    pub fmt_a: u8,
    pub fmt_b: u8,
    pub w: u8,
    pub h: u8,
    pub pattern: u8,
    pub seed: u8,
    pub region: u8,
    /// bit 0: 第 2 入力を異サイズにする、bit 1: `plan_level` 用の上流 `adjust.exposure` ラップ（`Reach::Empty` ダミーキャリア検証）、
    /// bit 2: 複数タイル角境界サイズ（260×260、タイル (1,1) の `render_area` 検証）、bit 3: 不正入力形式を混ぜる。
    pub flags: u8,
    pub extra: u8,
    pub aux0: u8,
    pub aux1: u8,
}

impl M21ArgsHead {
    /// 先頭 12 バイトから読む（足りないバイトは 0 埋め）。
    pub fn read(data: &[u8]) -> Self {
        let b = |i: usize| data.get(i).copied().unwrap_or(0);
        Self {
            op: b(0),
            fmt_a: b(1),
            fmt_b: b(2),
            w: b(3),
            h: b(4),
            pattern: b(5),
            seed: b(6),
            region: b(7),
            flags: b(8),
            extra: b(9),
            aux0: b(10),
            aux1: b(11),
        }
    }

    /// 12 バイトへ詰める。
    pub fn bytes(&self) -> [u8; M21_ARGS_HEADER] {
        [
            self.op,
            self.fmt_a,
            self.fmt_b,
            self.w,
            self.h,
            self.pattern,
            self.seed,
            self.region,
            self.flags,
            self.extra,
            self.aux0,
            self.aux1,
        ]
    }

    /// 見出しが指す対象の M21 操作を返す。
    pub fn op(&self) -> M21Op {
        M21Op::from_byte(self.op)
    }

    fn format_of(code: u8) -> PixelFormat {
        const ALL: [PixelFormat; 9] = [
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
        ALL[usize::from(code) % ALL.len()]
    }

    fn mask_format_of(code: u8, bad: bool) -> PixelFormat {
        if bad {
            return PixelFormat::Rgb8;
        }
        if code & 1 == 0 {
            PixelFormat::Gray8
        } else {
            PixelFormat::Gray16
        }
    }

    fn multi_tile(&self) -> bool {
        (self.flags & 0x74) == 0x04
            && matches!(
                self.op(),
                M21Op::Refine | M21Op::Shape | M21Op::Fill | M21Op::Erase | M21Op::Combine
            )
    }

    fn dims(&self) -> (u32, u32) {
        if self.multi_tile() {
            // 2×2 タイル（タイル境界 256 を跨ぐ 260×260、角タイル [256..260, 256..260]）
            (260, 260)
        } else {
            ((u32::from(self.w) % 24) + 1, (u32::from(self.h) % 24) + 1)
        }
    }
}

fn palette16() -> Palette {
    Palette {
        colors: (0..16u8)
            .map(|i| [i * 16, 255 - i * 16, i * 13, if i == 0 { 0 } else { 255 }])
            .collect(),
    }
}

fn build_image(
    fmt: PixelFormat,
    w: u32,
    h: u32,
    pattern: u8,
    seed: u8,
) -> Result<Value, EngineError> {
    let palette = (fmt == PixelFormat::Indexed8).then(palette16);
    if pattern % 5 == 1 {
        // 全ゼロ（Tile::Zero 経路）
        let px = Raster::zeroed(w, h, fmt, palette)?;
        return Ok(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        })));
    }
    if w > 64 || h > 64 {
        // 複数タイル（260×260）は疎なタイル生成で高速かつタイル境界 [250..260] に非ゼロを置く
        let bpp = fmt.bytes_per_pixel();
        let mut px = Raster::zeroed(w, h, fmt, palette)?;
        let mut rng = determinism::rng_stream(u64::from(seed), u64::from(pattern) + 101);
        for ty in 0..px.tiles_y() {
            for tx in 0..px.tiles_x() {
                // pattern 2 のときは角タイル (1,1) を Tile::Zero のままにして、隣接タイルからのハロー波及も踏む
                if pattern % 5 == 2 && tx == 1 && ty == 1 {
                    continue;
                }
                let tr = px.tile_rect(tx, ty);
                let tw = tr.w as usize;
                let th = tr.h as usize;
                let tile = px.try_tile_mut(tx, ty)?;
                // 境界帯と中央帯を塗る
                for y in 0..th {
                    let near_y = y >= th.saturating_sub(12) || y < 12;
                    if !near_y {
                        continue;
                    }
                    for x in 0..tw {
                        let near_x = x >= tw.saturating_sub(12) || x < 12;
                        if !near_x {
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
    let len = (w as usize) * (h as usize) * bpp;
    let mut raw = vec![0u8; len];
    let mut rng = determinism::rng_stream(u64::from(seed), u64::from(pattern) + 21);

    match pattern % 5 {
        0 => {
            if fmt == PixelFormat::Indexed8 {
                for b in &mut raw {
                    *b = (rng.next_u32() & 0x0F) as u8;
                }
            } else {
                for b in &mut raw {
                    *b = (rng.next_u32() & 0xFF) as u8;
                }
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
                            let v = u16::from(gx) * 257;
                            raw[off..off + 2].copy_from_slice(&v.to_le_bytes());
                        }
                        PixelFormat::GrayA16 => {
                            let v = u16::from(gx) * 257;
                            let av = u16::from(a) * 257;
                            raw[off..off + 2].copy_from_slice(&v.to_le_bytes());
                            raw[off + 2..off + 4].copy_from_slice(&av.to_le_bytes());
                        }
                        PixelFormat::Rgb16 => {
                            let r = u16::from(gx) * 257;
                            let g = u16::from(gy) * 257;
                            let b = u16::from(gx ^ gy) * 257;
                            raw[off..off + 2].copy_from_slice(&r.to_le_bytes());
                            raw[off + 2..off + 4].copy_from_slice(&g.to_le_bytes());
                            raw[off + 4..off + 6].copy_from_slice(&b.to_le_bytes());
                        }
                        PixelFormat::Rgba16 => {
                            let r = u16::from(gx) * 257;
                            let g = u16::from(gy) * 257;
                            let b = u16::from(gx ^ gy) * 257;
                            let av = u16::from(a) * 257;
                            raw[off..off + 2].copy_from_slice(&r.to_le_bytes());
                            raw[off + 2..off + 4].copy_from_slice(&g.to_le_bytes());
                            raw[off + 4..off + 6].copy_from_slice(&b.to_le_bytes());
                            raw[off + 6..off + 8].copy_from_slice(&av.to_le_bytes());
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

fn build_inputs(head: &M21ArgsHead) -> Result<Vec<Value>, EngineError> {
    let (w, h) = head.dims();
    let bad_fmt = (head.flags & 8) != 0;
    let diff_size = (head.flags & 1) != 0;
    let (bw, bh) = if diff_size {
        ((w / 2).max(1), (h * 3 / 4).max(1))
    } else {
        (w, h)
    };
    match head.op() {
        M21Op::Shape | M21Op::Wand | M21Op::ColorRange => {
            let fmt = M21ArgsHead::format_of(head.fmt_a);
            Ok(vec![build_image(fmt, w, h, head.pattern, head.seed)?])
        }
        M21Op::Paint | M21Op::Refine => {
            let fmt = M21ArgsHead::mask_format_of(head.fmt_a, bad_fmt);
            Ok(vec![build_image(fmt, w, h, head.pattern, head.seed)?])
        }
        M21Op::Combine => {
            let fa = M21ArgsHead::mask_format_of(head.fmt_a, bad_fmt);
            let fb = M21ArgsHead::mask_format_of(head.fmt_b, bad_fmt && (head.extra & 1) != 0);
            Ok(vec![
                build_image(fa, w, h, head.pattern, head.seed)?,
                build_image(
                    fb,
                    bw,
                    bh,
                    head.pattern.wrapping_add(1),
                    head.seed.wrapping_add(7),
                )?,
            ])
        }
        M21Op::Fill | M21Op::Erase => {
            let base_fmt = M21ArgsHead::format_of(head.fmt_a);
            let mask_fmt = M21ArgsHead::mask_format_of(head.fmt_b, bad_fmt);
            Ok(vec![
                build_image(base_fmt, w, h, head.pattern, head.seed)?,
                build_image(
                    mask_fmt,
                    bw,
                    bh,
                    head.pattern.wrapping_add(2),
                    head.seed.wrapping_add(13),
                )?,
            ])
        }
    }
}

struct Obj<'a> {
    out: &'a mut String,
    n: usize,
}

impl<'a> Obj<'a> {
    fn open(out: &'a mut String) -> Self {
        out.push('{');
        Self { out, n: 0 }
    }

    fn key(&mut self, name: &str) -> &mut String {
        if self.n > 0 {
            self.out.push(',');
        }
        self.n += 1;
        let _ = write!(self.out, "\"{name}\":");
        self.out
    }
}

impl Drop for Obj<'_> {
    fn drop(&mut self) {
        self.out.push('}');
    }
}

fn write_f64_code(out: &mut String, code: u8, lo: f64, hi: f64) {
    if code >= 0xF0 {
        match code & 0x0F {
            0 => {
                let _ = write!(out, "{lo}");
            }
            1 => {
                let _ = write!(out, "{hi}");
            }
            2 => {
                let _ = write!(out, "{}", lo.next_down());
            }
            3 => {
                let _ = write!(out, "{}", hi.next_up());
            }
            4 => out.push('0'),
            5 => out.push_str("-0.0"),
            6 => out.push_str("NaN"),
            7 => out.push_str("1e999"),
            8 => out.push_str("-Infinity"),
            9 => out.push_str("\"1\""),
            10 => out.push_str("null"),
            11 => {
                let _ = write!(out, "{}", lo - 1.0);
            }
            12 => {
                let _ = write!(out, "{}", hi + 1.0);
            }
            _ => out.push_str("5e-324"),
        }
        return;
    }
    let x = f64::from(code) / f64::from(0xEFu8);
    let v = kura_engine::math::min(hi, lo + (hi - lo) * x);
    let _ = write!(out, "{v}");
}

fn write_fixed_coord(out: &mut String, code: u8) {
    match code {
        0xF0 => {
            let _ = write!(out, "{FIXED_COORD_LIMIT}");
        }
        0xF1 => {
            let _ = write!(out, "{}", -FIXED_COORD_LIMIT);
        }
        0xF2 => {
            let _ = write!(out, "{}", FIXED_COORD_LIMIT + 1);
        }
        0xF3 => {
            let _ = write!(out, "{}", -FIXED_COORD_LIMIT - 1);
        }
        0xF4 => out.push_str("1.5"),
        0xF5 => out.push_str("\"0\""),
        0xF6 => out.push_str("null"),
        _ => {
            // -8..=40 px 相当（1/256 px サブピクセル含む）
            let v = (i64::from(code) - 32) * 32;
            let _ = write!(out, "{v}");
        }
    }
}

fn write_fixed_len(out: &mut String, code: u8) {
    match code {
        0xF0 => out.push('0'),
        0xF1 => {
            let _ = write!(out, "{}", FIXED_COORD_LIMIT as u64);
        }
        0xF2 => {
            let _ = write!(out, "{}", (FIXED_COORD_LIMIT as u64) + 1);
        }
        0xF3 => out.push_str("-1"),
        0xF4 => out.push_str("1.5"),
        0xF5 => out.push_str("null"),
        _ => {
            let v = u64::from(code) * 32;
            let _ = write!(out, "{v}");
        }
    }
}

fn write_i64_coord(out: &mut String, code: u8) {
    match code {
        0xF0 => {
            let _ = write!(out, "{}", kura_engine::geom::COORD_LIMIT);
        }
        0xF1 => {
            let _ = write!(out, "{}", -kura_engine::geom::COORD_LIMIT);
        }
        0xF2 => {
            let _ = write!(out, "{}", kura_engine::geom::COORD_LIMIT + 1);
        }
        0xF3 => {
            let _ = write!(out, "{}", -kura_engine::geom::COORD_LIMIT - 1);
        }
        0xF4 => out.push_str("0.5"),
        0xF5 => out.push_str("null"),
        _ => {
            let v = i64::from(code % 35) - 5;
            let _ = write!(out, "{v}");
        }
    }
}

/// 構造化本文から引数の JSON テキストを組む（本文が `{` で始まればそのまま生 JSON）。
pub fn params_text(op: M21Op, body: &[u8]) -> String {
    if body.first() == Some(&b'{') {
        return String::from_utf8_lossy(body).into_owned();
    }
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let mut out = String::with_capacity(160);
    let mut o = Obj::open(&mut out);
    match op {
        M21Op::Shape => {
            let mask = at(0);
            if mask & 1 == 0 {
                const KINDS: [&str; 6] = [
                    "\"empty\"",
                    "\"rect\"",
                    "\"ellipse\"",
                    "\"path\"",
                    "\"star\"",
                    "null",
                ];
                o.key("kind")
                    .push_str(KINDS[usize::from(at(1)) % KINDS.len()]);
            }
            if mask & 2 == 0 {
                let k = o.key("rect");
                k.push_str("{\"x\":");
                write_fixed_coord(k, at(2));
                k.push_str(",\"y\":");
                write_fixed_coord(k, at(3));
                k.push_str(",\"w\":");
                write_fixed_len(k, at(4));
                k.push_str(",\"h\":");
                write_fixed_len(k, at(5));
                k.push('}');
            }
            if mask & 4 == 0 {
                let sub_n = usize::from(at(6) % 4);
                let k = o.key("path");
                k.push('[');
                for s in 0..sub_n {
                    if s > 0 {
                        k.push(',');
                    }
                    let tag = at(7 + s * 2);
                    match tag {
                        // 不正 FixedPointList 文字列（不正 base64url・パディング付き・切り詰め varint・非文字列）
                        0xF0 => k.push_str("\"!!!\""),
                        0xF1 => k.push_str("\"AAA=\""),
                        0xF2 => k.push_str("\"gA\""),
                        0xF3 => k.push_str("\"////\""),
                        0xF4 => k.push_str("123"),
                        _ => {
                            let vn = usize::from(at(8 + s * 2) % 7);
                            let mut pts = Vec::with_capacity(vn);
                            for v in 0..vn {
                                let bx = at(12 + s * 8 + v * 2);
                                let by = at(13 + s * 8 + v * 2);
                                pts.push(IPoint {
                                    x: (i64::from(bx % 40) - 4) * 128,
                                    y: (i64::from(by % 40) - 4) * 128,
                                });
                            }
                            let packed = FixedPointList(pts).pack();
                            let _ = write!(k, "\"{packed}\"");
                        }
                    }
                }
                k.push(']');
            }
            if mask & 8 == 0 {
                const RULES: [&str; 3] = ["\"nonzero\"", "\"evenodd\"", "\"winding\""];
                o.key("fillRule")
                    .push_str(RULES[usize::from(at(9)) % RULES.len()]);
            }
            if mask & 16 == 0 {
                o.key("antialias")
                    .push_str(if at(10) & 1 == 0 { "true" } else { "false" });
            }
            if mask & 32 == 0 {
                const FMTS: [&str; 4] = ["\"gray8\"", "\"gray16\"", "\"rgb8\"", "null"];
                o.key("format")
                    .push_str(FMTS[usize::from(at(11)) % FMTS.len()]);
            }
            if mask & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M21Op::Paint => {
            let mask = at(0);
            if mask & 1 == 0 {
                let count = usize::from(at(1) % 4);
                let k = o.key("actions");
                k.push('[');
                for i in 0..count {
                    if i > 0 {
                        k.push(',');
                    }
                    let base = 2 + i * 7;
                    let mode = match at(base) % 3 {
                        0 => "\"add\"",
                        1 => "\"subtract\"",
                        _ => "\"multiply\"",
                    };
                    let val = at(base + 1);
                    let shape = match at(base + 2) % 3 {
                        0 => "\"circle\"",
                        1 => "\"square\"",
                        _ => "\"star\"",
                    };
                    let size = match at(base + 3) {
                        0xF0 => 0u16,
                        0xF1 => 256u16,
                        v => u16::from((v % 9) + 1),
                    };
                    let pts_json = match at(base + 4) {
                        0xF0 => "\"\"".to_string(),    // 空点列（拒否）
                        0xF1 => "\"!!!\"".to_string(), // 不正 base64url（拒否）
                        _ => {
                            let pn = usize::from((at(base + 4) % 4) + 1);
                            let mut pts = Vec::with_capacity(pn);
                            for p in 0..pn {
                                let x = i64::from(at(base + 5 + p) % 28) - 2;
                                let y = i64::from(at(base + 6 + p) % 28) - 2;
                                pts.push(IPoint { x, y });
                            }
                            format!("\"{}\"", PointList(pts).pack())
                        }
                    };
                    let _ = write!(
                        k,
                        "{{\"mode\":{mode},\"value\":{val},\"brush\":{{\"shape\":{shape},\"size\":{size}}},\"points\":{pts_json}}}"
                    );
                }
                k.push(']');
            }
            if mask & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M21Op::Combine => {
            let mask = at(0);
            if mask & 1 == 0 {
                const MODES: [&str; 5] = [
                    "\"add\"",
                    "\"subtract\"",
                    "\"intersect\"",
                    "\"xor\"",
                    "null",
                ];
                o.key("mode")
                    .push_str(MODES[usize::from(at(1)) % MODES.len()]);
            }
            if mask & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M21Op::Refine => {
            let mask = at(0);
            if mask & 1 == 0 {
                match at(1) {
                    0xF0 => o.key("morph").push_str("-101"),
                    0xF1 => o.key("morph").push_str("101"),
                    0xF2 => o.key("morph").push_str("1.5"),
                    0xF3 => o.key("morph").push_str("null"),
                    0xF4 => o.key("morph").push_str("-100"),
                    0xF5 => o.key("morph").push_str("100"),
                    v => {
                        let m = i32::from(v % 21) - 10;
                        let _ = write!(o.key("morph"), "{m}");
                    }
                }
            }
            if mask & 2 == 0 {
                let code = at(2);
                if code >= 0xF0 {
                    write_f64_code(o.key("feather"), code, 0.0, 250.0);
                } else {
                    // 0..=24.0 px の実用域を高頻度で踏みつつ境界もカバー
                    let f = f64::from(code % 49) * 0.5;
                    let _ = write!(o.key("feather"), "{f}");
                }
            }
            if mask & 4 == 0 {
                o.key("invert")
                    .push_str(if at(3) & 1 == 0 { "false" } else { "true" });
            }
            if mask & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M21Op::Wand => {
            let mask = at(0);
            if mask & 1 == 0 {
                let k = o.key("at");
                k.push_str("{\"x\":");
                write_i64_coord(k, at(1));
                k.push_str(",\"y\":");
                write_i64_coord(k, at(2));
                k.push('}');
            }
            if mask & 2 == 0 {
                match at(3) {
                    0xF0 => o.key("tolerance").push_str("-1"),
                    0xF1 => o.key("tolerance").push_str("256"),
                    0xF2 => o.key("tolerance").push_str("12.5"),
                    v => {
                        let _ = write!(o.key("tolerance"), "{v}");
                    }
                }
            }
            if mask & 4 == 0 {
                const CONNS: [&str; 3] = ["\"four\"", "\"eight\"", "\"six\""];
                o.key("connectivity")
                    .push_str(CONNS[usize::from(at(4)) % CONNS.len()]);
            }
            if mask & 8 == 0 {
                o.key("contiguous")
                    .push_str(if at(5) & 1 == 0 { "true" } else { "false" });
            }
            if mask & 16 == 0 {
                const FMTS: [&str; 3] = ["\"gray8\"", "\"gray16\"", "\"rgba8\""];
                o.key("format")
                    .push_str(FMTS[usize::from(at(6)) % FMTS.len()]);
            }
            if mask & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M21Op::ColorRange => {
            let mask = at(0);
            if mask & 1 == 0 {
                match at(1) {
                    0xF0 => o.key("color").push_str("[0,0]"),
                    0xF1 => o.key("color").push_str("[0,0,0,255]"),
                    0xF2 => o.key("color").push_str("[0,0,256]"),
                    0xF3 => o.key("color").push_str("\"#ffffff\""),
                    _ => {
                        let _ = write!(o.key("color"), "[{},{},{}]", at(1), at(2), at(3));
                    }
                }
            }
            if mask & 2 == 0 {
                match at(4) {
                    0xF0 => o.key("tolerance").push_str("256"),
                    0xF1 => o.key("tolerance").push_str("-1"),
                    v => {
                        let _ = write!(o.key("tolerance"), "{v}");
                    }
                }
            }
            if mask & 4 == 0 {
                match at(5) {
                    0xF0 => o.key("softness").push_str("256"),
                    0xF1 => o.key("softness").push_str("-1"),
                    v => {
                        let _ = write!(o.key("softness"), "{v}");
                    }
                }
            }
            if mask & 8 == 0 {
                const FMTS: [&str; 3] = ["\"gray8\"", "\"gray16\"", "\"rgb8\""];
                o.key("format")
                    .push_str(FMTS[usize::from(at(6)) % FMTS.len()]);
            }
            if mask & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M21Op::Fill => {
            let mask = at(0);
            if mask & 1 == 0 {
                match at(1) {
                    0xF0 => o.key("color").push_str("[0,0,0]"),
                    0xF1 => o.key("color").push_str("[0,0,0,256]"),
                    0xF2 => o.key("color").push_str("[-1,0,0,0]"),
                    _ => {
                        let _ = write!(o.key("color"), "[{},{},{},{}]", at(1), at(2), at(3), at(4));
                    }
                }
            }
            if mask & 2 == 0 {
                write_f64_code(o.key("opacity"), at(5), 0.0, 1.0);
            }
            if mask & 4 == 0 {
                const BLENDS: [&str; 4] = ["\"over\"", "\"replace\"", "\"multiply\"", "null"];
                o.key("blend")
                    .push_str(BLENDS[usize::from(at(6)) % BLENDS.len()]);
            }
            if mask & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M21Op::Erase => {
            let mask = at(0);
            if mask & 1 == 0 {
                write_f64_code(o.key("opacity"), at(1), 0.0, 1.0);
            }
            if mask & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
    }
    drop(o);
    out
}

fn unknown_key(v: &serde_json::Value, allowed: &[&str]) -> Option<String> {
    let obj = v.as_object()?;
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            return Some(k.clone());
        }
    }
    None
}

fn as_exact_u64(val: &serde_json::Value) -> Option<u64> {
    if let Some(u) = val.as_u64() {
        Some(u)
    } else if let Some(f) = val.as_f64() {
        if !f.is_finite() || f < 0.0 || f > (u64::MAX as f64) || f.fract() != 0.0 {
            return None;
        }
        let u = f as u64;
        ((u as f64) == f).then_some(u)
    } else {
        None
    }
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

fn bad_u64(v: &serde_json::Value, key: &str, lo: u64, hi: u64) -> bool {
    let Some(val) = v.get(key) else {
        return false;
    };
    !as_exact_u64(val).is_some_and(|n| (lo..=hi).contains(&n))
}

fn bad_i64(v: &serde_json::Value, key: &str, lo: i64, hi: i64) -> bool {
    let Some(val) = v.get(key) else {
        return false;
    };
    !as_exact_i64(val).is_some_and(|n| (lo..=hi).contains(&n))
}

fn bad_f64(v: &serde_json::Value, key: &str, lo: f64, hi: f64) -> bool {
    let Some(val) = v.get(key) else {
        return false;
    };
    let Some(n) = val.as_f64() else {
        return true;
    };
    !n.is_finite() || n < lo || n > hi
}

fn bad_bool(v: &serde_json::Value, key: &str) -> bool {
    v.get(key).is_some_and(|val| !val.is_boolean())
}

fn bad_word(v: &serde_json::Value, key: &str, allowed: &[&str]) -> bool {
    let Some(val) = v.get(key) else {
        return false;
    };
    !val.as_str().is_some_and(|s| allowed.contains(&s))
}

/// 引数が M21 の凍結した範囲の外・型違い・未知の項目ならその理由を返す。
pub fn out_of_frozen_range(op: M21Op, v: &serde_json::Value) -> Option<String> {
    if !v.is_object() {
        return Some("not-object".into());
    }
    match op {
        M21Op::Shape => {
            if let Some(k) = unknown_key(
                v,
                &["kind", "rect", "path", "fillRule", "antialias", "format"],
            ) {
                return Some(k);
            }
            if bad_word(v, "kind", &["empty", "rect", "ellipse", "path"]) {
                return Some("kind".into());
            }
            if let Some(rect) = v.get("rect") {
                if !rect.is_object() {
                    return Some("rect".into());
                }
                if let Some(k) = unknown_key(rect, &["x", "y", "w", "h"]) {
                    return Some(format!("rect.{k}"));
                }
                for axis in ["x", "y"] {
                    let Some(val) = rect.get(axis) else {
                        return Some(format!("rect.{axis}"));
                    };
                    if !as_exact_i64(val).is_some_and(fixed_coord_ok) {
                        return Some(format!("rect.{axis}"));
                    }
                }
                for dim in ["w", "h"] {
                    let Some(val) = rect.get(dim) else {
                        return Some(format!("rect.{dim}"));
                    };
                    if !as_exact_u64(val).is_some_and(fixed_len_ok) {
                        return Some(format!("rect.{dim}"));
                    }
                }
            }
            if let Some(path) = v.get("path") {
                let Some(arr) = path.as_array() else {
                    return Some("path".into());
                };
                if arr.len() > MAX_PATH_SUBPATHS {
                    return Some("path.subpaths".into());
                }
                let mut total = 0usize;
                for item in arr {
                    let Some(s) = item.as_str() else {
                        return Some("path.item".into());
                    };
                    let Ok(fp) = FixedPointList::unpack(s) else {
                        return Some("path.unpack".into());
                    };
                    total = total.saturating_add(fp.0.len());
                    if total > MAX_PATH_VERTICES {
                        return Some("path.vertices".into());
                    }
                }
            }
            if bad_word(v, "fillRule", &["nonzero", "evenodd"]) {
                return Some("fillRule".into());
            }
            if bad_bool(v, "antialias") {
                return Some("antialias".into());
            }
            if bad_word(v, "format", &["gray8", "gray16"]) {
                return Some("format".into());
            }
            None
        }
        M21Op::Paint => {
            if let Some(k) = unknown_key(v, &["actions"]) {
                return Some(k);
            }
            if let Some(acts) = v.get("actions") {
                let Some(arr) = acts.as_array() else {
                    return Some("actions".into());
                };
                for item in arr {
                    if !item.is_object() {
                        return Some("actions.item".into());
                    }
                    if let Some(k) = unknown_key(item, &["mode", "value", "brush", "points"]) {
                        return Some(format!("actions.{k}"));
                    }
                    if item.get("mode").is_none() || bad_word(item, "mode", &["add", "subtract"]) {
                        return Some("actions.mode".into());
                    }
                    if bad_u64(item, "value", 0, 255) {
                        return Some("actions.value".into());
                    }
                    let Some(brush) = item.get("brush") else {
                        return Some("actions.brush".into());
                    };
                    if !brush.is_object() {
                        return Some("actions.brush".into());
                    }
                    if let Some(k) = unknown_key(brush, &["shape", "size"]) {
                        return Some(format!("actions.brush.{k}"));
                    }
                    if brush.get("shape").is_none()
                        || bad_word(brush, "shape", &["circle", "square"])
                    {
                        return Some("actions.brush.shape".into());
                    }
                    if brush.get("size").is_none() || bad_u64(brush, "size", 1, 255) {
                        return Some("actions.brush.size".into());
                    }
                    let Some(pts_s) = item.get("points").and_then(serde_json::Value::as_str) else {
                        return Some("actions.points".into());
                    };
                    let Ok(pts) = PointList::unpack(pts_s) else {
                        return Some("actions.points.unpack".into());
                    };
                    if pts.0.is_empty() {
                        return Some("actions.points.empty".into());
                    }
                }
            }
            None
        }
        M21Op::Combine => {
            if let Some(k) = unknown_key(v, &["mode"]) {
                return Some(k);
            }
            if bad_word(v, "mode", &["add", "subtract", "intersect"]) {
                return Some("mode".into());
            }
            None
        }
        M21Op::Refine => {
            if let Some(k) = unknown_key(v, &["morph", "feather", "invert"]) {
                return Some(k);
            }
            if bad_i64(v, "morph", -100, 100) {
                return Some("morph".into());
            }
            if bad_f64(v, "feather", 0.0, 250.0) {
                return Some("feather".into());
            }
            if bad_bool(v, "invert") {
                return Some("invert".into());
            }
            None
        }
        M21Op::Wand => {
            if let Some(k) = unknown_key(
                v,
                &["at", "tolerance", "connectivity", "contiguous", "format"],
            ) {
                return Some(k);
            }
            if let Some(at) = v.get("at") {
                if !at.is_object() {
                    return Some("at".into());
                }
                if let Some(k) = unknown_key(at, &["x", "y"]) {
                    return Some(format!("at.{k}"));
                }
                for axis in ["x", "y"] {
                    let Some(val) = at.get(axis) else {
                        return Some(format!("at.{axis}"));
                    };
                    if !as_exact_i64(val).is_some_and(coord_ok) {
                        return Some(format!("at.{axis}"));
                    }
                }
            }
            if bad_u64(v, "tolerance", 0, 255) {
                return Some("tolerance".into());
            }
            if bad_word(v, "connectivity", &["four", "eight"]) {
                return Some("connectivity".into());
            }
            if bad_bool(v, "contiguous") {
                return Some("contiguous".into());
            }
            if bad_word(v, "format", &["gray8", "gray16"]) {
                return Some("format".into());
            }
            None
        }
        M21Op::ColorRange => {
            if let Some(k) = unknown_key(v, &["color", "tolerance", "softness", "format"]) {
                return Some(k);
            }
            if let Some(col) = v.get("color") {
                let Some(arr) = col.as_array() else {
                    return Some("color".into());
                };
                if arr.len() != 3
                    || !arr
                        .iter()
                        .all(|x| as_exact_u64(x).is_some_and(|n| n <= 255))
                {
                    return Some("color".into());
                }
            }
            if bad_u64(v, "tolerance", 0, 255) {
                return Some("tolerance".into());
            }
            if bad_u64(v, "softness", 0, 255) {
                return Some("softness".into());
            }
            if bad_word(v, "format", &["gray8", "gray16"]) {
                return Some("format".into());
            }
            None
        }
        M21Op::Fill => {
            if let Some(k) = unknown_key(v, &["color", "opacity", "blend"]) {
                return Some(k);
            }
            if let Some(col) = v.get("color") {
                let Some(arr) = col.as_array() else {
                    return Some("color".into());
                };
                if arr.len() != 4
                    || !arr
                        .iter()
                        .all(|x| as_exact_u64(x).is_some_and(|n| n <= 255))
                {
                    return Some("color".into());
                }
            }
            if bad_f64(v, "opacity", 0.0, 1.0) {
                return Some("opacity".into());
            }
            if bad_word(v, "blend", &["over", "replace"]) {
                return Some("blend".into());
            }
            None
        }
        M21Op::Erase => {
            if let Some(k) = unknown_key(v, &["opacity"]) {
                return Some(k);
            }
            if bad_f64(v, "opacity", 0.0, 1.0) {
                return Some("opacity".into());
            }
            None
        }
    }
}

/// [`check_m21_text`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum M21Outcome {
    /// 読み込み・compile・上限検査が拒否した。
    Refused,
    /// 描画・決定性・キャッシュ一致・範囲一致・レベル 1/2・`apply_appended` の全検査を通過した。
    Rendered,
}

fn load_op_graph(
    engine: &Engine,
    op: M21Op,
    params: &[u8],
    input_count: usize,
    seed: u64,
) -> Result<Option<Graph>, EngineError> {
    let internal = |m: String| EngineError::Internal(format!("{}：{m}", op.id()));
    let inputs: Vec<InputSlot> = (0..input_count)
        .map(|i| InputSlot {
            id: InputId(i as u16),
            role: if i == 0 {
                InputRole::Primary
            } else {
                InputRole::Fixed {
                    hash: Digest([i as u8; 32]),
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
    let template = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs,
        nodes: vec![Node {
            id: NodeId(1),
            op: op.id().to_string(),
            v: op.version(),
            params: serde_json::json!({}),
            inputs: node_inputs,
            seed,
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
    let canon = template.to_canonical_json()?;
    let mark = br#""params":{}"#;
    let at = canon
        .windows(mark.len())
        .position(|w| w == mark.as_slice())
        .ok_or_else(|| internal("文書の型に引数のフラグがありません".into()))?;
    let head = at + br#""params":"#.len();
    let mut raw = Vec::with_capacity(canon.len() + params.len());
    raw.extend_from_slice(&canon[..head]);
    raw.extend_from_slice(params);
    raw.extend_from_slice(&canon[at + mark.len()..]);
    let g = match engine.load(&raw) {
        Ok(g) => g,
        Err(e @ EngineError::Internal(_)) => return Err(e),
        Err(_) => return Ok(None),
    };
    let mut want = template;
    if let (Some(w), Some(n)) = (want.nodes.first_mut(), g.nodes.first()) {
        w.params = n.params.clone();
    }
    Ok((g == want).then_some(g))
}

fn shape_matches(inferred: Shape, actual: Shape) -> bool {
    let dim_ok = |d: Dim, n: u64| match d {
        Dim::Exact(e) => e == n,
        Dim::AtMost(m) => n <= m,
    };
    match (inferred, actual) {
        (
            Shape::Image {
                w: iw,
                h: ih,
                fmt: ifmt,
            },
            Shape::Image {
                w: Dim::Exact(aw),
                h: Dim::Exact(ah),
                fmt: afmt,
            },
        ) => dim_ok(iw, aw) && dim_ok(ih, ah) && ifmt == afmt,
        _ => false,
    }
}

/// 1 件の M21 引数ファズ入力を検証する（見つけた不具合は `Err(EngineError::Internal(_))`）。
pub fn m21_args_case(data: &[u8]) -> Result<M21Outcome, EngineError> {
    let head = M21ArgsHead::read(data);
    let op = head.op();
    let body = data.get(M21_ARGS_HEADER..).unwrap_or(&[]);
    let text = params_text(op, body);
    let inputs = build_inputs(&head)?;
    let limits = Limits {
        max_dim: FUZZ_MAX_DIM,
        max_pixels: FUZZ_MAX_PIXELS,
        ..Limits::default()
    };
    let engine = Engine::with_limits(limits.clone())?;
    check_m21_text(&engine, &limits, op, text.as_bytes(), &inputs, &head)
}

/// 引数の JSON テキストを 1 ノード文書に差し込み、M21 の全不変条件を照合する。
pub fn check_m21_text(
    engine: &Engine,
    limits: &Limits,
    op: M21Op,
    params: &[u8],
    inputs: &[Value],
    head: &M21ArgsHead,
) -> Result<M21Outcome, EngineError> {
    let internal = |m: String| EngineError::Internal(format!("{}：{m}", op.id()));
    let Some(g) = load_op_graph(engine, op, params, inputs.len(), u64::from(head.seed))? else {
        return Ok(M21Outcome::Refused);
    };
    let shapes: BTreeMap<InputId, Shape> = inputs
        .iter()
        .enumerate()
        .map(|(i, v)| (InputId(i as u16), v.shape()))
        .collect();
    let Ok(plan) = engine.compile(&g, &shapes) else {
        return Ok(M21Outcome::Refused);
    };

    // 0. 凍結範囲外・Indexed8 wand 制約違反の受け入れ禁止
    if let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(params) {
        if let Some(key) = out_of_frozen_range(op, &parsed) {
            return Err(internal(format!(
                "凍結した範囲の外の {key} を受け付けました"
            )));
        }
        if op == M21Op::Wand
            && matches!(
                shapes.get(&InputId(0)),
                Some(Shape::Image {
                    fmt: PixelFormat::Indexed8,
                    ..
                })
            )
        {
            let tol = parsed.get("tolerance").and_then(as_exact_u64).unwrap_or(32);
            if tol != 0 {
                return Err(internal(format!(
                    "Indexed8 の mask.wand で非ゼロ tolerance={tol} を受け付けました"
                )));
            }
        }
    }

    let spec = EstimateSpec::new(2).all_inputs(&plan, Source::Held);
    if let Err(e) = engine.estimate(&plan, &spec, None) {
        return match e {
            EngineError::Internal(_) => Err(e),
            _ => Ok(M21Outcome::Refused),
        };
    }

    let values: BTreeMap<InputId, InputValue> = inputs
        .iter()
        .enumerate()
        .map(|(i, v)| {
            (
                InputId(i as u16),
                InputValue {
                    value: v.clone(),
                    source: Digest([head.seed.wrapping_add(i as u8); 32]),
                },
            )
        })
        .collect();
    let first = match engine.render(&plan, &values, &NoMonitor) {
        Ok(r) => r,
        Err(EngineError::Limit(_)) => return Ok(M21Outcome::Refused),
        Err(e) => return Err(internal(format!("描画が失敗しました: {e}"))),
    };
    let out = first
        .outputs
        .first()
        .ok_or_else(|| internal("出力がありません".into()))?;
    let inferred = plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == OutputId(0))
        .map(|(_, s)| s)
        .ok_or_else(|| internal("出力の形がありません".into()))?;
    if !shape_matches(inferred, out.value.shape()) {
        return Err(internal(format!(
            "推論した形 {inferred:?} と実際の形 {:?} が違います",
            out.value.shape()
        )));
    }

    // 1. 決定性：別エンジンで描き直してダイジェストと警告が一致すること
    let fresh = Engine::with_limits(limits.clone())?;
    let plan2 = fresh
        .compile(&g, &shapes)
        .map_err(|e| internal(format!("2 回目の compile が失敗しました: {e}")))?;
    let second = fresh
        .render(&plan2, &values, &NoMonitor)
        .map_err(|e| internal(format!("2 回目の描画が失敗しました: {e}")))?;
    let d1 = out
        .value
        .digest()
        .map_err(|e| internal(format!("ダイジェストを作れません: {e}")))?;
    let d2 = second
        .outputs
        .first()
        .ok_or_else(|| internal("2 回目の出力がありません".into()))?
        .value
        .digest()
        .map_err(|e| internal(format!("2 回目のダイジェストを作れません: {e}")))?;
    if d1 != d2 {
        return Err(internal("2 回の描画でダイジェストが違いました".into()));
    }
    let w1: Vec<String> = first.warnings.iter().map(|w| format!("{w:?}")).collect();
    let w2: Vec<String> = second.warnings.iter().map(|w| format!("{w:?}")).collect();
    if w1 != w2 {
        return Err(internal(format!(
            "2 回の描画で警告が違いました: {w1:?} vs {w2:?}"
        )));
    }

    let mut fp_in = BTreeMap::new();
    for (i, v) in inputs.iter().enumerate() {
        fp_in.insert(
            InputId(i as u16),
            FingerprintedInput::new(v.clone(), Digest([head.seed.wrapping_add(i as u8); 32]))?,
        );
    }

    // 2. キャッシュの経路（冷えた・温まった verify_hits: true）
    let mut cache = NodeCache::new(16 << 20);
    for (label, verify_hits) in [("冷えた", false), ("温まった", true)] {
        let opts = RenderOptions {
            digests: true,
            verify_hits,
            ..RenderOptions::default()
        };
        let got = engine
            .render_cached(&plan, &fp_in, &mut cache, &opts, &NoMonitor)
            .map_err(|e| internal(format!("キャッシュの経路（{label}）が失敗しました: {e}")))?;
        let cd = got.outputs.first().and_then(|o| o.digest);
        if cd != Some(d1) {
            return Err(internal(format!(
                "キャッシュの経路（{label}）のダイジェストが一致しません"
            )));
        }
    }

    // 3. 範囲の描画と全体のビット一致（REGION = true 操作は fallbacks == 0、複数タイル時は角タイルも検証）
    if let Value::Image(img) = &out.value {
        let (ow, oh) = (img.px.width(), img.px.height());
        if ow > 0 && oh > 0 {
            let rect = if head.multi_tile() && ow > 256 && oh > 256 {
                // 複数タイル時の角タイル (1,1)
                IRect::new(256, 256, ow - 256, oh - 256)
            } else {
                let rx = u32::from(head.region & 0x0F) % ow;
                let ry = u32::from(head.region >> 4) % oh;
                let rw = ((ow - rx) / 2).max(1);
                let rh = ((oh - ry) / 2).max(1);
                IRect::new(i64::from(rx), i64::from(ry), rw, rh)
            };
            let mut area_cache = NodeCache::new(16 << 20);
            let req = AreaRequest {
                output: OutputId(0),
                area: Area::rect(0, rect),
            };
            let partial = engine
                .render_area(&plan, &fp_in, &mut area_cache, &req, None, &NoMonitor)
                .map_err(|e| internal(format!("範囲の描画が失敗しました: {e}")))?;
            if op.is_regional() && partial.stats.fallbacks != 0 {
                return Err(internal(format!(
                    "範囲の描画 {rect:?} で申告外のタイル参照（fallback={}）が発生しました",
                    partial.stats.fallbacks
                )));
            }
            let bpp = img.px.format().bytes_per_pixel();
            let mut full_buf = vec![0u8; (rect.w as usize) * (rect.h as usize) * bpp];
            let mut part_buf = vec![0u8; (rect.w as usize) * (rect.h as usize) * bpp];
            img.px
                .read_rect(rect, &mut full_buf)
                .map_err(|e| internal(format!("全体から読めません: {e}")))?;
            partial
                .value
                .read_rect(0, rect, &mut part_buf)
                .map_err(|e| internal(format!("範囲の結果から読めません: {e}")))?;
            if full_buf != part_buf {
                return Err(internal(format!(
                    "範囲の描画 {rect:?} が全体と一致しません"
                )));
            }
            if img.px.palette().map(Arc::as_ref) != partial.value.palette() {
                return Err(internal("範囲の描画でパレットが一致しません".into()));
            }
        }
    }

    // 4. プレビューレベル 1・レベル 2 の計画と描画（flags & 2 で上流 adjust.exposure＋Reach::Empty ダミーキャリアも検証）
    for level in [1u8, 2u8] {
        match engine.plan_level(&plan, level) {
            Ok(lp) => {
                let mut lvl_cache = NodeCache::new(16 << 20);
                let lp_in: BTreeMap<InputId, FingerprintedInput> = lp
                    .plan
                    .input_ids()
                    .into_iter()
                    .filter_map(|id| fp_in.get(&id).cloned().map(|v| (id, v)))
                    .collect();
                if let Err(e) = engine.render_cached(
                    &lp.plan,
                    &lp_in,
                    &mut lvl_cache,
                    &RenderOptions::default(),
                    &NoMonitor,
                ) && !matches!(e, EngineError::Limit(_))
                {
                    return Err(internal(format!(
                        "レベル {level} の描画が失敗しました: {e}"
                    )));
                }
            }
            Err(EngineError::Limit(_)) => {}
            Err(e) => {
                return Err(internal(format!(
                    "レベル {level} の計画が失敗しました: {e}"
                )));
            }
        }
    }

    // 4b. Reach::Empty ダミーキャリア経路（adjust.exposure → mask.shape(empty) → mask.paint のレベル 1/2）
    if (head.flags & 2) != 0
        && matches!(op, M21Op::Shape | M21Op::Paint)
        && let Some(Shape::Image { fmt, .. }) = shapes.get(&InputId(0))
        && *fmt != PixelFormat::Indexed8
    {
        let mut carrier_g = Graph::new_single();
        carrier_g.nodes.push(Node {
            id: NodeId(1),
            op: "adjust.exposure".into(),
            v: 1,
            params: serde_json::json!({ "ev": 0.25 }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        });
        carrier_g.nodes.push(Node {
            id: NodeId(2),
            op: "mask.shape".into(),
            v: 1,
            params: serde_json::json!({ "kind": "empty", "format": "gray8" }),
            inputs: vec![PortRef::Node { id: NodeId(1) }],
            seed: 2,
            enabled: true,
            meta: None,
        });
        let paint_params = if op == M21Op::Paint {
            g.nodes
                .first()
                .map(|n| n.params.clone())
                .unwrap_or_else(|| serde_json::json!({ "actions": [] }))
        } else {
            serde_json::json!({ "actions": [] })
        };
        carrier_g.nodes.push(Node {
            id: NodeId(3),
            op: "mask.paint".into(),
            v: 1,
            params: paint_params,
            inputs: vec![PortRef::Node { id: NodeId(2) }],
            seed: 3,
            enabled: true,
            meta: None,
        });
        carrier_g.nodes.push(Node {
            id: NodeId(4),
            op: "layer.blend".into(),
            v: 1,
            params: serde_json::json!({ "mode": "normal", "opacity": 0.8, "offset": { "x": 0, "y": 0 } }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(1) },
                PortRef::Node { id: NodeId(3) },
            ],
            seed: 4,
            enabled: true,
            meta: None,
        });
        carrier_g.outputs[0].from = PortRef::Node { id: NodeId(4) };
        carrier_g.next_id = 5;
        let in0_shapes = BTreeMap::from([(InputId(0), shapes[&InputId(0)])]);
        let in0_fp = BTreeMap::from([(InputId(0), fp_in[&InputId(0)].clone())]);
        if let Ok(cp) = engine.compile(&carrier_g, &in0_shapes) {
            for level in [1u8, 2u8] {
                let lp = engine
                    .plan_level(&cp, level)
                    .map_err(|e| internal(format!("ダミーキャリアレベル {level} 計画失敗: {e}")))?;
                let mut c = NodeCache::new(16 << 20);
                let lp_in: BTreeMap<InputId, FingerprintedInput> = lp
                    .plan
                    .input_ids()
                    .into_iter()
                    .filter_map(|id| in0_fp.get(&id).cloned().map(|v| (id, v)))
                    .collect();
                if let Err(e) = engine.render_cached(
                    &lp.plan,
                    &lp_in,
                    &mut c,
                    &RenderOptions::default(),
                    &NoMonitor,
                ) && !matches!(e, EngineError::Limit(_))
                {
                    return Err(internal(format!(
                        "ダミーキャリアレベル {level} 描画失敗: {e}"
                    )));
                }
            }
        }
    }

    // 5. mask.paint の apply_appended 一致検査（先頭 prefix をキャッシュ後に残りを AppendItems で追記して d1 と一致）
    if op == M21Op::Paint
        && let Some(acts) = g
            .nodes
            .first()
            .and_then(|n| n.params.get("actions"))
            .and_then(serde_json::Value::as_array)
        && !acts.is_empty()
    {
        let split = acts.len() / 2;
        let mut g_pre = g.clone();
        if let Some(n) = g_pre.nodes.first_mut() {
            n.params = serde_json::json!({ "actions": acts[..split] });
        }
        let mut sess =
            EditSession::open(engine, &g_pre, Digest([0u8; 32]), HistoryLimits::default())
                .map_err(|e| internal(format!("append 用セッションを開けません: {e}")))?;
        let p_pre = engine
            .compile_snapshot(sess.current(), &shapes, None)
            .map_err(|e| internal(format!("append 前 compile 失敗: {e}")))?;
        let mut app_cache = NodeCache::new(16 << 20);
        let opts = RenderOptions {
            digests: true,
            ..RenderOptions::default()
        };
        engine
            .render_cached(&p_pre, &fp_in, &mut app_cache, &opts, &NoMonitor)
            .map_err(|e| internal(format!("append 前描画失敗: {e}")))?;
        let tail: Vec<serde_json::Value> = acts[split..].to_vec();
        sess.commit(
            engine,
            Edit::AppendItems {
                node: NodeId(1),
                field: "actions".into(),
                items: tail,
            },
            CommitMode::Step,
        )
        .map_err(|e| internal(format!("AppendItems 失敗: {e}")))?;
        let p_after = engine
            .compile_snapshot(sess.current(), &shapes, Some(&p_pre))
            .map_err(|e| internal(format!("append 後 compile 失敗: {e}")))?;
        let got = engine
            .render_cached(&p_after, &fp_in, &mut app_cache, &opts, &NoMonitor)
            .map_err(|e| internal(format!("append 後描画失敗: {e}")))?;
        let d_app = got.outputs.first().and_then(|o| o.digest);
        if d_app != Some(d1) {
            return Err(internal(
                "mask.paint の apply_appended 結果が全体再描画と一致しません".into(),
            ));
        }
    }

    Ok(M21Outcome::Rendered)
}

/// ファズの入口（`fuzz/fuzz_targets/m21_args.rs`・`tests/fuzz_smoke.rs`）。見つけた不具合は `Err(String)`。
pub fn fuzz_m21_args(data: &[u8]) -> Result<(), String> {
    let r = super::catch_own_panic(|| m21_args_case(data).map(|_| ()));
    match r {
        Err(at) => Err(format!("m21_args: 自前のコードの panic（{at}）")),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(())) => Ok(()),
    }
}

/// M21 全 8 操作の有効・境界・角タイル・ダミーキャリア・拒否ケースを網羅するシード。
pub fn m21_args_seeds() -> Result<Vec<Vec<u8>>, EngineError> {
    let engine = Engine::new()?;
    let mut seeds = Vec::new();
    let push_json = |seeds: &mut Vec<Vec<u8>>, head: M21ArgsHead, j: &serde_json::Value| {
        let mut b = head.bytes().to_vec();
        if let Ok(text) = serde_json::to_vec(j) {
            b.extend_from_slice(&text);
            seeds.push(b);
        }
    };
    let push_raw = |seeds: &mut Vec<Vec<u8>>, head: M21ArgsHead, body: &[u8]| {
        let mut b = head.bytes().to_vec();
        b.extend_from_slice(body);
        seeds.push(b);
    };

    for (idx, &op) in M21Op::ALL.iter().enumerate() {
        if let Some(reg) = engine.registry().get(op.id(), op.version()) {
            for (k, ex) in reg.examples()?.into_iter().enumerate() {
                let head = M21ArgsHead {
                    op: op.code(),
                    fmt_a: if op == M21Op::Wand && ex.name.contains("indexed") {
                        8 // Indexed8
                    } else {
                        ((idx + k) % 8) as u8
                    },
                    fmt_b: (k % 2) as u8,
                    w: 15,
                    h: 11,
                    pattern: ((idx + k) % 5) as u8,
                    seed: (idx * 11 + k + 1) as u8,
                    region: 0x23,
                    flags: if matches!(op, M21Op::Shape | M21Op::Paint) {
                        2 // Reach::Empty ダミーキャリア経路
                    } else {
                        (k & 1) as u8
                    },
                    ..M21ArgsHead::default()
                };
                push_json(&mut seeds, head, &ex.params);
            }
        }
        // 構造化バイナリシード
        push_raw(
            &mut seeds,
            M21ArgsHead {
                op: op.code(),
                fmt_a: (idx % 8) as u8,
                fmt_b: (idx & 1) as u8,
                w: 17,
                h: 13,
                pattern: 3,
                seed: (idx + 7) as u8,
                region: 0x31,
                flags: 1,
                ..M21ArgsHead::default()
            },
            &[
                0x00, 0x02, 0x28, 0x24, 0x40, 0x38, 0x02, 0x01, 0x04, 0x00, 0x01, 0x00, 0x10, 0x14,
                0x20, 0x18, 0x16, 0x28,
            ],
        );
        // 拒否種（未知の項目）
        push_json(
            &mut seeds,
            M21ArgsHead {
                op: op.code(),
                w: 8,
                h: 8,
                ..M21ArgsHead::default()
            },
            &serde_json::json!({ "unknownField": 1 }),
        );
    }

    let valid_path = FixedPointList(vec![
        IPoint {
            x: 2 * 256,
            y: 2 * 256,
        },
        IPoint {
            x: 14 * 256,
            y: 3 * 256,
        },
        IPoint {
            x: 10 * 256,
            y: 12 * 256,
        },
    ])
    .pack();
    let valid_pts = PointList(vec![IPoint { x: 2, y: 2 }, IPoint { x: 12, y: 9 }]).pack();

    let extras: &[(M21ArgsHead, serde_json::Value)] = &[
        // mask.shape: 不正 FixedPointList 文字列拒否、範囲外 FixedRect 拒否、複数タイル角楕円
        (
            M21ArgsHead {
                op: M21Op::Shape.code(),
                w: 12,
                h: 12,
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "kind": "path", "path": ["!!!bad!!!"] }),
        ),
        (
            M21ArgsHead {
                op: M21Op::Shape.code(),
                w: 12,
                h: 12,
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "kind": "rect", "rect": { "x": FIXED_COORD_LIMIT + 1, "y": 0, "w": 256, "h": 256 } }),
        ),
        (
            M21ArgsHead {
                op: M21Op::Shape.code(),
                flags: 4 | 2, // 260×260 複数タイル角＋ダミーキャリア
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "kind": "path", "path": [valid_path], "fillRule": "evenodd", "antialias": true, "format": "gray16" }),
        ),
        // mask.paint: 2 ストローク（apply_appended 分割検証）＋ブラシサイズ 0 拒否＋不正入力 Rgb8 拒否
        (
            M21ArgsHead {
                op: M21Op::Paint.code(),
                fmt_a: 1, // Gray16
                w: 16,
                h: 16,
                pattern: 1, // Tile::Zero 起点
                flags: 2,   // ダミーキャリア
                ..M21ArgsHead::default()
            },
            serde_json::json!({
                "actions": [
                    { "mode": "add", "value": 255, "brush": { "shape": "circle", "size": 5 }, "points": valid_pts },
                    { "mode": "subtract", "value": 128, "brush": { "shape": "square", "size": 3 }, "points": valid_pts }
                ]
            }),
        ),
        (
            M21ArgsHead {
                op: M21Op::Paint.code(),
                w: 12,
                h: 12,
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "actions": [{ "mode": "add", "value": 255, "brush": { "shape": "circle", "size": 0 }, "points": valid_pts }] }),
        ),
        (
            M21ArgsHead {
                op: M21Op::Paint.code(),
                flags: 8, // 不正 Rgb8 入力 → 拒否
                w: 12,
                h: 12,
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "actions": [] }),
        ),
        // mask.refine: 複数タイル 260×260 角タイル (1,1) の morph＋feather 併用（最重要境界！）＋範囲外拒否
        (
            M21ArgsHead {
                op: M21Op::Refine.code(),
                fmt_a: 0,   // Gray8
                pattern: 2, // 角タイル Tile::Zero でハロー波及
                flags: 4,   // 260×260 複数タイル角テスト
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "morph": 12, "feather": 8.5, "invert": true }),
        ),
        (
            M21ArgsHead {
                op: M21Op::Refine.code(),
                fmt_a: 1, // Gray16
                pattern: 0,
                flags: 4, // 260×260 複数タイル角テスト
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "morph": -9, "feather": 14.0, "invert": false }),
        ),
        (
            M21ArgsHead {
                op: M21Op::Refine.code(),
                w: 10,
                h: 10,
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "morph": 101, "feather": 0.0, "invert": false }),
        ),
        // mask.wand: Indexed8 非ゼロ許容差拒否、Indexed8 許容差 0 許可、範囲外 tolerance 拒否
        (
            M21ArgsHead {
                op: M21Op::Wand.code(),
                fmt_a: 8, // Indexed8
                w: 12,
                h: 12,
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "at": { "x": 3, "y": 3 }, "tolerance": 1, "connectivity": "four", "contiguous": true }),
        ),
        (
            M21ArgsHead {
                op: M21Op::Wand.code(),
                fmt_a: 8, // Indexed8
                w: 12,
                h: 12,
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "at": { "x": 3, "y": 3 }, "tolerance": 0, "connectivity": "eight", "contiguous": false }),
        ),
        // mask.color_range: 4 要素 color 拒否、16bit 透明画素除外
        (
            M21ArgsHead {
                op: M21Op::ColorRange.code(),
                fmt_a: 3, // Rgba16
                w: 14,
                h: 10,
                pattern: 3,
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "color": [120, 80, 40], "tolerance": 30, "softness": 20, "format": "gray16" }),
        ),
        (
            M21ArgsHead {
                op: M21Op::ColorRange.code(),
                w: 10,
                h: 10,
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "color": [0, 0, 0, 255] }),
        ),
        // mask.fill / mask.erase: 複数タイル角・異サイズマスク・不正マスク拒否・opacity 範囲外拒否
        (
            M21ArgsHead {
                op: M21Op::Fill.code(),
                fmt_a: 0, // Rgb8
                fmt_b: 1, // Gray16
                flags: 4 | 1,
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "color": [220, 100, 40, 128], "opacity": 0.75, "blend": "replace" }),
        ),
        (
            M21ArgsHead {
                op: M21Op::Fill.code(),
                flags: 8, // 不正 Rgb8 マスク → 拒否
                w: 10,
                h: 10,
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "color": [0, 0, 0, 255], "opacity": 1.0, "blend": "over" }),
        ),
        (
            M21ArgsHead {
                op: M21Op::Erase.code(),
                fmt_a: 0, // Rgb8 → Rgba8 自動昇格
                fmt_b: 0, // Gray8
                flags: 4,
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "opacity": 1.0 }),
        ),
        (
            M21ArgsHead {
                op: M21Op::Erase.code(),
                w: 10,
                h: 10,
                ..M21ArgsHead::default()
            },
            serde_json::json!({ "opacity": 1.25 }),
        ),
    ];
    for (head, j) in extras {
        push_json(&mut seeds, *head, j);
    }
    Ok(seeds)
}
