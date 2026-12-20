//! マスク操作（M21。docs/editing.md §21）。
//!
//! - 値は既存の `Value::Image`（`PixelFormat::Gray8` / `PixelFormat::Gray16`）＋疎な `Tile::Zero`。
//! - 全操作とも `Lift::None`（1 枚の画像のみ対象）。
//! - 段 1：`mask.shape`・`mask.paint`・`mask.combine`・`mask.refine`。
//! - 段 2：`mask.wand`・`mask.color_range`・`mask.fill`・`mask.erase`。

pub mod color_range;
pub mod combine;
pub mod erase;
pub mod fill;
pub mod paint;
pub mod refine;
pub mod shape;
pub mod wand;

use serde::{Deserialize, Serialize};

use crate::error::Issues;
use crate::geom::IRect;
use crate::mapping::IntAffine;
use crate::ops::util::bad_input;
use crate::render::region::{Area, Reach, exact_image_size};
use crate::shape::Shape;
use crate::value::{PixelFormat, Raster};

/// マスク生成操作の出力形式（既定 `gray8`、任意 `gray16`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MaskFormat {
    #[default]
    Gray8,
    Gray16,
}

impl MaskFormat {
    /// 対応する [`PixelFormat`]。
    pub const fn pixel_format(self) -> PixelFormat {
        match self {
            Self::Gray8 => PixelFormat::Gray8,
            Self::Gray16 => PixelFormat::Gray16,
        }
    }
}

/// マスクとして受け付ける画素形式（`Gray8` / `Gray16`）か。
#[inline]
pub const fn is_mask_format(fmt: PixelFormat) -> bool {
    matches!(fmt, PixelFormat::Gray8 | PixelFormat::Gray16)
}

/// 入力 `shape` が `Gray8` / `Gray16` の 1 枚画像であることを確かめ、形式を返す。
pub(crate) fn expect_mask_shape(shape: Shape, port_label: &str) -> Result<PixelFormat, Issues> {
    match shape {
        Shape::Image { fmt, .. } if is_mask_format(fmt) => Ok(fmt),
        _ => Err(bad_input(format!(
            "{port_label} は Gray8 または Gray16 のマスク画像にしてください"
        ))),
    }
}

/// 整数丸め除算：`⌊(2n + d) / (2d)⌋`（`d > 0`、`2n + d` が `u64` に収まる範囲）。
#[inline]
pub(crate) const fn round_div_u64(n: u64, d: u64) -> u64 {
    (2 * n + d) / (2 * d)
}

/// 1 画素のマスク値（`Gray8` は `× 257`、`Gray16` はそのまま）を `0..=65535` で読む。
#[inline]
pub(crate) fn read_mask_u16(fmt: PixelFormat, px: &[u8]) -> u64 {
    if fmt == PixelFormat::Gray16 {
        u64::from(u16::from_le_bytes([px[0], px[1]]))
    } else {
        u64::from(px[0]) * 257
    }
}

/// `base` の全バイト 0 タイルを `out_fmt` へ変換しても全バイト 0 のままか。
/// 不透明形式（`Rgb*`・`Gray*`）の黒 `[0, 0, 0]` はアルファ付き形式へ昇格すると `[0, 0, 0, M]` になり 0 ではないため `false`。
pub(crate) fn base_zero_stays_zero(base: &Raster, out_fmt: PixelFormat) -> bool {
    match base.format() {
        PixelFormat::Indexed8 => base
            .palette()
            .and_then(|p| p.colors.first())
            .is_some_and(|&c| c == [0, 0, 0, 0]),
        f if !f.has_alpha() && out_fmt.has_alpha() => false,
        _ => true,
    }
}

/// `base`（ポート 0）と `mask`（ポート 1）の重なり矩形（`AtMost` は保守的に `Area::All`）。
pub(crate) fn mask_active_area(inputs: &[Shape]) -> Area {
    let Some(base_size) = inputs.first().and_then(exact_image_size) else {
        return Area::All;
    };
    let mut x1 = i64::from(base_size.w);
    let mut y1 = i64::from(base_size.h);
    if let Some(Shape::Image { w: mw, h: mh, .. }) = inputs.get(1) {
        x1 = x1.min(i64::try_from(mw.max()).unwrap_or(i64::MAX));
        y1 = y1.min(i64::try_from(mh.max()).unwrap_or(i64::MAX));
    }
    if x1 <= 0 || y1 <= 0 {
        return Area::Empty;
    }
    Area::rect(0, IRect::new(0, 0, x1 as u32, y1 as u32))
}

/// ポート 1（`mask`）の `Reach`：恒等時は `Empty`、両側サイズ確定時は `Affine(translate(0, 0), mask_size, base_size)`、
/// 不確定時は `Same`。
pub(crate) fn mask_port_reach(is_identity: bool, inputs: &[Shape]) -> Reach {
    if is_identity {
        return Reach::Empty;
    }
    match (
        inputs.first().and_then(exact_image_size),
        inputs.get(1).and_then(exact_image_size),
    ) {
        (Some(base_size), Some(mask_size)) => Reach::Affine {
            m: IntAffine::translate(0, 0),
            in_size: mask_size,
            out_size: base_size,
        },
        _ => Reach::Same,
    }
}
