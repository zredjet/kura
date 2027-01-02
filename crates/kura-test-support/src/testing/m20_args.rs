//! ファズの対象 `m20_args`（M20 段 8。`fuzz/` の cargo-fuzz と `tests/fuzz_smoke.rs` の `m20_args`）：
//! M20 で新設した全 3 操作（0 入力 `image.blank` v1・2〜3 入力 `layer.blend` v1・1 入力 `color.convert` v1。
//! docs/editing.md §20）の引数・形式組・任意マスク・ICC プロファイル・作業色空間（`None`/`Srgb`/`DisplayP3`）を
//! 変異させて小サイズ（1〜24 px）画像に適用する。[`super::m19_args`] と同じ構成。
//!
//! 入力のバイト列は見出し（[`M20_ARGS_HEADER`] = 12 バイト。[`M20ArgsHead`]）と本文。
//! 本文が `{` で始まれば引数の JSON そのもの、ほかは操作ごとの構造化記録から引数の JSON を組み立てる
//! （凍結した範囲の中・両端・すぐ外・`NaN`・`1e999`・型の違い・項目の省き・未知の項目を含む）。
//!
//! 確認すること（[`check_m20_text`]。見つけたい不具合は `Err(EngineError::Internal(_))`）：
//! - 範囲の外・型の違い・未知の項目・未知の綴りは読み込みと compile で弾かれる（[`out_of_frozen_range`]）。
//! - 落ちない・`Internal` を返さない・出力の形が `plan.output_shapes()` の推論と一致する。
//! - 2 回で同じ（決定的）：別のエンジンで描き直しても出力ダイジェストと警告が一致する。
//! - 範囲の描画が全体と一致する（`apply == apply_region` かつ `fallbacks == 0`）。
//! - キャッシュの経路（冷えた・温まった `verify_hits`）がキャッシュなしとダイジェスト・警告で一致する。
//! - プレビューレベル 1・レベル 2（`plan_level(1)`・`plan_level(2)`）の計画と描画が落ちずに終わる。

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use rand_chacha::rand_core::Rng;

use kura_engine::determinism;
use kura_engine::digest::Digest;
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, Node, NodeId,
    OutputId, OutputSpec, PortRef, RULES, SCHEMA, WorkingColorSpace,
};
use kura_engine::error::EngineError;
use kura_engine::geom::{COORD_LIMIT, IRect, coord_ok};
use kura_engine::imaging::color::{ColorSpace, standard_gray_icc, standard_icc};
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::op::Op;
use kura_engine::ops::color::convert::Convert;
use kura_engine::ops::image::blank::Blank;
use kura_engine::ops::layer::blend::Blend;
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::Area;
use kura_engine::render::{Engine, InputValue};
use kura_engine::shape::{Dim, Shape};
use kura_engine::value::{Image, ImageMeta, Palette, PixelFormat, Raster, Value};

/// 見出しのバイト数。
pub const M20_ARGS_HEADER: usize = 12;

/// ファズで使うエンジンの上限（`image.blank` の巨大寸法による OOM を防ぐ）。
const FUZZ_MAX_DIM: u64 = 128;
const FUZZ_MAX_PIXELS: u64 = 16_384;

/// M20 で新設した全 3 操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum M20Op {
    Blank,
    Blend,
    ColorConvert,
}

impl M20Op {
    /// 全 3 操作の配列。
    pub const ALL: [Self; 3] = [Self::Blank, Self::Blend, Self::ColorConvert];

    /// 見出しのバイト値から選ぶ。
    pub fn of(v: u8) -> Self {
        Self::ALL[usize::from(v) % Self::ALL.len()]
    }

    /// 見出しのバイト値。
    pub fn code(self) -> u8 {
        match self {
            Self::Blank => 0,
            Self::Blend => 1,
            Self::ColorConvert => 2,
        }
    }

    /// 操作の識別子。
    pub fn id(self) -> &'static str {
        match self {
            Self::Blank => Blank::ID,
            Self::Blend => Blend::ID,
            Self::ColorConvert => Convert::ID,
        }
    }

    /// 操作の今のバージョン。
    pub fn version(self) -> u16 {
        match self {
            Self::Blank => Blank::VERSION,
            Self::Blend => Blend::VERSION,
            Self::ColorConvert => Convert::VERSION,
        }
    }
}

/// 見出し（[`M20_ARGS_HEADER`] バイト。不足分は 0）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct M20ArgsHead {
    /// 対象の M20 操作番号（`M20Op::of` で変換する）。
    pub op: u8,
    /// `base`（または単一入力）の画素形式番号（全 9 形式の剰余）。
    pub fmt_base: u8,
    /// `top` の画素形式番号（全 9 形式の剰余）。
    pub fmt_top: u8,
    /// 入力画像の幅の選択バイト。
    pub w: u8,
    /// 入力画像の高さの選択バイト。
    pub h: u8,
    /// 合成入力パターンの種別。
    pub pattern: u8,
    /// 合成入力の乱数シード。
    pub seed: u8,
    /// 部分領域（`apply_region`）の選択バイト。
    pub region: u8,
    /// 追加フラグ（bit0: `top` サイズを変える、bit1: `image.blank` の `enabled=false` 拒否確認）。
    pub flags: u8,
    /// `layer.blend` の任意マスクモード（0: なし、1: Gray8 同サイズ、2: Gray16 小サイズ、3: Gray8 全ゼロ、4: 不正 Rgb8 マスク）。
    pub mask_mode: u8,
    /// 入力に付ける ICC プロファイル（0: なし、1: sRGB、2: DisplayP3、3: AdobeRGB、4: ProPhoto、5: GraySrgb、6: CLUT、7: 破損）。
    pub icc_kind: u8,
    /// 文書の作業色空間（0: `None`、1: `Srgb`、2: `DisplayP3`）。
    pub wcs: u8,
}

impl M20ArgsHead {
    /// 見出しを [`M20_ARGS_HEADER`] バイト列へ詰める。
    pub fn bytes(&self) -> [u8; M20_ARGS_HEADER] {
        [
            self.op,
            self.fmt_base,
            self.fmt_top,
            self.w,
            self.h,
            self.pattern,
            self.seed,
            self.region,
            self.flags,
            self.mask_mode,
            self.icc_kind,
            self.wcs,
        ]
    }

    /// 入力の先頭 [`M20_ARGS_HEADER`] バイトから見出しを読む（不足分は 0）。
    pub fn read(data: &[u8]) -> Self {
        let g = |i: usize| data.get(i).copied().unwrap_or(0);
        Self {
            op: g(0),
            fmt_base: g(1),
            fmt_top: g(2),
            w: g(3),
            h: g(4),
            pattern: g(5),
            seed: g(6),
            region: g(7),
            flags: g(8),
            mask_mode: g(9),
            icc_kind: g(10),
            wcs: g(11),
        }
    }

    /// 見出しの `op` バイトに対応する [`M20Op`] を返す。
    pub fn op(&self) -> M20Op {
        M20Op::of(self.op)
    }

    fn format_of(byte: u8) -> PixelFormat {
        PixelFormat::ALL[usize::from(byte) % PixelFormat::ALL.len()]
    }

    fn dims(&self) -> (u32, u32) {
        let w = (u32::from(self.w) % 24) + 1;
        let h = (u32::from(self.h) % 24) + 1;
        (w, h)
    }

    fn working_color_space(&self) -> Option<WorkingColorSpace> {
        match self.wcs % 3 {
            0 => None,
            1 => Some(WorkingColorSpace::Srgb),
            _ => Some(WorkingColorSpace::DisplayP3),
        }
    }
}

fn icc_for(kind: u8) -> Option<Arc<Vec<u8>>> {
    match kind % 8 {
        0 => None,
        1 => Some(standard_icc(ColorSpace::Srgb)),
        2 => Some(standard_icc(ColorSpace::DisplayP3)),
        3 => Some(standard_icc(ColorSpace::AdobeRgb)),
        4 => Some(standard_icc(ColorSpace::ProPhoto)),
        5 => Some(standard_gray_icc(ColorSpace::Srgb)),
        6 => {
            // CLUT (A2B0) タグ付きプロファイル（変換不能・警告経路）
            let mut h = vec![0u8; 128];
            h[16..20].copy_from_slice(b"RGB ");
            h[20..24].copy_from_slice(b"XYZ ");
            h[36..40].copy_from_slice(b"acsp");
            let mut out = h;
            out.extend_from_slice(&1u32.to_be_bytes());
            out.extend_from_slice(b"A2B0");
            out.extend_from_slice(&144u32.to_be_bytes());
            out.extend_from_slice(&16u32.to_be_bytes());
            out.extend_from_slice(&[0u8; 16]);
            let len = out.len() as u32;
            out[0..4].copy_from_slice(&len.to_be_bytes());
            Some(Arc::new(out))
        }
        _ => Some(Arc::new(vec![0xAB; 140])),
    }
}

fn build_image(
    fmt: PixelFormat,
    w: u32,
    h: u32,
    pattern: u8,
    seed: u8,
    icc: Option<Arc<Vec<u8>>>,
) -> Result<Value, EngineError> {
    let bpp = fmt.bytes_per_pixel();
    let mut raw = vec![0u8; (w as usize) * (h as usize) * bpp];
    let mut rng = determinism::rng(u64::from(seed) | (u64::from(pattern) << 8) | 0x4D20);
    let palette = if fmt == PixelFormat::Indexed8 {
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
                i.wrapping_mul(37).wrapping_add(50),
                255u8.saturating_sub(i.wrapping_mul(15)),
                a,
            ]);
        }
        Some(Palette { colors })
    } else {
        None
    };

    match pattern % 5 {
        // 0: 乱数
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
        // 1: 全ゼロ（Tile::Zero 経路）
        1 => {}
        // 2: 全最大（不透明白）
        2 => {
            raw.fill(if fmt == PixelFormat::Indexed8 {
                15
            } else {
                255
            });
        }
        // 3: グラデーション＋α=0 で RGB 非ゼロ（Straight Alpha 保持経路）
        3 => {
            for y in 0..h {
                for x in 0..w {
                    let off = ((y * w + x) as usize) * bpp;
                    let gx = if w > 1 { (x * 255) / (w - 1) } else { 128 } as u8;
                    let gy = if h > 1 { (y * 255) / (h - 1) } else { 128 } as u8;
                    let a = if (x + y) % 3 == 0 {
                        0
                    } else if (x + y) % 3 == 1 {
                        128
                    } else {
                        255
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
        // 4: 市松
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
        meta: ImageMeta {
            icc,
            ..ImageMeta::default()
        },
    })))
}

fn build_inputs(head: &M20ArgsHead) -> Result<Vec<Value>, EngineError> {
    let (w, h) = head.dims();
    match head.op() {
        M20Op::Blank => Ok(Vec::new()),
        M20Op::ColorConvert => {
            let fmt = M20ArgsHead::format_of(head.fmt_base);
            let img = build_image(fmt, w, h, head.pattern, head.seed, icc_for(head.icc_kind))?;
            Ok(vec![img])
        }
        M20Op::Blend => {
            let base = build_image(
                M20ArgsHead::format_of(head.fmt_base),
                w,
                h,
                head.pattern,
                head.seed,
                icc_for(head.icc_kind),
            )?;
            let (tw, th) = if (head.flags & 1) != 0 {
                (((w / 2).max(1)), ((h * 3 / 4).max(1)))
            } else {
                (w, h)
            };
            let top = build_image(
                M20ArgsHead::format_of(head.fmt_top),
                tw,
                th,
                head.pattern.wrapping_add(1),
                head.seed.wrapping_add(17),
                icc_for(head.icc_kind.wrapping_add(1)),
            )?;
            let mut list = vec![base, top];
            match head.mask_mode % 5 {
                0 => {}
                1 => list.push(build_image(
                    PixelFormat::Gray8,
                    w,
                    h,
                    3,
                    head.seed.wrapping_add(31),
                    None,
                )?),
                2 => list.push(build_image(
                    PixelFormat::Gray16,
                    (w / 2).max(1),
                    (h / 2).max(1),
                    0,
                    head.seed.wrapping_add(37),
                    None,
                )?),
                3 => list.push(build_image(
                    PixelFormat::Gray8,
                    w,
                    h,
                    1, // 全ゼロ（Tile::Zero マスク経路）
                    head.seed,
                    None,
                )?),
                _ => list.push(build_image(
                    PixelFormat::Rgb8, // 不正マスク形式（compile で拒否）
                    w,
                    h,
                    0,
                    head.seed,
                    None,
                )?),
            }
            Ok(list)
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

fn write_offset_coord(out: &mut String, code: u8) {
    match code {
        0xF0 => {
            let _ = write!(out, "{COORD_LIMIT}");
        }
        0xF1 => {
            let _ = write!(out, "{}", -COORD_LIMIT);
        }
        0xF2 => {
            let _ = write!(out, "{}", COORD_LIMIT + 1);
        }
        0xF3 => {
            let _ = write!(out, "{}", -COORD_LIMIT - 1);
        }
        0xF4 => out.push_str("0.5"),
        0xF5 => out.push_str("\"0\""),
        0xF6 => out.push_str("null"),
        _ => {
            // -20..=20 の小範囲（オフセット境界・非交差・部分交差を広く踏む）
            let v = i64::from(code % 41) - 20;
            let _ = write!(out, "{v}");
        }
    }
}

/// 構造化本文から引数の JSON テキストを組む（本文が `{` で始まればそのまま生 JSON）。
pub fn params_text(op: M20Op, body: &[u8]) -> String {
    if body.first() == Some(&b'{') {
        return String::from_utf8_lossy(body).into_owned();
    }
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let mut out = String::with_capacity(96);
    let mut o = Obj::open(&mut out);
    match op {
        M20Op::Blank => {
            let mask = at(0);
            if mask & 1 == 0 {
                match at(1) {
                    0xF0 => o.key("width").push('0'),
                    0xF1 => {
                        let _ = write!(o.key("width"), "{}", FUZZ_MAX_DIM + 1);
                    }
                    0xF2 => o.key("width").push_str("-1"),
                    0xF3 => o.key("width").push_str("4.5"),
                    v => {
                        let w = (u32::from(v) % 32) + 1;
                        let _ = write!(o.key("width"), "{w}");
                    }
                }
            }
            if mask & 2 == 0 {
                match at(2) {
                    0xF0 => o.key("height").push('0'),
                    0xF1 => {
                        let _ = write!(o.key("height"), "{}", FUZZ_MAX_DIM + 1);
                    }
                    0xF2 => o.key("height").push_str("null"),
                    v => {
                        let h = (u32::from(v) % 32) + 1;
                        let _ = write!(o.key("height"), "{h}");
                    }
                }
            }
            if mask & 4 == 0 {
                const FMTS: [&str; 10] = [
                    "\"gray8\"",
                    "\"grayA8\"",
                    "\"rgb8\"",
                    "\"rgba8\"",
                    "\"gray16\"",
                    "\"grayA16\"",
                    "\"rgb16\"",
                    "\"rgba16\"",
                    "\"indexed8\"",
                    "\"cmyk8\"",
                ];
                o.key("format")
                    .push_str(FMTS[usize::from(at(3)) % FMTS.len()]);
            }
            if mask & 8 == 0 {
                match at(4) {
                    0xF0 => o.key("color").push_str("[0,0,0]"),
                    0xF1 => o.key("color").push_str("[0,0,0,256]"),
                    0xF2 => o.key("color").push_str("[-1,0,0,0]"),
                    0xF3 => o.key("color").push_str("\"#000000\""),
                    _ => {
                        let _ = write!(o.key("color"), "[{},{},{},{}]", at(4), at(5), at(6), at(7));
                    }
                }
            }
            if mask & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M20Op::Blend => {
            let mask = at(0);
            if mask & 1 == 0 {
                const MODES: [&str; 21] = [
                    "\"normal\"",
                    "\"darken\"",
                    "\"multiply\"",
                    "\"colorBurn\"",
                    "\"linearBurn\"",
                    "\"lighten\"",
                    "\"screen\"",
                    "\"colorDodge\"",
                    "\"linearDodge\"",
                    "\"overlay\"",
                    "\"softLight\"",
                    "\"hardLight\"",
                    "\"difference\"",
                    "\"exclusion\"",
                    "\"subtract\"",
                    "\"divide\"",
                    "\"hue\"",
                    "\"saturation\"",
                    "\"color\"",
                    "\"luminosity\"",
                    "\"bogus\"",
                ];
                o.key("mode")
                    .push_str(MODES[usize::from(at(1)) % MODES.len()]);
            }
            if mask & 8 == 0 {
                const COMPS: [&str; 4] = ["\"over\"", "\"atop\"", "\"mix\"", "\"xor\""];
                o.key("composite")
                    .push_str(COMPS[usize::from(at(5)) % COMPS.len()]);
            }
            if mask & 2 == 0 {
                write_f64_code(o.key("opacity"), at(2), 0.0, 1.0);
            }
            if mask & 4 == 0 {
                let k = o.key("offset");
                k.push_str("{\"x\":");
                write_offset_coord(k, at(3));
                k.push_str(",\"y\":");
                write_offset_coord(k, at(4));
                k.push('}');
            }
            if mask & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M20Op::ColorConvert => {
            let mask = at(0);
            if mask & 1 == 0 {
                const TARGETS: [&str; 6] = [
                    "\"srgb\"",
                    "\"displayP3\"",
                    "\"adobeRgb\"",
                    "\"proPhoto\"",
                    "\"cmyk\"",
                    "null",
                ];
                o.key("target")
                    .push_str(TARGETS[usize::from(at(1)) % TARGETS.len()]);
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

fn bad_f64(v: &serde_json::Value, key: &str, lo: f64, hi: f64) -> bool {
    let Some(val) = v.get(key) else {
        return false;
    };
    let Some(n) = val.as_f64() else {
        return true;
    };
    !n.is_finite() || n < lo || n > hi
}

fn bad_word(v: &serde_json::Value, key: &str, allowed: &[&str]) -> bool {
    let Some(val) = v.get(key) else {
        return false;
    };
    !val.as_str().is_some_and(|s| allowed.contains(&s))
}

/// 引数が M20 の凍結した範囲の外・型違い・未知の項目ならその理由を返す。
pub fn out_of_frozen_range(op: M20Op, v: &serde_json::Value, max_dim: u64) -> Option<String> {
    if !v.is_object() {
        return Some("not-object".into());
    }
    match op {
        M20Op::Blank => {
            if let Some(k) = unknown_key(v, &["width", "height", "format", "color"]) {
                return Some(k);
            }
            if bad_u64(v, "width", 1, max_dim) {
                return Some("width".into());
            }
            if bad_u64(v, "height", 1, max_dim) {
                return Some("height".into());
            }
            if bad_word(
                v,
                "format",
                &[
                    "gray8", "grayA8", "rgb8", "rgba8", "gray16", "grayA16", "rgb16", "rgba16",
                ],
            ) {
                return Some("format".into());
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
            None
        }
        M20Op::Blend => {
            if let Some(k) = unknown_key(v, &["mode", "composite", "opacity", "offset"]) {
                return Some(k);
            }
            if bad_word(
                v,
                "mode",
                &[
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
                ],
            ) {
                return Some("mode".into());
            }
            if bad_word(v, "composite", &["over", "atop", "mix"]) {
                return Some("composite".into());
            }
            if bad_f64(v, "opacity", 0.0, 1.0) {
                return Some("opacity".into());
            }
            if let Some(off) = v.get("offset") {
                if !off.is_object() {
                    return Some("offset".into());
                }
                if let Some(k) = unknown_key(off, &["x", "y"]) {
                    return Some(format!("offset.{k}"));
                }
                for axis in ["x", "y"] {
                    let Some(val) = off.get(axis) else {
                        return Some(format!("offset.{axis}"));
                    };
                    if !as_exact_i64(val).is_some_and(coord_ok) {
                        return Some(format!("offset.{axis}"));
                    }
                }
            }
            if v.get("composite").and_then(|c| c.as_str()) == Some("mix") {
                if let Some(mode) = v.get("mode").and_then(|x| x.as_str())
                    && mode != "normal"
                {
                    return Some("mode".into());
                }
                if let Some(off) = v.get("offset").and_then(|x| x.as_object()) {
                    let x = off.get("x").and_then(as_exact_i64).unwrap_or(0);
                    let y = off.get("y").and_then(as_exact_i64).unwrap_or(0);
                    if x != 0 || y != 0 {
                        return Some("offset".into());
                    }
                }
            }
            None
        }
        M20Op::ColorConvert => {
            if let Some(k) = unknown_key(v, &["target"]) {
                return Some(k);
            }
            if v.get("target").is_none()
                || bad_word(v, "target", &["srgb", "displayP3", "adobeRgb", "proPhoto"])
            {
                return Some("target".into());
            }
            None
        }
    }
}

/// [`check_m20_text`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum M20Outcome {
    /// 読み込み・compile・上限検査が拒否した。
    Refused,
    /// 描画・決定性・`apply == apply_region`・キャッシュ一致・プレビューレベル 1/2 の全検査を通過した。
    Rendered,
}

fn load_op_graph(
    engine: &Engine,
    op: M20Op,
    params: &[u8],
    input_count: usize,
    seed: u64,
    enabled: bool,
    wcs: Option<WorkingColorSpace>,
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
        working_color_space: wcs,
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

/// 1 件の M20 引数ファズ入力を検証する（見つけた不具合は `Err(EngineError::Internal(_))`）。
pub fn m20_args_case(data: &[u8]) -> Result<M20Outcome, EngineError> {
    let head = M20ArgsHead::read(data);
    let op = head.op();
    let body = data.get(M20_ARGS_HEADER..).unwrap_or(&[]);
    let text = params_text(op, body);
    let inputs = build_inputs(&head)?;
    let limits = Limits {
        max_dim: FUZZ_MAX_DIM,
        max_pixels: FUZZ_MAX_PIXELS,
        ..Limits::default()
    };
    let engine = Engine::with_limits(limits.clone())?;
    check_m20_text(&engine, &limits, op, text.as_bytes(), &inputs, &head)
}

/// 引数の JSON テキストを 1 ノード文書に差し込み、検証・描画・決定性・範囲一致・キャッシュ一致・レベル 1/2 プレビューを照合する。
pub fn check_m20_text(
    engine: &Engine,
    limits: &Limits,
    op: M20Op,
    params: &[u8],
    inputs: &[Value],
    head: &M20ArgsHead,
) -> Result<M20Outcome, EngineError> {
    let internal = |m: String| EngineError::Internal(format!("{}：{m}", op.id()));
    let enabled = !(op == M20Op::Blank && (head.flags & 2) != 0);
    let Some(g) = load_op_graph(
        engine,
        op,
        params,
        inputs.len(),
        u64::from(head.seed),
        enabled,
        head.working_color_space(),
    )?
    else {
        return Ok(M20Outcome::Refused);
    };
    let shapes: BTreeMap<InputId, Shape> = inputs
        .iter()
        .enumerate()
        .map(|(i, v)| (InputId(i as u16), v.shape()))
        .collect();
    let Ok(plan) = engine.compile(&g, &shapes) else {
        return Ok(M20Outcome::Refused);
    };
    if !enabled && op == M20Op::Blank {
        return Err(internal(
            "0 入力ノードの enabled=false を受け付けました".into(),
        ));
    }
    if let Some(key) = serde_json::from_slice::<serde_json::Value>(params)
        .ok()
        .and_then(|v| out_of_frozen_range(op, &v, limits.max_dim))
    {
        return Err(internal(format!(
            "凍結した範囲の外の {key} を受け付けました"
        )));
    }
    let spec = EstimateSpec::new(2).all_inputs(&plan, Source::Held);
    if let Err(e) = engine.estimate(&plan, &spec, None) {
        return match e {
            EngineError::Internal(_) => Err(e),
            _ => Ok(M20Outcome::Refused),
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
        Err(EngineError::Limit(_)) => return Ok(M20Outcome::Refused),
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

    // 1. 決定性：別のエンジンで描き直してダイジェストと警告が一致すること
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

    // 指紋付き入力マップ（範囲・キャッシュ・プレビューレベルで共用）
    let mut fp_in = BTreeMap::new();
    for (i, v) in inputs.iter().enumerate() {
        fp_in.insert(
            InputId(i as u16),
            FingerprintedInput::new(v.clone(), Digest([head.seed.wrapping_add(i as u8); 32]))?,
        );
    }

    // 2. キャッシュの経路（冷えた・温まった verify_hits）がキャッシュなしとダイジェスト・警告で一致
    let mut cache = NodeCache::new(4 << 20);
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
        let wc: Vec<String> = got.warnings.iter().map(|w| format!("{w:?}")).collect();
        if wc != w1 {
            return Err(internal(format!(
                "キャッシュの経路（{label}）の警告が一致しません: {wc:?} vs {w1:?}"
            )));
        }
    }

    // 3. 範囲の描画と全体のビット一致（apply == apply_region、fallbacks == 0）
    if let Value::Image(img) = &out.value {
        let (ow, oh) = (img.px.width(), img.px.height());
        if ow > 0 && oh > 0 {
            let rx = u32::from(head.region & 0x0F) % ow;
            let ry = u32::from(head.region >> 4) % oh;
            let rw = ((ow - rx) / 2).max(1);
            let rh = ((oh - ry) / 2).max(1);
            let rect = IRect::new(i64::from(rx), i64::from(ry), rw, rh);
            let mut area_cache = NodeCache::new(4 << 20);
            let req = AreaRequest {
                output: OutputId(0),
                area: Area::rect(0, rect),
            };
            let partial = engine
                .render_area(&plan, &fp_in, &mut area_cache, &req, None, &NoMonitor)
                .map_err(|e| internal(format!("範囲の描画が失敗しました: {e}")))?;
            if partial.stats.fallbacks != 0 {
                return Err(internal(
                    "範囲の描画で申告外のタイル参照（fallback）が発生しました".into(),
                ));
            }
            let bpp = img.px.format().bytes_per_pixel();
            let mut full_buf = vec![0u8; (rw as usize) * (rh as usize) * bpp];
            let mut part_buf = vec![0u8; (rw as usize) * (rh as usize) * bpp];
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

    // 4. プレビューレベル 1・レベル 2 の計画と描画（無パニック・非 Internal 確認）
    for level in [1u8, 2u8] {
        match engine.plan_level(&plan, level) {
            Ok(lp) => {
                let mut lvl_cache = NodeCache::new(4 << 20);
                if let Err(e) = engine.render_cached(
                    &lp.plan,
                    &fp_in,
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

    Ok(M20Outcome::Rendered)
}

/// ファズの入口（`fuzz/fuzz_targets/m20_args.rs`・`tests/fuzz_smoke.rs`）。見つけた不具合は `Err(String)`。
pub fn fuzz_m20_args(data: &[u8]) -> Result<(), String> {
    let r = super::catch_own_panic(|| m20_args_case(data).map(|_| ()));
    match r {
        Err(at) => Err(format!("m20_args: 自前のコードの panic（{at}）")),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(())) => Ok(()),
    }
}

/// M20 全 3 操作の有効・境界・拒否ケースを網羅するシード。
pub fn m20_args_seeds() -> Result<Vec<Vec<u8>>, EngineError> {
    let engine = Engine::new()?;
    let mut seeds = Vec::new();
    let push_json = |seeds: &mut Vec<Vec<u8>>, head: M20ArgsHead, j: &serde_json::Value| {
        let mut b = head.bytes().to_vec();
        if let Ok(text) = serde_json::to_vec(j) {
            b.extend_from_slice(&text);
            seeds.push(b);
        }
    };
    let push_raw = |seeds: &mut Vec<Vec<u8>>, head: M20ArgsHead, body: &[u8]| {
        let mut b = head.bytes().to_vec();
        b.extend_from_slice(body);
        seeds.push(b);
    };

    for (idx, &op) in M20Op::ALL.iter().enumerate() {
        if let Some(reg) = engine.registry().get(op.id(), op.version()) {
            for (k, ex) in reg.examples()?.into_iter().enumerate() {
                let head = M20ArgsHead {
                    op: op.code(),
                    fmt_base: ((idx + k) % 9) as u8,
                    fmt_top: ((idx + k + 3) % 9) as u8,
                    w: 11,
                    h: 9,
                    pattern: ((idx + k) % 5) as u8,
                    seed: (idx * 7 + k + 1) as u8,
                    region: 0x23,
                    flags: (k & 1) as u8,
                    mask_mode: (k % 4) as u8,
                    icc_kind: ((idx + k) % 8) as u8,
                    wcs: ((idx + k) % 3) as u8,
                };
                push_json(&mut seeds, head, &ex.params);
            }
        }
        // 構造化バイナリシード
        push_raw(
            &mut seeds,
            M20ArgsHead {
                op: op.code(),
                fmt_base: (idx % 9) as u8,
                fmt_top: ((idx + 2) % 9) as u8,
                w: 15,
                h: 13,
                pattern: 3,
                seed: (idx + 5) as u8,
                region: 0x31,
                flags: 1,
                mask_mode: 2,
                icc_kind: 3,
                wcs: 2,
            },
            &[0x00, 0x10, 0x40, 0x05, 0x07, 0x80, 0x40, 0xFF],
        );
        // 拒否種（未知の項目）
        push_json(
            &mut seeds,
            M20ArgsHead {
                op: op.code(),
                w: 8,
                h: 8,
                ..M20ArgsHead::default()
            },
            &serde_json::json!({ "unknownField": 1 }),
        );
    }

    // 境界・拒否の追加種
    let extras: &[(M20ArgsHead, serde_json::Value)] = &[
        // image.blank: 全ゼロ 24px（Tile::Zero）、indexed8 拒否、width=0 拒否、enabled=false 拒否
        (
            M20ArgsHead {
                op: M20Op::Blank.code(),
                wcs: 2,
                ..M20ArgsHead::default()
            },
            serde_json::json!({ "width": 20, "height": 16, "format": "rgba8", "color": [0, 0, 0, 0] }),
        ),
        (
            M20ArgsHead {
                op: M20Op::Blank.code(),
                ..M20ArgsHead::default()
            },
            serde_json::json!({ "width": 16, "height": 16, "format": "indexed8" }),
        ),
        (
            M20ArgsHead {
                op: M20Op::Blank.code(),
                ..M20ArgsHead::default()
            },
            serde_json::json!({ "width": 0, "height": 16, "format": "rgba8" }),
        ),
        (
            M20ArgsHead {
                op: M20Op::Blank.code(),
                flags: 2, // enabled=false → compile 拒否
                ..M20ArgsHead::default()
            },
            serde_json::json!({ "width": 8, "height": 8, "format": "rgba8" }),
        ),
        // layer.blend: opacity=0 短絡、負オフセット非交差、Gray16 小マスク、全ゼロマスク、不正 Rgb8 マスク拒否、opacity>1 拒否
        (
            M20ArgsHead {
                op: M20Op::Blend.code(),
                fmt_base: 0, // Rgb8 不透明維持
                fmt_top: 1,  // Rgba8
                w: 16,
                h: 12,
                mask_mode: 2,
                wcs: 2,
                icc_kind: 3,
                ..M20ArgsHead::default()
            },
            serde_json::json!({ "mode": "normal", "opacity": 0.0, "offset": { "x": -5, "y": 3 } }),
        ),
        (
            M20ArgsHead {
                op: M20Op::Blend.code(),
                fmt_base: 8, // Indexed8
                fmt_top: 3,  // Rgba16
                w: 14,
                h: 10,
                mask_mode: 3, // 全ゼロマスク
                ..M20ArgsHead::default()
            },
            serde_json::json!({ "mode": "normal", "opacity": 0.75, "offset": { "x": 100, "y": -50 } }),
        ),
        (
            M20ArgsHead {
                op: M20Op::Blend.code(),
                w: 10,
                h: 10,
                mask_mode: 4, // 不正 Rgb8 マスク → 拒否
                ..M20ArgsHead::default()
            },
            serde_json::json!({ "mode": "normal", "opacity": 0.5, "offset": { "x": 0, "y": 0 } }),
        ),
        (
            M20ArgsHead {
                op: M20Op::Blend.code(),
                w: 10,
                h: 10,
                ..M20ArgsHead::default()
            },
            serde_json::json!({ "mode": "normal", "opacity": 1.5 }),
        ),
        // color.convert: CLUT 警告、Gray ICC→RGB、DisplayP3→ProPhoto、不正 target 拒否
        (
            M20ArgsHead {
                op: M20Op::ColorConvert.code(),
                fmt_base: 3, // Rgba16
                w: 12,
                h: 10,
                icc_kind: 6, // CLUT → 警告付き無変換
                wcs: 2,
                ..M20ArgsHead::default()
            },
            serde_json::json!({ "target": "proPhoto" }),
        ),
        (
            M20ArgsHead {
                op: M20Op::ColorConvert.code(),
                fmt_base: 0, // Rgb8 に Gray ICC
                w: 10,
                h: 8,
                icc_kind: 5,
                wcs: 1,
                ..M20ArgsHead::default()
            },
            serde_json::json!({ "target": "displayP3" }),
        ),
        (
            M20ArgsHead {
                op: M20Op::ColorConvert.code(),
                w: 8,
                h: 8,
                ..M20ArgsHead::default()
            },
            serde_json::json!({ "target": "cmyk" }),
        ),
    ];
    for (head, j) in extras {
        push_json(&mut seeds, *head, j);
    }

    Ok(seeds)
}
