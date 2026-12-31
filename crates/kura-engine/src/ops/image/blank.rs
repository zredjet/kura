//! `image.blank` v1：0 入力で指定の大きさ・形式・色の画像を生成する（M20 段 1。docs/editing.md §20.1）。
//!
//! - 空の画素レイヤーブランチ（M22）やテスト用のブランチの起点になる。
//! - 1 画素のバイト列が全バイト `0` になる色（`rgba8`/`rgba16`/`grayA8`/`grayA16` の `[0, 0, 0, 0]` や
//!   `rgb*`/`gray*` の黒 `[0, 0, 0, 255]` 等）では全タイルを `Tile::Zero` として生成し、24MP でもヒープ確保 ≒ 0 B。
//! - パレットを持たないため `Indexed8` は受け付けない。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::geom::COORD_LIMIT;
use crate::imaging::pixels::color_bytes;
use crate::mapping::{SpaceMap, TimeMap};
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, Signature, Unit, expect_inputs, spec,
};
use crate::ops::util::{bad_param, param_issue};
use crate::render::preview::{Preview, scale_len};
use crate::render::region::{FrameTiles, Reach, base_image, pick_of};
use crate::shape::{Dim, Shape};
use crate::value::{Image, ImageMeta, PixelFormat, Raster, Value};

fn default_dim() -> u32 {
    256
}

fn default_format() -> PixelFormat {
    PixelFormat::Rgba8
}

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlankParams {
    /// 画像の幅（1 以上）。
    #[serde(default = "default_dim")]
    pub width: u32,
    /// 画像の高さ（1 以上）。
    #[serde(default = "default_dim")]
    pub height: u32,
    /// 画素の形式（`Indexed8` 以外の 8 形式）。
    #[serde(default = "default_format")]
    pub format: PixelFormat,
    /// 塗りつぶす色（ストレートの RGBA8。既定は透明 `[0, 0, 0, 0]`）。
    #[serde(default)]
    pub color: [u8; 4],
}

impl OpParams for BlankParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "width",
                    ParamKind::Int {
                        min: 1,
                        max: COORD_LIMIT,
                        step: 1,
                    },
                    Unit::Px,
                    json!(256),
                )
                .source(),
                spec(
                    "height",
                    ParamKind::Int {
                        min: 1,
                        max: COORD_LIMIT,
                        step: 1,
                    },
                    Unit::Px,
                    json!(256),
                )
                .source(),
                spec(
                    "format",
                    ParamKind::Enum {
                        values: &[
                            "gray8", "grayA8", "rgb8", "rgba8", "gray16", "grayA16", "rgb16",
                            "rgba16",
                        ],
                    },
                    Unit::None,
                    json!("rgba8"),
                ),
                spec(
                    "color",
                    ParamKind::Color { alpha: true },
                    Unit::None,
                    json!([0, 0, 0, 0]),
                ),
            ],
        }
    }
}

/// 空白の画像を生成する（0 入力）。
pub struct Blank;

fn validate_params(p: &BlankParams) -> Result<Vec<u8>, Issues> {
    if p.width == 0 {
        return Err(bad_param("width", "幅は 1 以上にしてください"));
    }
    if p.height == 0 {
        return Err(bad_param("height", "高さは 1 以上にしてください"));
    }
    if p.format == PixelFormat::Indexed8 {
        return Err(bad_param(
            "format",
            "パレットのない空白画像に indexed8 は指定できません",
        ));
    }
    color_bytes(p.format, p.color).map_err(|m| bad_param("color", m))
}

impl Op for Blank {
    const ID: &'static str = "image.blank";
    const VERSION: u16 = 1;
    type Params = BlankParams;

    fn signature() -> Signature {
        Signature {
            inputs: &[],
            lift: Lift::None,
            numeric: Numeric::Exact,
            meta: MetaAccess::Write,
        }
    }

    fn infer(p: &BlankParams, inputs: &[Shape], cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        validate_params(p)?;
        if u64::from(p.width) > cx.limits.max_dim {
            return Err(param_issue(
                "width",
                IssueCode::TooLarge,
                format!("幅 {} が上限 {} を超えています", p.width, cx.limits.max_dim),
            ));
        }
        if u64::from(p.height) > cx.limits.max_dim {
            return Err(param_issue(
                "height",
                IssueCode::TooLarge,
                format!(
                    "高さ {} が上限 {} を超えています",
                    p.height, cx.limits.max_dim
                ),
            ));
        }
        let shape = Shape::Image {
            w: Dim::Exact(u64::from(p.width)),
            h: Dim::Exact(u64::from(p.height)),
            fmt: p.format,
        };
        if let Err(msg) = cx.limits.check(&shape) {
            return Err(Issues::one(Issue::error(IssueCode::TooLarge, msg)));
        }
        Ok(Inferred {
            shape,
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: u64::from(p.width).saturating_mul(u64::from(p.height)),
        })
    }

    fn output_bytes(p: &BlankParams, _inputs: &[Shape], out: &Shape) -> u64 {
        match validate_params(p) {
            Ok(px_bytes) if px_bytes.iter().all(|&b| b == 0) => 0,
            _ => out.value_bytes(),
        }
    }

    fn apply(
        p: &BlankParams,
        _inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let px_bytes = validate_params(p).map_err(EngineError::Invalid)?;
        let shape = Shape::Image {
            w: Dim::Exact(u64::from(p.width)),
            h: Dim::Exact(u64::from(p.height)),
            fmt: p.format,
        };
        cx.limits.check(&shape).map_err(EngineError::Limit)?;
        let px = if px_bytes.iter().all(|&b| b == 0) {
            let r = Raster::zeroed(p.width, p.height, p.format, None)?;
            cx.check()?;
            r
        } else {
            Raster::from_tile_fn(p.width, p.height, p.format, None, cx.mon, |_, out| {
                for chunk in out.chunks_exact_mut(px_bytes.len()) {
                    chunk.copy_from_slice(&px_bytes);
                }
                Ok(())
            })?
        };
        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }))))
    }

    const REGION: bool = true;

    fn reach(_p: &BlankParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &BlankParams,
        _inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        let run = || -> Result<Applied, EngineError> {
            cx.check()?;
            let px_bytes = validate_params(p).map_err(EngineError::Invalid)?;
            let shape = Shape::Image {
                w: Dim::Exact(u64::from(p.width)),
                h: Dim::Exact(u64::from(p.height)),
                fmt: p.format,
            };
            cx.limits.check(&shape).map_err(EngineError::Limit)?;
            let pick = pick_of(tiles, 0, p.width, p.height);
            let base_px = base_image(base)?;
            let px = if px_bytes.iter().all(|&b| b == 0) {
                let r = Raster::zeroed_picked(p.width, p.height, p.format, None, &pick, base_px)?;
                cx.check()?;
                r
            } else {
                Raster::from_tiles_picked(
                    p.width,
                    p.height,
                    p.format,
                    None,
                    cx.mon,
                    &pick,
                    base_px,
                    |_, out| {
                        for chunk in out.chunks_exact_mut(px_bytes.len()) {
                            chunk.copy_from_slice(&px_bytes);
                        }
                        Ok(())
                    },
                )?
            };
            Ok(Applied::value(Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }))))
        };
        Some(run())
    }

    fn preview(_p: &BlankParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &BlankParams,
        level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> BlankParams {
        BlankParams {
            width: scale_len(p.width, level),
            height: scale_len(p.height, level),
            format: p.format,
            color: p.color,
        }
    }

    fn examples() -> Vec<Example<BlankParams>> {
        vec![
            Example {
                name: "transparent-rgba8",
                params: BlankParams {
                    width: 300,
                    height: 260,
                    format: PixelFormat::Rgba8,
                    color: [0, 0, 0, 0],
                },
                inputs: vec![],
            },
            Example {
                name: "solid-rgb8",
                params: BlankParams {
                    width: 16,
                    height: 12,
                    format: PixelFormat::Rgb8,
                    color: [10, 120, 240, 255],
                },
                inputs: vec![],
            },
            Example {
                name: "black-rgb16-zero",
                params: BlankParams {
                    width: 260,
                    height: 10,
                    format: PixelFormat::Rgb16,
                    color: [0, 0, 0, 255],
                },
                inputs: vec![],
            },
            Example {
                name: "gray16-mid",
                params: BlankParams {
                    width: 10,
                    height: 8,
                    format: PixelFormat::Gray16,
                    color: [128, 128, 128, 255],
                },
                inputs: vec![],
            },
            Example {
                name: "straight-alpha-zero-rgb",
                params: BlankParams {
                    width: 8,
                    height: 6,
                    format: PixelFormat::Rgba8,
                    color: [10, 20, 30, 0],
                },
                inputs: vec![],
            },
        ]
    }
}
