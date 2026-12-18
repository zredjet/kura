//! `adjust.posterize` v1：ポスタリゼーション（docs/editing.md §19.2）。n 段に量子化する整数の表の操作（`Numeric::Exact`）：
//! `q = ⌊(2c(n − 1) + M) / 2M⌋`、`c′ = ⌊(2qM + (n − 1)) / 2(n − 1)⌋`（どちらも四捨五入。0 と M は動かない）。
//! グレーはグレーのまま、Indexed8 はパレットの色に当てる。

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::imaging::lut::{self, Luts};
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Numeric, Op, OpParams, ParamKind, ParamSchema,
    Signature, Unit, spec,
};
use crate::ops::adjust::{self, Adjust};
use crate::render::preview::Preview;
use crate::render::region::{FrameTiles, Reach, Tiles};
use crate::shape::Shape;
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Raster, Value};

/// 引数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PosterizeParams {
    /// 段の数 n（2〜255）。
    pub levels: u32,
}

impl Default for PosterizeParams {
    fn default() -> Self {
        Self { levels: 4 }
    }
}

impl OpParams for PosterizeParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec(
                "levels",
                ParamKind::Int {
                    min: 2,
                    max: 255,
                    step: 1,
                },
                Unit::None,
                json!(4),
            )],
        }
    }
}

/// 符号化の値 c（0..=m）を n 段に量子化した値。
pub fn posterize(c: u32, n: u32, m: u32) -> u32 {
    let (c, n, m) = (u64::from(c), u64::from(n), u64::from(m));
    let q = (2 * c * (n - 1) + m) / (2 * m);
    ((2 * q * m + (n - 1)) / (2 * (n - 1))) as u32
}

impl Adjust for PosterizeParams {
    const NAME: &'static str = Posterize::ID;

    fn identity(&self) -> bool {
        false
    }

    fn raster(
        &self,
        src: &Raster,
        out_fmt: PixelFormat,
        mon: &dyn Monitor,
        pick: Option<(&Tiles, Option<&Raster>)>,
    ) -> Result<Raster, EngineError> {
        let six = adjust::sixteen(src);
        let m = if six { 65_535 } else { 255 };
        // 読み込みで 2〜255 を確かめてある（範囲の外の値で割らないよう、ここでも 2 以上にする）
        let n = self.levels.max(2);
        let luts = Luts::build(six, true, mon, |_, c| posterize(c, n, m))?;
        lut::apply(src, out_fmt, &luts, mon, pick)
    }
}

/// ポスタリゼーション。
pub struct Posterize;

impl Op for Posterize {
    const ID: &'static str = "adjust.posterize";
    const VERSION: u16 = 1;
    type Params = PosterizeParams;

    fn signature() -> Signature {
        adjust::signature(Numeric::Exact)
    }

    fn infer(p: &PosterizeParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        adjust::infer(p, inputs, &Self::signature())
    }

    fn apply(
        p: &PosterizeParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        adjust::apply(p, inputs, cx.mon, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<PosterizeParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "four-rgba8-across-tiles",
                params: PosterizeParams { levels: 4 },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 111)],
            },
            Example {
                name: "two-rgb16",
                params: PosterizeParams { levels: 2 },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 112)],
            },
            Example {
                name: "seven-gray8",
                params: PosterizeParams { levels: 7 },
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 113)],
            },
            Example {
                name: "indexed-frames-palette",
                params: PosterizeParams { levels: 3 },
                inputs: vec![InputGen::NoiseFrames {
                    w: 9,
                    h: 7,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 114,
                }],
            },
            // 1 枚の Indexed8 で複数のタイル（範囲の描画が、選ばないタイルを継いでからパレットを替える道を通る）
            Example {
                name: "indexed-across-tiles",
                params: PosterizeParams { levels: 5 },
                inputs: vec![noise(300, 270, PixelFormat::Indexed8, 115)],
            },
        ]
    }

    const REGION: bool = true;

    fn reach(_p: &PosterizeParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &PosterizeParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(adjust::apply(p, inputs, cx.mon, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &PosterizeParams) -> Preview {
        Preview::Scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 出力はちょうど n 種類の値で、0 と M は動かず、単調。n = 256 相当（8 ビットの 255 段）でも範囲に収まる。
    #[test]
    fn exactly_n_levels_monotone_and_fixed_ends() {
        for (m, ns) in [
            (255u32, vec![2u32, 3, 4, 7, 16, 255]),
            (65_535, vec![2, 5, 255]),
        ] {
            for n in ns {
                let mut seen = Vec::new();
                let mut prev = 0;
                for c in 0..=m {
                    let v = posterize(c, n, m);
                    assert!(v <= m && v >= prev, "{m} {n} {c}");
                    if seen.last() != Some(&v) {
                        seen.push(v);
                    }
                    prev = v;
                }
                assert_eq!(seen.len() as u32, n, "{m} {n}");
                assert_eq!((posterize(0, n, m), posterize(m, n, m)), (0, m));
            }
        }
        // 2 段は半分で分かれる
        assert_eq!((posterize(127, 2, 255), posterize(128, 2, 255)), (0, 255));
    }
}
