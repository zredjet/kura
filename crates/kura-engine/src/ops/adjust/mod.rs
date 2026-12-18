//! 画像の調整（M19。docs/editing.md §19.1・§19.2）。どれも位置によらない画素ごとの操作で、各フレームに持ち上げ
//! （`Lift::PerFrame`）、範囲は `Same`、プレビューの段は引数のまま（`Scaled`）、メタデータは保つ。
//!
//! 共通の約束（[`Adjust`]）：
//! - 引数が恒等（既定）なら、形式も含めて入力をそのまま返す（推論も入力の形のまま）。
//! - グレーの入力は、引数がグレーのまま描けるならグレーのまま（R の表・R の値を書く）、そうでなければ RGB に広げる
//!   （推論で引数から決める。`imaging::lut::widened`）。
//! - 画素は `imaging::lut`（表の操作は `apply`、画素ごとの関数は `apply_with`）で作る。Indexed8 はパレットの色に当てる。

pub mod curves;
pub mod exposure;
pub mod invert;
pub mod levels;
pub mod posterize;
pub mod threshold;
pub mod tone;

use std::sync::Arc;

use crate::error::{EngineError, Issues};
use crate::imaging::lut::{self, Luts};
use crate::imaging::pixels::is_16;
use crate::mapping::{SpaceMap, TimeMap};
use crate::monitor::Monitor;
use crate::op::{Inferred, Lift, MetaAccess, Numeric, PortSpec, Signature, expect_inputs};
use crate::ops::util::image_of;
use crate::render::region::{FrameTiles, Tiles, base_image, pick_of, splice_value};
use crate::shape::{Shape, ValueKind};
use crate::value::{Image, PixelFormat, Raster, Value};

/// 調整の入力（画像。フレームの列は各フレームに持ち上げる）。
const INPUTS: &[PortSpec] = &[PortSpec {
    name: "image",
    accepts: &[ValueKind::Image],
}];

/// 調整の記述（入力 1 つ・各フレームに持ち上げる・メタデータを写す）。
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
    /// 操作の ID（誤りの文言に使う）。
    const NAME: &'static str;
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

/// 当てる（`region` があれば範囲の描画）。恒等の引数は入力をそのまま返す。
pub fn apply<A: Adjust>(
    p: &A,
    inputs: &[&Value],
    mon: &dyn Monitor,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Value, EngineError> {
    if p.identity() {
        // 画素を作らない近道でも中止を確かめる（E24）
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        return match region {
            None => Ok(inputs[0].clone()),
            Some((tiles, base)) => splice_value(inputs[0], tiles, base),
        };
    }
    let img = image_of(inputs[0], A::NAME)?;
    let src = &img.px;
    let out_fmt = if p.widen() {
        lut::widened(src.format())
    } else {
        src.format()
    };
    let px = match region {
        None => p.raster(src, out_fmt, mon, None)?,
        Some((tiles, base)) => {
            let pick = pick_of(tiles, 0, src.width(), src.height());
            p.raster(src, out_fmt, mon, Some((&pick, base_image(base)?)))?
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

/// 符号化された値の関数 `f(ch, v)`（ch は 0 = R・1 = G・2 = B、v は 0〜1）の表を作って当てる（`same` なら R の関数を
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::imaging::pixels::{read_rgba, write_rgba};
    use crate::monitor::NoMonitor;
    use crate::render::Engine;
    use crate::testgen::InputGen;
    use crate::testing::{render_with, single_node_graph};

    /// 調整ごとの、既定でない引数（色のチャンネルを変えるものを含む）と、グレーの入力を RGB に広げるか。
    fn cases() -> Vec<(&'static str, serde_json::Value, bool)> {
        vec![
            ("adjust.exposure", json!({ "ev": 0.8 }), false),
            ("adjust.exposure", json!({ "ev": -1.7 }), false),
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
        ]
    }

    fn render(engine: &Engine, op: &str, params: &serde_json::Value, input: Value) -> Arc<Image> {
        let g = single_node_graph(op, 1, params.clone()).unwrap();
        match render_with(engine, &g, input, Default::default(), &NoMonitor).unwrap() {
            Value::Image(img) => img,
            _ => panic!("{op}"),
        }
    }

    /// 画素を別の形式に写す（グレーを RGB に広げる・パレットを Rgba8 にする。値は変えない）。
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

    /// Indexed8 はパレットに当て（番号はそのまま）、Rgba8 に広げてから当てた値と同じ色になる。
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

    /// グレーの入力の出力の形式は引数ごとに決めた形式（R・G・B のどれかを変えるレベル・カーブだけ広げる）。グレーのまま
    /// 描いた値も (v, v, v, a) と読んで、RGB に広げてから当てた値と全チャンネルで同じ（表の操作・しきい値はちょうど同じ）。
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
                // グレーのまま描いた値も (v, v, v, a) と読むので、広げてから当てた値と全チャンネルで同じ
                // （グレーのままにするのは、広げてから当てると R = G = B になる引数だけ）
                assert_eq!(pixels(&a), pixels(&b), "{op} {params} {fmt:?}");
            }
        }
    }
}
