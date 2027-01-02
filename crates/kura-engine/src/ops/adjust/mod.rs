//! 画像の調整（M19。docs/editing.md §19.1・§19.2）。どれも位置によらない画素ごとの操作で、各フレームに持ち上げ
//! （`Lift::PerFrame`）、範囲は `Same`、プレビューのレベルは引数のまま（`Scaled`）、メタデータは保つ。
//!
//! 共通の規約（[`Adjust`]）：
//! - 引数が恒等（既定）なら、形式も含めて入力をそのまま返す（推論も入力の形のまま）。
//! - グレーの入力は、引数がグレーのまま描けるならグレーのまま（R の表・R の値を書く）、そうでなければ RGB に広げる
//!   （推論で引数から決める。`imaging::lut::widened`）。
//! - 画素は `imaging::lut`（表の操作は `apply`、画素ごとの関数は `apply_with`）で作る。Indexed8 はパレットの色に適用する。
//! - 画素ごとに色を混ぜる操作（段 2：色相彩度明度・自然な彩度・カラーバランス・チャンネルミキサー）は [`mix`] で、符号化
//!   された値 `v = c/M` の f64 の関数を適用して `⌊clamp(y)·M + 0.5⌋` に戻す（式を凍結する。ADR-249 (8)）。

pub mod auto_levels;
pub mod auto_white_balance;
pub mod channel_mixer;
pub mod color_balance;
pub mod curves;
pub mod dehaze;
pub mod exposure;
pub mod hsl;
pub mod invert;
pub mod levels;
pub mod local_tone;
pub mod lut_3d;
pub mod posterize;
pub mod threshold;
pub mod tone;
pub mod vibrance;
pub mod white_balance;

use std::sync::Arc;

use crate::error::{EngineError, Issues};
use crate::imaging::lut::{self, Luts};
use crate::imaging::pixels::is_16;
use crate::mapping::{SpaceMap, TimeMap};
use crate::monitor::Monitor;
use crate::op::{ApplyCx, Inferred, Lift, MetaAccess, Numeric, PortSpec, Signature, expect_inputs};
use crate::ops::util::{image_of, warn_assumed_linear};
use crate::render::region::{FrameTiles, Tiles, base_image, pick_of, splice_value};
use crate::shape::{Shape, ValueKind};
use crate::value::{Image, PixelFormat, Raster, Value};

/// 調整の入力（画像。フレームの列は各フレームに持ち上げる）。
const INPUTS: &[PortSpec] = &[PortSpec {
    name: "image",
    accepts: &[ValueKind::Image],
    optional: false,
}];

/// 調整の記述（入力 1 つ・各フレームに持ち上げる・メタデータを写像する）。
pub fn signature(numeric: Numeric) -> Signature {
    Signature {
        inputs: INPUTS,
        lift: Lift::PerFrame,
        numeric,
        meta: MetaAccess::Map,
    }
}

/// 調整の引数の性質と、画素の作り方。
pub trait Adjust {
    /// 操作の ID（エラーの文言に使う）。
    const NAME: &'static str;
    /// sRGB の伝達関数で線形光へ往復して計算する操作か（非対応 ICC への警告に使う。§19.6）。
    const LINEAR: bool = false;
    /// 恒等（既定）の引数か（入力をそのまま返す）。
    fn identity(&self) -> bool;
    /// グレーの入力を RGB に広げるか。
    fn widen(&self) -> bool {
        false
    }
    /// 画素を作る（`out_fmt` は推論の形式。`pick` は範囲の描画のタイルと前の値）。
    fn raster(
        &self,
        src: &Raster,
        out_fmt: PixelFormat,
        mon: &dyn Monitor,
        pick: Option<(&Tiles, Option<&Raster>)>,
    ) -> Result<Raster, EngineError>;
}

/// 推論：出力は入力と同じ大きさで、形式はグレーを広げるときだけ変わる。
pub fn infer<A: Adjust>(p: &A, inputs: &[Shape], sig: &Signature) -> Result<Inferred, Issues> {
    expect_inputs(inputs, sig)?;
    let Shape::Image { w, h, fmt } = inputs[0] else {
        return Err(Issues::none());
    };
    let fmt = if p.identity() || !p.widen() {
        fmt
    } else {
        lut::widened(fmt)
    };
    Ok(Inferred {
        shape: Shape::Image { w, h, fmt },
        space: SpaceMap::Identity,
        time: TimeMap::Identity,
        cost: w.max().saturating_mul(h.max()),
    })
}

/// 適用する（`region` があれば範囲の描画）。恒等の引数は入力をそのまま返す。
pub fn apply<A: Adjust>(
    p: &A,
    inputs: &[&Value],
    cx: &mut ApplyCx<'_>,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Value, EngineError> {
    if p.identity() {
        // 画素を作らない近道でも中止を確認する（E24）
        if cx.mon.canceled() {
            return Err(EngineError::Canceled);
        }
        return match region {
            None => Ok(inputs[0].clone()),
            Some((tiles, base)) => splice_value(inputs[0], tiles, base),
        };
    }
    let img = image_of(inputs[0], A::NAME)?;
    if A::LINEAR {
        warn_assumed_linear(cx, &img.meta, None);
    }
    let src = &img.px;
    let out_fmt = if p.widen() {
        lut::widened(src.format())
    } else {
        src.format()
    };
    let px = match region {
        None => p.raster(src, out_fmt, cx.mon, None)?,
        Some((tiles, base)) => {
            let pick = pick_of(tiles, 0, src.width(), src.height());
            p.raster(src, out_fmt, cx.mon, Some((&pick, base_image(base)?)))?
        }
    };
    Ok(Value::Image(Arc::new(Image {
        px,
        meta: img.meta.clone(),
    })))
}

/// 表の深さ（形式の深さ。Indexed8 はパレットの 8 ビット）が 16 ビットか。
pub fn sixteen(src: &Raster) -> bool {
    is_16(src.format())
}

/// 符号化された値の関数 `f(ch, v)`（ch は 0 = R・1 = G・2 = B、v は 0〜1）の表を作って適用する（`same` なら R の関数を
/// 3 つのチャンネルに共有する）。
pub fn encoded_luts(
    src: &Raster,
    out_fmt: PixelFormat,
    mon: &dyn Monitor,
    pick: Option<(&Tiles, Option<&Raster>)>,
    same: bool,
    f: impl Fn(usize, f64) -> f64 + Sync + Send,
) -> Result<Raster, EngineError> {
    let six = sixteen(src);
    let m = if six { 65_535.0 } else { 255.0 };
    let luts = Luts::build(six, same, mon, |ch, c| {
        lut::quantize(six, f(ch, f64::from(c) / m))
    })?;
    lut::apply(src, out_fmt, &luts, mon, pick)
}

/// 輝度 Y の係数（Rec. 709。docs/editing.md §19.1：f64 の Y・色相彩度明度の行列・チャンネルミキサーのモノクロの既定）。
pub const LUMA: [f64; 3] = [0.2126, 0.7152, 0.0722];

/// 符号化された値（0〜1）の (R, G, B) の輝度 Y（`0.2126·r + 0.7152·g + 0.0722·b` を左から足す。凍結する）。
pub fn luma_f(v: [f64; 3]) -> f64 {
    LUMA[0] * v[0] + LUMA[1] * v[1] + LUMA[2] * v[2]
}

/// 画素ごとに色を混ぜる関数 `f`（符号化された値 `c/M` の (R, G, B)（グレーは (v, v, v)）→ 出力の値。範囲の外は切る）を
/// 適用し、`⌊clamp(y)·M + 0.5⌋` で戻す（[`lut::quantize`]。M は形式の深さ、Indexed8 はパレットの 255）。グレーのまま描く
/// ときは R の値を書く（`lut::apply_with`）。
pub fn mix(
    src: &Raster,
    out_fmt: PixelFormat,
    mon: &dyn Monitor,
    pick: Option<(&Tiles, Option<&Raster>)>,
    f: impl Fn([f64; 3]) -> [f64; 3] + Sync + Send,
) -> Result<Raster, EngineError> {
    let six = sixteen(src);
    let m = if six { 65_535.0 } else { 255.0 };
    lut::apply_with(src, out_fmt, mon, pick, |c| {
        let o = f([c[0] as f64 / m, c[1] as f64 / m, c[2] as f64 / m]);
        // quantize は 0..=M（M ≤ 65,535）を返すので u16 に収まる
        [
            lut::quantize(six, o[0]) as u16,
            lut::quantize(six, o[1]) as u16,
            lut::quantize(six, o[2]) as u16,
        ]
    })
}

/// 明度（色相彩度明度の `lightness`。t は −1〜1）：t > 0 で `v + (1 − v)·t`、t < 0 で `v·(1 + t)`、0 はそのまま。
pub fn lighten(v: f64, t: f64) -> f64 {
    if t > 0.0 {
        v + (1.0 - v) * t
    } else if t < 0.0 {
        v * (1.0 + t)
    } else {
        v
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::imaging::pixels::{read_rgba, write_rgba};
    use crate::monitor::NoMonitor;
    use crate::render::Engine;
    use crate::test_helpers::{render_with, single_node_graph};
    use crate::testgen::InputGen;

    /// 調整ごとの、既定でない引数（色のチャンネルを変えるものを含む）と、グレーの入力を RGB に広げるか。
    fn cases() -> Vec<(&'static str, serde_json::Value, bool)> {
        vec![
            ("adjust.exposure", json!({ "ev": 0.8 }), false),
            ("adjust.exposure", json!({ "ev": -1.7 }), false),
            (
                "adjust.white_balance",
                json!({ "temperature": 40, "tint": -25 }),
                true,
            ),
            (
                "adjust.hsl",
                json!({ "hue": 50, "saturation": 30, "lightness": -10 }),
                false,
            ),
            ("adjust.hsl", json!({ "hue": 50, "saturation": 30 }), false),
            ("adjust.hsl", json!({ "lightness": 30 }), false),
            (
                "adjust.hsl",
                json!({ "mode": "colorize", "colorHue": 200, "colorSaturation": 60, "lightness": 10 }),
                true,
            ),
            (
                "adjust.vibrance",
                json!({ "vibrance": 60, "saturation": 20 }),
                false,
            ),
            (
                "adjust.color_balance",
                json!({ "shadowsCyanRed": 30, "highlightsYellowBlue": -20 }),
                true,
            ),
            (
                "adjust.channel_mixer",
                json!({ "red": { "r": 50, "g": 50, "b": 0, "constant": 0 } }),
                true,
            ),
            (
                "adjust.channel_mixer",
                json!({ "mode": "monochrome", "gray": { "r": 30, "g": 60, "b": 10, "constant": 5 } }),
                false,
            ),
            (
                "adjust.tone",
                json!({ "brightness": 30, "contrast": -45, "highlights": 60, "shadows": -20,
                        "whites": -35, "blacks": 50 }),
                false,
            ),
            (
                "adjust.levels",
                json!({ "master": { "inBlack": 0.1, "gamma": 1.6, "outWhite": 0.9 } }),
                false,
            ),
            (
                "adjust.levels",
                json!({ "red": { "inWhite": 0.6 }, "blue": { "outBlack": 0.8, "outWhite": 0.2 } }),
                true,
            ),
            ("adjust.levels", json!({ "green": { "gamma": 2.2 } }), true),
            (
                "adjust.curves",
                json!({ "master": [[0.0, 0.1], [0.4, 0.7], [1.0, 0.9]] }),
                false,
            ),
            (
                "adjust.curves",
                json!({ "green": [[0.2, 0.0], [0.8, 1.0]], "master": [[0.0, 1.0], [1.0, 0.0]] }),
                true,
            ),
            (
                "adjust.curves",
                json!({ "blue": [[0.0, 0.3], [1.0, 0.6]] }),
                true,
            ),
            ("adjust.invert", json!({}), false),
            ("adjust.posterize", json!({ "levels": 5 }), false),
            ("adjust.threshold", json!({ "level": 101 }), false),
            (
                "adjust.auto_levels",
                json!({ "clip": 1.0, "perChannel": false }),
                false,
            ),
            (
                "adjust.auto_levels",
                json!({ "clip": 1.0, "perChannel": true }),
                false,
            ),
            ("adjust.auto_white_balance", json!({ "amount": 100 }), false),
        ]
    }

    fn render(engine: &Engine, op: &str, params: &serde_json::Value, input: Value) -> Arc<Image> {
        let g = single_node_graph(op, 1, params.clone()).unwrap();
        match render_with(engine, &g, input, Default::default(), &NoMonitor).unwrap() {
            Value::Image(img) => img,
            _ => panic!("{op}"),
        }
    }

    /// 画素を別の形式に変換する（グレーを RGB に広げる・パレットを Rgba8 にする。値は変えない）。
    fn to_format(img: &Image, fmt: PixelFormat) -> Value {
        let px = &img.px;
        let pal = px.palette().map(|p| p.colors.clone());
        let bpp = fmt.bytes_per_pixel();
        let mut rows = vec![0u8; px.width() as usize * px.height() as usize * bpp];
        for y in 0..px.height() {
            for x in 0..px.width() {
                let c = read_rgba(px.format(), pal.as_deref(), px.pixel(x, y).unwrap()).unwrap();
                let i = (y as usize * px.width() as usize + x as usize) * bpp;
                write_rgba(fmt, c, &mut rows[i..i + bpp]).unwrap();
            }
        }
        let px = Raster::from_rows(px.width(), px.height(), fmt, None, &rows).unwrap();
        Value::Image(Arc::new(Image {
            px,
            meta: img.meta.clone(),
        }))
    }

    fn pixels(img: &Image) -> Vec<[u32; 4]> {
        let pal = img.px.palette().map(|p| p.colors.clone());
        let mut out = Vec::new();
        for y in 0..img.px.height() {
            for x in 0..img.px.width() {
                out.push(
                    read_rgba(img.px.format(), pal.as_deref(), img.px.pixel(x, y).unwrap())
                        .unwrap(),
                );
            }
        }
        out
    }

    fn noise(fmt: PixelFormat, seed: u64) -> Arc<Image> {
        match (InputGen::Noise {
            w: 37,
            h: 21,
            fmt,
            seed,
        })
        .generate()
        .unwrap()
        {
            Value::Image(img) => img,
            _ => panic!(),
        }
    }

    /// Indexed8 はパレットに適用し（番号はそのまま）、Rgba8 に広げてから適用した値と同じ色になる。
    #[test]
    fn palette_matches_rgba8() {
        let engine = Engine::new().unwrap();
        let src = noise(PixelFormat::Indexed8, 7);
        for (op, params, _) in cases() {
            let a = render(&engine, op, &params, Value::Image(src.clone()));
            assert_eq!(a.px.format(), PixelFormat::Indexed8, "{op}");
            assert_eq!(a.px.to_rows().unwrap(), src.px.to_rows().unwrap(), "{op}");
            let b = render(&engine, op, &params, to_format(&src, PixelFormat::Rgba8));
            assert_eq!(pixels(&a), pixels(&b), "{op} {params}");
        }
    }

    /// グレーの入力の出力の形式は引数ごとに決めた形式（R・G・B のどれかを変えるレベル・カーブ、色を付ける調整だけ広げる）。
    /// グレーのまま描いた値も (v, v, v, a) と読んで、RGB に広げてから適用した値と全チャンネルで同じ。ただし色相彩度明度の
    /// 行列は f64 では行の和がちょうど 1 にならないので、明度も動かすと、グレーのまま描くときに使わない 2・3 行目の G・B
    /// だけは四捨五入の境で 1 まで違ってよい（§19.1。1 行目の R とアルファ、明度 0 の引数は、どれもちょうど同じ）。
    #[test]
    fn gray_matches_widened_rgb() {
        let engine = Engine::new().unwrap();
        for fmt in [
            PixelFormat::Gray8,
            PixelFormat::GrayA8,
            PixelFormat::Gray16,
            PixelFormat::GrayA16,
        ] {
            let src = noise(fmt, 11);
            let wide = lut::widened(fmt);
            for (op, params, widens) in cases() {
                let a = render(&engine, op, &params, Value::Image(src.clone()));
                let b = render(&engine, op, &params, to_format(&src, wide));
                let want = if widens { wide } else { fmt };
                assert_eq!(a.px.format(), want, "{op} {params} {fmt:?}");
                // グレーのまま描いた値も (v, v, v, a) と読むので、広げてから適用した値と全チャンネルで同じ
                // （グレーのままにするのは、広げてから適用すると R = G = B になる引数だけ）
                let gb = u32::from(
                    op == "adjust.hsl"
                        && params.get("hue").is_some()
                        && params.get("lightness").is_some(),
                );
                for (pa, pb) in pixels(&a).iter().zip(pixels(&b)) {
                    for ((x, y), tol) in pa.iter().zip(pb).zip([0, gb, gb, 0]) {
                        assert!(x.abs_diff(y) <= tol, "{op} {params} {fmt:?} {pa:?} {pb:?}");
                    }
                }
            }
        }
    }

    /// 段 2 の操作をエンジンで描いた画素の値（8 ビット）。期待値は §19.2 の式を別のツール（Python）で計算したもの。部品の
    /// テストとゴールデンでは気づけない、チャンネルの対応（R と B の入れ替わりなど）と画素までの並びを見る。
    #[test]
    fn color_ops_match_independent_values() {
        let engine = Engine::new().unwrap();
        let (gray, skin) = ([128u8, 128, 128], [200u8, 120, 60]);
        let balance = |keep: bool| {
            json!({ "shadowsCyanRed": -50, "shadowsYellowBlue": 40, "midtonesMagentaGreen": 10,
                    "highlightsCyanRed": 45, "highlightsYellowBlue": -50, "preserveLuminosity": keep })
        };
        let cases = [
            (
                "adjust.white_balance",
                json!({ "temperature": 100 }),
                gray,
                [163, 119, 85],
            ),
            (
                "adjust.white_balance",
                json!({ "temperature": -100 }),
                skin,
                [149, 122, 86],
            ),
            (
                "adjust.white_balance",
                json!({ "tint": 100 }),
                gray,
                [135, 125, 135],
            ),
            (
                "adjust.hsl",
                json!({ "hue": 40, "saturation": 50, "lightness": -15 }),
                skin,
                [119, 124, 0],
            ),
            (
                "adjust.hsl",
                json!({ "mode": "colorize", "colorHue": 30, "colorSaturation": 70, "lightness": 10 }),
                skin,
                [222, 145, 68],
            ),
            (
                "adjust.vibrance",
                json!({ "vibrance": 80, "saturation": 30 }),
                skin,
                [252, 110, 4],
            ),
            ("adjust.color_balance", balance(true), skin, [198, 121, 54]),
            ("adjust.color_balance", balance(false), skin, [201, 124, 57]),
            (
                "adjust.channel_mixer",
                json!({ "red": { "r": 70, "g": 40, "b": -10, "constant": 0 },
                        "blue": { "r": 0, "g": 30, "b": 80, "constant": -5 } }),
                skin,
                [182, 120, 71],
            ),
        ];
        for (op, params, color, want) in cases {
            let px = Raster::from_rows(2, 1, PixelFormat::Rgb8, None, &color.repeat(2)).unwrap();
            let input = Value::Image(Arc::new(Image {
                px,
                meta: noise(PixelFormat::Rgb8, 1).meta.clone(),
            }));
            let out = render(&engine, op, &params, input);
            assert_eq!(out.px.pixel(1, 0).unwrap(), want, "{op} {params}");
        }
    }
}
