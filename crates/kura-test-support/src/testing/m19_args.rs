//! ファズの対象 `m19_args`（M19 段 8。`fuzz/` の cargo-fuzz と `tests/fuzz_smoke.rs` の `m19_args`）：
//! M19 の全 19 操作（調整 12・効果 4・回転 1・自動補正 2。docs/editing.md §19）の引数だけを変異させて、
//! 9 形式・小サイズ（1〜24 px）の画像に適用する。[`super::dyn_args`] と同じ構成。
//!
//! 入力のバイト列は、見出し（[`M19_ARGS_HEADER`] = 8 バイト。[`M19ArgsHead`]）と本文。
//! 本文が `{` で始まれば引数の JSON そのもの、ほかは操作ごとの構造化記録から引数の JSON を組み立てる
//! （凍結した範囲の中・両端・すぐ外・`NaN`・`1e999`・型の違い・項目の省き・未知の項目を含む）。
//!
//! 確認すること（[`check_m19_text`]。見つけたい不具合は `Err(EngineError::Internal(_))`）：
//! - 範囲の外・型の違い・未知の項目・未知の綴りは読み込みと compile で弾かれる（[`out_of_frozen_range`]）。
//! - 落ちない・`Internal` を返さない・出力の形が `plan.output_shapes()` の推論と一致する。
//! - 2 回で同じ（決定的）：別のエンジンで描き直しても出力ダイジェストと警告が一致する。
//! - 範囲の描画が全体と一致する（`apply == apply_region`）：見出しで決めた矩形を `render_area` で描き、全体の同じ矩形とバイト一致。
//! - プレビューレベル 1（`plan_level(1)`）の計画と描画が落ちずに終わる（`ScaledFullAnalysis`・`preview_params` の検証）。

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use rand_chacha::rand_core::Rng;

use kura_engine::determinism;
use kura_engine::digest::Digest;
use kura_engine::doc::{Graph, InputId, OutputId};
use kura_engine::error::EngineError;
use kura_engine::geom::IRect;
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::op::Op;
use kura_engine::ops::adjust::{
    auto_levels::AutoLevels,
    auto_white_balance::AutoWhiteBalance,
    channel_mixer::ChannelMixer,
    color_balance::ColorBalance,
    curves::{Curves, MAX_POINTS, MIN_POINTS},
    exposure::Exposure,
    hsl::Hsl,
    invert::Invert,
    levels::{Levels, MIN_INPUT_SPAN},
    posterize::Posterize,
    threshold::Threshold,
    tone::Tone,
    vibrance::Vibrance,
    white_balance::WhiteBalance,
};
use kura_engine::ops::filter::{
    gaussian_blur::GaussianBlur, noise::Noise, unsharp_mask::UnsharpMask, vignette::Vignette,
};
use kura_engine::ops::image::rotate::Rotate;
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::Area;
use kura_engine::render::{Engine, InputValue};
use kura_engine::shape::{Dim, Shape};
use kura_engine::value::{Image, ImageMeta, Palette, PixelFormat, Raster, Value};

/// 見出しのバイト数。
pub const M19_ARGS_HEADER: usize = 8;

/// ファズで使うエンジンの上限（`image.rotate` の巨大 `size` による OOM を防ぐ）。
const FUZZ_MAX_DIM: u64 = 128;
const FUZZ_MAX_PIXELS: u64 = 16_384;

/// M19 の全 19 操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum M19Op {
    Exposure,
    Tone,
    Levels,
    Curves,
    Hsl,
    Vibrance,
    WhiteBalance,
    ColorBalance,
    ChannelMixer,
    Invert,
    Posterize,
    Threshold,
    GaussianBlur,
    UnsharpMask,
    Vignette,
    Noise,
    Rotate,
    AutoLevels,
    AutoWhiteBalance,
}

impl M19Op {
    /// 全 19 操作の配列。
    pub const ALL: [Self; 19] = [
        Self::Exposure,
        Self::Tone,
        Self::Levels,
        Self::Curves,
        Self::Hsl,
        Self::Vibrance,
        Self::WhiteBalance,
        Self::ColorBalance,
        Self::ChannelMixer,
        Self::Invert,
        Self::Posterize,
        Self::Threshold,
        Self::GaussianBlur,
        Self::UnsharpMask,
        Self::Vignette,
        Self::Noise,
        Self::Rotate,
        Self::AutoLevels,
        Self::AutoWhiteBalance,
    ];

    /// 見出しのバイト値から選ぶ。
    pub fn of(v: u8) -> Self {
        Self::ALL[usize::from(v) % Self::ALL.len()]
    }

    /// 見出しのバイト値。
    pub fn code(self) -> u8 {
        match self {
            Self::Exposure => 0,
            Self::Tone => 1,
            Self::Levels => 2,
            Self::Curves => 3,
            Self::Hsl => 4,
            Self::Vibrance => 5,
            Self::WhiteBalance => 6,
            Self::ColorBalance => 7,
            Self::ChannelMixer => 8,
            Self::Invert => 9,
            Self::Posterize => 10,
            Self::Threshold => 11,
            Self::GaussianBlur => 12,
            Self::UnsharpMask => 13,
            Self::Vignette => 14,
            Self::Noise => 15,
            Self::Rotate => 16,
            Self::AutoLevels => 17,
            Self::AutoWhiteBalance => 18,
        }
    }

    /// 操作の識別子。
    pub fn id(self) -> &'static str {
        match self {
            Self::Exposure => Exposure::ID,
            Self::Tone => Tone::ID,
            Self::Levels => Levels::ID,
            Self::Curves => Curves::ID,
            Self::Hsl => Hsl::ID,
            Self::Vibrance => Vibrance::ID,
            Self::WhiteBalance => WhiteBalance::ID,
            Self::ColorBalance => ColorBalance::ID,
            Self::ChannelMixer => ChannelMixer::ID,
            Self::Invert => Invert::ID,
            Self::Posterize => Posterize::ID,
            Self::Threshold => Threshold::ID,
            Self::GaussianBlur => GaussianBlur::ID,
            Self::UnsharpMask => UnsharpMask::ID,
            Self::Vignette => Vignette::ID,
            Self::Noise => Noise::ID,
            Self::Rotate => Rotate::ID,
            Self::AutoLevels => AutoLevels::ID,
            Self::AutoWhiteBalance => AutoWhiteBalance::ID,
        }
    }

    /// 操作の今のバージョン。
    pub fn version(self) -> u16 {
        match self {
            Self::Exposure => Exposure::VERSION,
            Self::Tone => Tone::VERSION,
            Self::Levels => Levels::VERSION,
            Self::Curves => Curves::VERSION,
            Self::Hsl => Hsl::VERSION,
            Self::Vibrance => Vibrance::VERSION,
            Self::WhiteBalance => WhiteBalance::VERSION,
            Self::ColorBalance => ColorBalance::VERSION,
            Self::ChannelMixer => ChannelMixer::VERSION,
            Self::Invert => Invert::VERSION,
            Self::Posterize => Posterize::VERSION,
            Self::Threshold => Threshold::VERSION,
            Self::GaussianBlur => GaussianBlur::VERSION,
            Self::UnsharpMask => UnsharpMask::VERSION,
            Self::Vignette => Vignette::VERSION,
            Self::Noise => Noise::VERSION,
            Self::Rotate => Rotate::VERSION,
            Self::AutoLevels => AutoLevels::VERSION,
            Self::AutoWhiteBalance => AutoWhiteBalance::VERSION,
        }
    }
}

/// 見出し（[`M19_ARGS_HEADER`] バイト。不足分は 0）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct M19ArgsHead {
    /// 対象の M19 操作番号（`M19Op::of` で変換する）。
    pub op: u8,
    /// 入力の画素形式番号（全 9 形式の剰余）。
    pub fmt: u8,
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
    /// 引数生成経路と検査のフラグ（bit0: 生 JSON 経路、bit1: 範囲外引数強制、bit2: プレビューレベル検査）。
    pub flags: u8,
}

impl M19ArgsHead {
    /// 見出しを [`M19_ARGS_HEADER`] バイト列へ詰める。
    pub fn bytes(&self) -> [u8; M19_ARGS_HEADER] {
        [
            self.op,
            self.fmt,
            self.w,
            self.h,
            self.pattern,
            self.seed,
            self.region,
            self.flags,
        ]
    }

    /// 入力の先頭 [`M19_ARGS_HEADER`] バイトから見出しを読む（不足分は 0）。
    pub fn read(data: &[u8]) -> Self {
        let g = |i: usize| data.get(i).copied().unwrap_or(0);
        Self {
            op: g(0),
            fmt: g(1),
            w: g(2),
            h: g(3),
            pattern: g(4),
            seed: g(5),
            region: g(6),
            flags: g(7),
        }
    }

    /// 見出しの `op` バイトに対応する [`M19Op`] を返す。
    pub fn op(&self) -> M19Op {
        M19Op::of(self.op)
    }

    fn format(&self) -> PixelFormat {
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
        ALL[usize::from(self.fmt) % ALL.len()]
    }

    fn dims(&self) -> (u32, u32) {
        let w = (u32::from(self.w) % 24) + 1;
        let h = (u32::from(self.h) % 24) + 1;
        (w, h)
    }
}

/// 見出しから小さな決定的な入力画像を作る（全 9 形式・単色・透明・グラデ・ノイズ・ICC 付き）。
fn build_input(head: &M19ArgsHead) -> Result<Value, EngineError> {
    let fmt = head.format();
    let (w, h) = head.dims();
    let bpp = fmt.bytes_per_pixel();
    let mut raw = vec![0u8; (w as usize) * (h as usize) * bpp];
    let mut rng = determinism::rng(u64::from(head.seed) | (u64::from(head.pattern) << 8) | 0x4D19);
    let palette = if fmt == PixelFormat::Indexed8 {
        let mut colors = Vec::with_capacity(16);
        for i in 0..16u8 {
            let a = if i == 0 && (head.pattern & 1) != 0 {
                0
            } else if i == 1 && (head.pattern & 2) != 0 {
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

    match head.pattern % 6 {
        // 0: 乱数（Indexed8 は 0..16）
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
        // 1: すべて 0（黒または完全透明）
        1 => {}
        // 2: すべて最大（白・不透明、Indexed8 は 15）
        2 => {
            raw.fill(if fmt == PixelFormat::Indexed8 {
                15
            } else {
                255
            });
        }
        // 3: グラデーション（左上が黒、右下が白、半透明あり）
        3 => {
            for y in 0..h {
                for x in 0..w {
                    let off = ((y * w + x) as usize) * bpp;
                    let gx = if w > 1 { (x * 255) / (w - 1) } else { 128 } as u8;
                    let gy = if h > 1 { (y * 255) / (h - 1) } else { 128 } as u8;
                    let a = if (x + y) % 5 == 0 { 0 } else { 255 };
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
        // 4: 中間色一様（自動補正のゼロ幅テストにも効く）
        4 => {
            raw.fill(if fmt == PixelFormat::Indexed8 { 7 } else { 128 });
        }
        // 5: 端値（0 と 255 の市松）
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

    let icc = match head.flags & 0x0C {
        0x04 => Some(Arc::new(vec![0xAB; 140])), // 破損/非対応 ICC（ColorSpaceAssumed 経路）
        _ => None,
    };
    let px = Raster::from_rows(w, h, fmt, palette, &raw)?;
    Ok(Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta {
            icc,
            ..ImageMeta::default()
        },
    })))
}

/// JSON オブジェクトのビルダー（カンマ区切り）。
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

/// 範囲 [lo, hi] の 1 バイト浮動小数（0xF0 以上は端・範囲外・NaN・型違い・null）。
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
            13 => out.push_str("1e308"),
            14 => out.push_str("-1e308"),
            _ => out.push_str("5e-324"),
        }
        return;
    }
    let x = f64::from(code) / f64::from(0xEFu8);
    let v = kura_engine::math::min(hi, lo + (hi - lo) * x);
    let _ = write!(out, "{v}");
}

fn write_int_code(out: &mut String, code: u8, lo: i64, hi: i64) {
    match code {
        0xF0 => {
            let _ = write!(out, "{lo}");
        }
        0xF1 => {
            let _ = write!(out, "{hi}");
        }
        0xF2 => {
            let _ = write!(out, "{}", lo - 1);
        }
        0xF3 => {
            let _ = write!(out, "{}", hi + 1);
        }
        0xF4 => out.push('0'),
        0xF5 => out.push_str("-1"),
        0xF6 => out.push_str("2.5"),
        0xF7 => out.push_str("\"4\""),
        0xF8 => out.push_str("null"),
        0xF9 => out.push_str("999999999"),
        _ => {
            let span = (hi - lo).max(1) as u64;
            let v = lo + (u64::from(code) % (span + 1)) as i64;
            let _ = write!(out, "{v}");
        }
    }
}

fn write_bool_code(out: &mut String, code: u8) {
    match code % 4 {
        0 => out.push_str("false"),
        1 => out.push_str("true"),
        2 => out.push('1'),
        _ => out.push_str("null"),
    }
}

fn write_levels_channel(out: &mut String, b: &[u8]) {
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let omit = at(5);
    let mut o = Obj::open(out);
    if omit & 0x01 == 0 {
        write_f64_code(o.key("inBlack"), at(0), 0.0, 1.0);
    }
    if omit & 0x02 == 0 {
        write_f64_code(o.key("inWhite"), at(1), 0.0, 1.0);
    }
    if omit & 0x04 == 0 {
        write_f64_code(o.key("gamma"), at(2), 0.1, 10.0);
    }
    if omit & 0x08 == 0 {
        write_f64_code(o.key("outBlack"), at(3), 0.0, 1.0);
    }
    if omit & 0x10 == 0 {
        write_f64_code(o.key("outWhite"), at(4), 0.0, 1.0);
    }
    if omit & 0x80 != 0 {
        o.key("extra").push('1');
    }
}

fn write_curve_points(out: &mut String, b: &[u8]) {
    let n = usize::from(b.first().copied().unwrap_or(2) % 19); // 0..=18（範囲外 0,1,17,18 を含む）
    let mode = b.get(1).copied().unwrap_or(0);
    out.push('[');
    for i in 0..n {
        if i > 0 {
            out.push(',');
        }
        let bx = b.get(2 + i * 2).copied().unwrap_or((i as u8) * 14);
        let by = b.get(3 + i * 2).copied().unwrap_or((i as u8) * 14);
        out.push('[');
        if mode & 1 == 0 && n >= 2 {
            // 単調増加しやすい配置（ときどき端・変異）
            let base = (i as f64) / ((n - 1) as f64);
            if bx >= 0xF0 {
                write_f64_code(out, bx, 0.0, 1.0);
            } else {
                let jitter = (f64::from(bx) / 239.0 - 0.5) * (0.4 / (n as f64));
                let x = kura_engine::math::min(1.0, kura_engine::math::max(0.0, base + jitter));
                let _ = write!(out, "{x}");
            }
        } else {
            write_f64_code(out, bx, 0.0, 1.0);
        }
        out.push(',');
        write_f64_code(out, by, 0.0, 1.0);
        out.push(']');
    }
    out.push(']');
}

fn write_mixer_row(out: &mut String, b: &[u8]) {
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let flags = at(4);
    let mut o = Obj::open(out);
    if flags & 0x01 == 0 {
        write_f64_code(o.key("r"), at(0), -200.0, 200.0);
    }
    if flags & 0x02 == 0 {
        write_f64_code(o.key("g"), at(1), -200.0, 200.0);
    }
    if flags & 0x04 == 0 {
        write_f64_code(o.key("b"), at(2), -200.0, 200.0);
    }
    if flags & 0x08 == 0 {
        write_f64_code(o.key("constant"), at(3), -100.0, 100.0);
    }
    if flags & 0x80 != 0 {
        o.key("extra").push('0');
    }
}

/// 構造化記録から各操作の引数 JSON テキストを組み立てる。
fn params_text(op: M19Op, body: &[u8]) -> String {
    if body.first() == Some(&b'{') {
        return String::from_utf8_lossy(body).into_owned();
    }
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let mut out = String::new();
    let mut o = Obj::open(&mut out);
    match op {
        M19Op::Exposure => {
            if at(1) & 1 == 0 {
                write_f64_code(o.key("ev"), at(0), -5.0, 5.0);
            }
            if at(1) & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::Tone => {
            let omit = at(6);
            for (i, k) in [
                "brightness",
                "contrast",
                "highlights",
                "shadows",
                "whites",
                "blacks",
            ]
            .iter()
            .enumerate()
            {
                if omit & (1 << i) == 0 {
                    write_f64_code(o.key(k), at(i), -100.0, 100.0);
                }
            }
            if omit & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::Levels => {
            let mask = at(0);
            for (i, k) in ["master", "red", "green", "blue"].iter().enumerate() {
                if mask & (1 << i) == 0 {
                    let slice = body.get(1 + i * 6..).unwrap_or(&[]);
                    write_levels_channel(o.key(k), slice);
                }
            }
            if mask & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::Curves => {
            let mask = at(0);
            for (i, k) in ["master", "red", "green", "blue"].iter().enumerate() {
                if mask & (1 << i) == 0 {
                    let slice = body.get(1 + i * 10..).unwrap_or(&[]);
                    write_curve_points(o.key(k), slice);
                }
            }
            if mask & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::Hsl => {
            let omit = at(6);
            if omit & 0x01 == 0 {
                let m = match at(0) % 3 {
                    0 => "\"adjust\"",
                    1 => "\"colorize\"",
                    _ => "\"invalid\"",
                };
                o.key("mode").push_str(m);
            }
            if omit & 0x02 == 0 {
                write_f64_code(o.key("hue"), at(1), -180.0, 180.0);
            }
            if omit & 0x04 == 0 {
                write_f64_code(o.key("saturation"), at(2), -100.0, 100.0);
            }
            if omit & 0x08 == 0 {
                write_f64_code(o.key("colorHue"), at(3), 0.0, 360.0);
            }
            if omit & 0x10 == 0 {
                write_f64_code(o.key("colorSaturation"), at(4), 0.0, 100.0);
            }
            if omit & 0x20 == 0 {
                write_f64_code(o.key("lightness"), at(5), -100.0, 100.0);
            }
            if omit & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::Vibrance => {
            let omit = at(2);
            if omit & 1 == 0 {
                write_f64_code(o.key("vibrance"), at(0), -100.0, 100.0);
            }
            if omit & 2 == 0 {
                write_f64_code(o.key("saturation"), at(1), -100.0, 100.0);
            }
            if omit & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::WhiteBalance => {
            let omit = at(2);
            if omit & 1 == 0 {
                write_f64_code(o.key("temperature"), at(0), -100.0, 100.0);
            }
            if omit & 2 == 0 {
                write_f64_code(o.key("tint"), at(1), -100.0, 100.0);
            }
            if omit & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::ColorBalance => {
            let omit = u16::from_le_bytes([at(10), at(11)]);
            for (i, k) in [
                "shadowsCyanRed",
                "shadowsMagentaGreen",
                "shadowsYellowBlue",
                "midtonesCyanRed",
                "midtonesMagentaGreen",
                "midtonesYellowBlue",
                "highlightsCyanRed",
                "highlightsMagentaGreen",
                "highlightsYellowBlue",
            ]
            .iter()
            .enumerate()
            {
                if omit & (1 << i) == 0 {
                    write_f64_code(o.key(k), at(i), -100.0, 100.0);
                }
            }
            if omit & (1 << 9) == 0 {
                write_bool_code(o.key("preserveLuminosity"), at(9));
            }
            if omit & (1 << 15) != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::ChannelMixer => {
            let mask = at(0);
            if mask & 0x01 == 0 {
                let m = match at(1) % 3 {
                    0 => "\"color\"",
                    1 => "\"monochrome\"",
                    _ => "\"other\"",
                };
                o.key("mode").push_str(m);
            }
            for (i, k) in ["red", "green", "blue", "gray"].iter().enumerate() {
                if mask & (1 << (i + 1)) == 0 {
                    let slice = body.get(2 + i * 5..).unwrap_or(&[]);
                    write_mixer_row(o.key(k), slice);
                }
            }
            if mask & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::Invert => {
            if at(0) & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::Posterize => {
            if at(1) & 1 == 0 {
                write_int_code(o.key("levels"), at(0), 2, 255);
            }
            if at(1) & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::Threshold => {
            if at(1) & 1 == 0 {
                write_int_code(o.key("level"), at(0), 1, 255);
            }
            if at(1) & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::GaussianBlur => {
            if at(1) & 1 == 0 {
                write_f64_code(o.key("radius"), at(0), 0.0, 250.0);
            }
            if at(1) & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::UnsharpMask => {
            let omit = at(3);
            if omit & 1 == 0 {
                write_f64_code(o.key("amount"), at(0), 0.0, 500.0);
            }
            if omit & 2 == 0 {
                write_f64_code(o.key("radius"), at(1), 0.1, 250.0);
            }
            if omit & 4 == 0 {
                write_int_code(o.key("threshold"), at(2), 0, 255);
            }
            if omit & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::Vignette => {
            let omit = at(4);
            if omit & 1 == 0 {
                write_f64_code(o.key("amount"), at(0), -100.0, 100.0);
            }
            if omit & 2 == 0 {
                write_f64_code(o.key("midpoint"), at(1), 0.0, 100.0);
            }
            if omit & 4 == 0 {
                write_f64_code(o.key("roundness"), at(2), -100.0, 100.0);
            }
            if omit & 8 == 0 {
                write_f64_code(o.key("feather"), at(3), 0.0, 100.0);
            }
            if omit & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::Noise => {
            let omit = at(2);
            if omit & 1 == 0 {
                write_f64_code(o.key("amount"), at(0), 0.0, 100.0);
            }
            if omit & 2 == 0 {
                write_bool_code(o.key("monochrome"), at(1));
            }
            if omit & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::Rotate => {
            let omit = at(5);
            if omit & 1 == 0 {
                // 90° 倍数も高頻度で踏む
                match at(0) {
                    0xE0 => o.key("angle").push('0'),
                    0xE1 => o.key("angle").push_str("90"),
                    0xE2 => o.key("angle").push_str("-90"),
                    0xE3 => o.key("angle").push_str("180"),
                    0xE4 => o.key("angle").push_str("-180"),
                    c => write_f64_code(o.key("angle"), c, -180.0, 180.0),
                }
            }
            if omit & 2 == 0 {
                let c = match at(1) % 4 {
                    0 => "\"crop\"",
                    1 => "\"keep\"",
                    2 => "\"expand\"",
                    _ => "\"bad\"",
                };
                o.key("canvas").push_str(c);
            }
            if omit & 4 == 0 {
                let f = match at(2) % 4 {
                    0 => "\"nearest\"",
                    1 => "\"bilinear\"",
                    2 => "\"lanczos3\"",
                    _ => "\"bicubic\"",
                };
                o.key("filter").push_str(f);
            }
            if omit & 8 == 0 {
                match at(3) % 4 {
                    0 => o.key("size").push_str("null"),
                    1 => {
                        let w = u32::from(at(4) & 0x3F);
                        let h = u32::from(at(6) & 0x3F);
                        let _ = write!(o.key("size"), "{{\"w\":{w},\"h\":{h}}}");
                    }
                    2 => {
                        let _ = write!(o.key("size"), "{{\"w\":{},\"h\":10}}", FUZZ_MAX_DIM + 1);
                    }
                    _ => o.key("size").push_str("{\"w\":0,\"h\":0}"),
                }
            }
            if omit & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::AutoLevels => {
            let omit = at(2);
            if omit & 1 == 0 {
                write_f64_code(o.key("clip"), at(0), 0.0, 10.0);
            }
            if omit & 2 == 0 {
                write_bool_code(o.key("perChannel"), at(1));
            }
            if omit & 0x80 != 0 {
                o.key("x").push('1');
            }
        }
        M19Op::AutoWhiteBalance => {
            if at(1) & 1 == 0 {
                write_f64_code(o.key("amount"), at(0), 0.0, 100.0);
            }
            if at(1) & 0x80 != 0 {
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

fn bad_f64(v: &serde_json::Value, key: &str, lo: f64, hi: f64) -> bool {
    let Some(val) = v.get(key) else {
        return false;
    };
    let Some(n) = val.as_f64() else {
        return true;
    };
    !n.is_finite() || n < lo || n > hi
}

fn bad_u64(v: &serde_json::Value, key: &str, lo: u64, hi: u64) -> bool {
    let Some(val) = v.get(key) else {
        return false;
    };
    let n = if let Some(u) = val.as_u64() {
        u
    } else if let Some(f) = val.as_f64() {
        // JCS 正規化（canonical_params）は 20.0 と 20 を同じ整数として扱う。
        if !f.is_finite() || f < 0.0 || f > (u64::MAX as f64) || f.fract() != 0.0 {
            return true;
        }
        let u = f as u64;
        if (u as f64) != f {
            return true;
        }
        u
    } else {
        return true;
    };
    n < lo || n > hi
}

fn bad_bool(v: &serde_json::Value, key: &str) -> bool {
    v.get(key).is_some_and(|x| !x.is_boolean())
}

fn bad_word(v: &serde_json::Value, key: &str, allowed: &[&str]) -> bool {
    let Some(val) = v.get(key) else {
        return false;
    };
    !val.as_str().is_some_and(|s| allowed.contains(&s))
}

fn bad_levels_channel(v: &serde_json::Value) -> Option<String> {
    if !v.is_object() {
        return Some("channel(not-object)".into());
    }
    if let Some(k) = unknown_key(v, &["inBlack", "inWhite", "gamma", "outBlack", "outWhite"]) {
        return Some(k);
    }
    for (k, lo, hi) in [
        ("inBlack", 0.0, 1.0),
        ("inWhite", 0.0, 1.0),
        ("gamma", 0.1, 10.0),
        ("outBlack", 0.0, 1.0),
        ("outWhite", 0.0, 1.0),
    ] {
        if bad_f64(v, k, lo, hi) {
            return Some(k.into());
        }
    }
    let ib = v
        .get("inBlack")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0);
    let iw = v
        .get("inWhite")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(1.0);
    if iw - ib < MIN_INPUT_SPAN {
        return Some("inWhite-inBlack".into());
    }
    None
}

fn bad_curve_channel(v: &serde_json::Value) -> Option<String> {
    let Some(arr) = v.as_array() else {
        return Some("curve(not-array)".into());
    };
    if !(MIN_POINTS..=MAX_POINTS).contains(&arr.len()) {
        return Some("curve(len)".into());
    }
    let mut prev_x: Option<f64> = None;
    for pt in arr {
        let Some(pair) = pt.as_array() else {
            return Some("curve(point)".into());
        };
        if pair.len() != 2 {
            return Some("curve(pair-len)".into());
        }
        let (Some(x), Some(y)) = (pair[0].as_f64(), pair[1].as_f64()) else {
            return Some("curve(coord)".into());
        };
        if !x.is_finite()
            || !y.is_finite()
            || !(0.0..=1.0).contains(&x)
            || !(0.0..=1.0).contains(&y)
        {
            return Some("curve(range)".into());
        }
        if prev_x.is_some_and(|px| x <= px) {
            return Some("curve(order)".into());
        }
        prev_x = Some(x);
    }
    None
}

fn bad_mixer_row(v: &serde_json::Value) -> Option<String> {
    let Some(obj) = v.as_object() else {
        return Some("mixerRow(not-object)".into());
    };
    if let Some(k) = unknown_key(v, &["r", "g", "b", "constant"]) {
        return Some(k);
    }
    for (k, lim) in [
        ("r", 200.0),
        ("g", 200.0),
        ("b", 200.0),
        ("constant", 100.0),
    ] {
        let Some(val) = obj.get(k) else {
            return Some(format!("missing:{k}"));
        };
        let Some(n) = val.as_f64() else {
            return Some(k.into());
        };
        if !n.is_finite() || !(-lim..=lim).contains(&n) {
            return Some(k.into());
        }
    }
    None
}

/// 凍結した引数契約（docs/editing.md §19）から外れる項目があれば名前を返す。
pub fn out_of_frozen_range(op: M19Op, v: &serde_json::Value, max_dim: u64) -> Option<String> {
    if !v.is_object() {
        return Some("root(not-object)".into());
    }
    match op {
        M19Op::Exposure => {
            if let Some(k) = unknown_key(v, &["ev"]) {
                return Some(k);
            }
            bad_f64(v, "ev", -5.0, 5.0).then(|| "ev".into())
        }
        M19Op::Tone => {
            let keys = [
                "brightness",
                "contrast",
                "highlights",
                "shadows",
                "whites",
                "blacks",
            ];
            if let Some(k) = unknown_key(v, &keys) {
                return Some(k);
            }
            keys.iter()
                .find(|k| bad_f64(v, k, -100.0, 100.0))
                .map(|k| (*k).into())
        }
        M19Op::Levels => {
            let keys = ["master", "red", "green", "blue"];
            if let Some(k) = unknown_key(v, &keys) {
                return Some(k);
            }
            for k in keys {
                if let Some(ch) = v.get(k)
                    && let Some(why) = bad_levels_channel(ch)
                {
                    return Some(format!("{k}.{why}"));
                }
            }
            None
        }
        M19Op::Curves => {
            let keys = ["master", "red", "green", "blue"];
            if let Some(k) = unknown_key(v, &keys) {
                return Some(k);
            }
            for k in keys {
                if let Some(ch) = v.get(k)
                    && let Some(why) = bad_curve_channel(ch)
                {
                    return Some(format!("{k}.{why}"));
                }
            }
            None
        }
        M19Op::Hsl => {
            if let Some(k) = unknown_key(
                v,
                &[
                    "mode",
                    "hue",
                    "saturation",
                    "colorHue",
                    "colorSaturation",
                    "lightness",
                ],
            ) {
                return Some(k);
            }
            if bad_word(v, "mode", &["adjust", "colorize"]) {
                return Some("mode".into());
            }
            for (k, lo, hi) in [
                ("hue", -180.0, 180.0),
                ("saturation", -100.0, 100.0),
                ("colorHue", 0.0, 360.0),
                ("colorSaturation", 0.0, 100.0),
                ("lightness", -100.0, 100.0),
            ] {
                if bad_f64(v, k, lo, hi) {
                    return Some(k.into());
                }
            }
            None
        }
        M19Op::Vibrance => {
            if let Some(k) = unknown_key(v, &["vibrance", "saturation"]) {
                return Some(k);
            }
            for k in ["vibrance", "saturation"] {
                if bad_f64(v, k, -100.0, 100.0) {
                    return Some(k.into());
                }
            }
            None
        }
        M19Op::WhiteBalance => {
            if let Some(k) = unknown_key(v, &["temperature", "tint"]) {
                return Some(k);
            }
            for k in ["temperature", "tint"] {
                if bad_f64(v, k, -100.0, 100.0) {
                    return Some(k.into());
                }
            }
            None
        }
        M19Op::ColorBalance => {
            let fkeys = [
                "shadowsCyanRed",
                "shadowsMagentaGreen",
                "shadowsYellowBlue",
                "midtonesCyanRed",
                "midtonesMagentaGreen",
                "midtonesYellowBlue",
                "highlightsCyanRed",
                "highlightsMagentaGreen",
                "highlightsYellowBlue",
            ];
            let all = [
                "shadowsCyanRed",
                "shadowsMagentaGreen",
                "shadowsYellowBlue",
                "midtonesCyanRed",
                "midtonesMagentaGreen",
                "midtonesYellowBlue",
                "highlightsCyanRed",
                "highlightsMagentaGreen",
                "highlightsYellowBlue",
                "preserveLuminosity",
            ];
            if let Some(k) = unknown_key(v, &all) {
                return Some(k);
            }
            if let Some(k) = fkeys.iter().find(|k| bad_f64(v, k, -100.0, 100.0)) {
                return Some((*k).into());
            }
            bad_bool(v, "preserveLuminosity").then(|| "preserveLuminosity".into())
        }
        M19Op::ChannelMixer => {
            let rows = ["red", "green", "blue", "gray"];
            if let Some(k) = unknown_key(v, &["mode", "red", "green", "blue", "gray"]) {
                return Some(k);
            }
            if bad_word(v, "mode", &["color", "monochrome"]) {
                return Some("mode".into());
            }
            for k in rows {
                if let Some(r) = v.get(k)
                    && let Some(why) = bad_mixer_row(r)
                {
                    return Some(format!("{k}.{why}"));
                }
            }
            None
        }
        M19Op::Invert => unknown_key(v, &[]),
        M19Op::Posterize => {
            if let Some(k) = unknown_key(v, &["levels"]) {
                return Some(k);
            }
            bad_u64(v, "levels", 2, 255).then(|| "levels".into())
        }
        M19Op::Threshold => {
            if let Some(k) = unknown_key(v, &["level"]) {
                return Some(k);
            }
            bad_u64(v, "level", 1, 255).then(|| "level".into())
        }
        M19Op::GaussianBlur => {
            if let Some(k) = unknown_key(v, &["radius"]) {
                return Some(k);
            }
            bad_f64(v, "radius", 0.0, 250.0).then(|| "radius".into())
        }
        M19Op::UnsharpMask => {
            if let Some(k) = unknown_key(v, &["amount", "radius", "threshold"]) {
                return Some(k);
            }
            if bad_f64(v, "amount", 0.0, 500.0) {
                return Some("amount".into());
            }
            if bad_f64(v, "radius", 0.1, 250.0) {
                return Some("radius".into());
            }
            bad_u64(v, "threshold", 0, 255).then(|| "threshold".into())
        }
        M19Op::Vignette => {
            if let Some(k) = unknown_key(v, &["amount", "midpoint", "roundness", "feather"]) {
                return Some(k);
            }
            for (k, lo, hi) in [
                ("amount", -100.0, 100.0),
                ("midpoint", 0.0, 100.0),
                ("roundness", -100.0, 100.0),
                ("feather", 0.0, 100.0),
            ] {
                if bad_f64(v, k, lo, hi) {
                    return Some(k.into());
                }
            }
            None
        }
        M19Op::Noise => {
            if let Some(k) = unknown_key(v, &["amount", "monochrome"]) {
                return Some(k);
            }
            if bad_f64(v, "amount", 0.0, 100.0) {
                return Some("amount".into());
            }
            bad_bool(v, "monochrome").then(|| "monochrome".into())
        }
        M19Op::Rotate => {
            if let Some(k) = unknown_key(v, &["angle", "canvas", "filter", "size"]) {
                return Some(k);
            }
            if bad_f64(v, "angle", -180.0, 180.0) {
                return Some("angle".into());
            }
            if bad_word(v, "canvas", &["crop", "keep", "expand"]) {
                return Some("canvas".into());
            }
            if bad_word(v, "filter", &["nearest", "bilinear", "lanczos3"]) {
                return Some("filter".into());
            }
            if let Some(sz) = v.get("size")
                && !sz.is_null()
            {
                if !sz.is_object() {
                    return Some("size".into());
                }
                if let Some(k) = unknown_key(sz, &["w", "h"]) {
                    return Some(format!("size.{k}"));
                }
                if sz.get("w").is_none() || bad_u64(sz, "w", 1, max_dim) {
                    return Some("size.w".into());
                }
                if sz.get("h").is_none() || bad_u64(sz, "h", 1, max_dim) {
                    return Some("size.h".into());
                }
            }
            None
        }
        M19Op::AutoLevels => {
            if let Some(k) = unknown_key(v, &["clip", "perChannel"]) {
                return Some(k);
            }
            if bad_f64(v, "clip", 0.0, 10.0) {
                return Some("clip".into());
            }
            bad_bool(v, "perChannel").then(|| "perChannel".into())
        }
        M19Op::AutoWhiteBalance => {
            if let Some(k) = unknown_key(v, &["amount"]) {
                return Some(k);
            }
            bad_f64(v, "amount", 0.0, 100.0).then(|| "amount".into())
        }
    }
}

/// [`check_m19_text`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum M19Outcome {
    /// 読み込み・compile・上限検査が拒否した。
    Refused,
    /// 描画・決定性・`apply == apply_region`・プレビューレベル 1 の全検査を通過した。
    Rendered,
}

fn load_single(
    engine: &Engine,
    op: M19Op,
    params: &[u8],
    seed: u64,
) -> Result<Option<Graph>, EngineError> {
    let internal = |m: String| EngineError::Internal(format!("{}：{m}", op.id()));
    let mut template = Graph::new_single();
    template.push_linear(op.id(), op.version(), serde_json::json!({}), seed)?;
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

/// 1 件の M19 引数ファズ入力を検証する（見つけた不具合は `Err(EngineError::Internal(_))`）。
pub fn m19_args_case(data: &[u8]) -> Result<M19Outcome, EngineError> {
    let head = M19ArgsHead::read(data);
    let op = head.op();
    let body = data.get(M19_ARGS_HEADER..).unwrap_or(&[]);
    let text = params_text(op, body);
    let input = build_input(&head)?;
    let limits = Limits {
        max_dim: FUZZ_MAX_DIM,
        max_pixels: FUZZ_MAX_PIXELS,
        ..Limits::default()
    };
    let engine = Engine::with_limits(limits.clone())?;
    check_m19_text(&engine, &limits, op, text.as_bytes(), &input, &head)
}

/// 引数の JSON テキストを 1 ノード文書に差し込み、検証・描画・決定性・範囲一致・レベル 1 プレビューを照合する。
pub fn check_m19_text(
    engine: &Engine,
    limits: &Limits,
    op: M19Op,
    params: &[u8],
    input: &Value,
    head: &M19ArgsHead,
) -> Result<M19Outcome, EngineError> {
    let internal = |m: String| EngineError::Internal(format!("{}：{m}", op.id()));
    let Some(g) = load_single(engine, op, params, u64::from(head.seed))? else {
        return Ok(M19Outcome::Refused);
    };
    let shapes = BTreeMap::from([(InputId(0), input.shape())]);
    let Ok(plan) = engine.compile(&g, &shapes) else {
        return Ok(M19Outcome::Refused);
    };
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
            _ => Ok(M19Outcome::Refused),
        };
    }
    let source = Digest([head.seed; 32]);
    let values = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: input.clone(),
            source,
        },
    )]);
    let first = match engine.render(&plan, &values, &NoMonitor) {
        Ok(r) => r,
        Err(EngineError::Limit(_)) => return Ok(M19Outcome::Refused),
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

    // 2. 範囲の描画と全体のビット一致（apply == apply_region）
    if let Value::Image(img) = &out.value {
        let (ow, oh) = (img.px.width(), img.px.height());
        if ow > 0 && oh > 0 {
            let rx = u32::from(head.region & 0x0F) % ow;
            let ry = u32::from(head.region >> 4) % oh;
            let rw = ((ow - rx) / 2).max(1);
            let rh = ((oh - ry) / 2).max(1);
            let rect = IRect::new(i64::from(rx), i64::from(ry), rw, rh);
            let fp_in =
                BTreeMap::from([(InputId(0), FingerprintedInput::new(input.clone(), source)?)]);
            let mut cache = NodeCache::new(4 << 20);
            let req = AreaRequest {
                output: OutputId(0),
                area: Area::rect(0, rect),
            };
            let partial = engine
                .render_area(&plan, &fp_in, &mut cache, &req, None, &NoMonitor)
                .map_err(|e| internal(format!("範囲の描画が失敗しました: {e}")))?;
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

    // 3. プレビューレベル 1 の計画と描画（Scaled / ScaledFullAnalysis / preview_params の無パニック確認）
    let fp_in_lvl = BTreeMap::from([(InputId(0), FingerprintedInput::new(input.clone(), source)?)]);
    match engine.plan_level(&plan, 1) {
        Ok(lp) => {
            let mut lvl_cache = NodeCache::new(4 << 20);
            if let Err(e) = engine.render_cached(
                &lp.plan,
                &fp_in_lvl,
                &mut lvl_cache,
                &RenderOptions::default(),
                &NoMonitor,
            ) && !matches!(e, EngineError::Limit(_))
            {
                return Err(internal(format!("レベル 1 の描画が失敗しました: {e}")));
            }
        }
        Err(EngineError::Limit(_)) => {}
        Err(e) => return Err(internal(format!("レベル 1 の計画が失敗しました: {e}"))),
    }

    Ok(M19Outcome::Rendered)
}

/// ファズの入口（`fuzz/fuzz_targets/m19_args.rs`・`tests/fuzz_smoke.rs`）。見つけた不具合は `Err(String)`。
pub fn fuzz_m19_args(data: &[u8]) -> Result<(), String> {
    m19_args_case(data).map(|_| ()).map_err(|e| e.to_string())
}

/// 全 19 操作の有効・境界・拒否ケースを網羅するシード。
pub fn m19_args_seeds() -> Result<Vec<Vec<u8>>, EngineError> {
    let engine = Engine::new()?;
    let mut seeds = Vec::new();
    let push_json = |seeds: &mut Vec<Vec<u8>>, head: M19ArgsHead, j: &serde_json::Value| {
        let mut b = head.bytes().to_vec();
        if let Ok(text) = serde_json::to_vec(j) {
            b.extend_from_slice(&text);
            seeds.push(b);
        }
    };
    let push_raw = |seeds: &mut Vec<Vec<u8>>, head: M19ArgsHead, body: &[u8]| {
        let mut b = head.bytes().to_vec();
        b.extend_from_slice(body);
        seeds.push(b);
    };

    // 1. 全 19 操作の登録済み examples() を JSON 種として追加（各形式を散らす）
    for (idx, &op) in M19Op::ALL.iter().enumerate() {
        let Some(reg) = engine.registry().get(op.id(), op.version()) else {
            continue;
        };
        for (k, ex) in reg.examples()?.into_iter().enumerate() {
            let head = M19ArgsHead {
                op: op.code(),
                fmt: ((idx + k) % 9) as u8,
                w: 11,
                h: 9,
                pattern: ((idx + k) % 6) as u8,
                seed: (idx * 7 + k + 1) as u8,
                region: 0x23,
                flags: if k % 2 == 1 { 0x04 } else { 0x00 },
            };
            push_json(&mut seeds, head, &ex.params);
        }
        // 構造化バイナリシード（有効寄り）
        let bin_head = M19ArgsHead {
            op: op.code(),
            fmt: (idx % 9) as u8,
            w: 15,
            h: 13,
            pattern: 3,
            seed: (idx + 3) as u8,
            region: 0x31,
            flags: 0,
        };
        push_raw(
            &mut seeds,
            bin_head,
            &[0x40, 0x60, 0x80, 0x20, 0x10, 0x00, 0x00, 0x00],
        );
        // 範囲外・不正型の拒否種（全 19 操作で Refused に届く）
        let bad_head = M19ArgsHead {
            op: op.code(),
            fmt: 0,
            w: 8,
            h: 8,
            pattern: 0,
            seed: 1,
            region: 0x11,
            flags: 0,
        };
        push_json(
            &mut seeds,
            bad_head,
            &serde_json::json!({ "unknownField": 1 }),
        );
    }

    // 2. 構造化引数の境界・異常種（curves 重複 x / 17 点、levels inBlack>=inWhite、mixer 欠損、rotate 巨大 size）
    let extra: &[(M19Op, serde_json::Value)] = &[
        (
            M19Op::Curves,
            serde_json::json!({ "master": [[0.0, 0.0], [0.5, 0.4], [0.5, 0.6], [1.0, 1.0]] }),
        ),
        (M19Op::Curves, serde_json::json!({ "master": [[0.0, 0.0]] })),
        (
            M19Op::Levels,
            serde_json::json!({ "master": { "inBlack": 0.6, "inWhite": 0.5, "gamma": 1.0 } }),
        ),
        (
            M19Op::Levels,
            serde_json::json!({ "master": { "gamma": 0.05 } }),
        ),
        (
            M19Op::ChannelMixer,
            serde_json::json!({ "red": { "r": 100.0, "g": 0.0, "b": 0.0 } }),
        ),
        (
            M19Op::Rotate,
            serde_json::json!({ "angle": 12.5, "canvas": "crop", "filter": "lanczos3", "size": { "w": 0, "h": 10 } }),
        ),
        (
            M19Op::Rotate,
            serde_json::json!({ "angle": 12.5, "canvas": "expand", "filter": "lanczos3", "size": { "w": 500, "h": 500 } }),
        ),
        (M19Op::GaussianBlur, serde_json::json!({ "radius": 250.0 })),
        (
            M19Op::UnsharpMask,
            serde_json::json!({ "amount": 500.0, "radius": 250.0, "threshold": 255 }),
        ),
    ];
    for (i, (op, j)) in extra.iter().enumerate() {
        let head = M19ArgsHead {
            op: op.code(),
            fmt: (i % 9) as u8,
            w: 12,
            h: 10,
            pattern: 3,
            seed: (i + 11) as u8,
            region: 0x22,
            flags: 0,
        };
        push_json(&mut seeds, head, j);
    }

    Ok(seeds)
}
