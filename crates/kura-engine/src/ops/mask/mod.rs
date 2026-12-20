//! マスク操作（M21。docs/editing.md §21）。
//!
//! - 値は既存の `Value::Image`（`PixelFormat::Gray8` / `PixelFormat::Gray16`）＋疎な `Tile::Zero`。
//! - 全操作とも `Lift::None`（1 枚の画像のみ対象）。
//! - 段 1：`mask.shape`・`mask.paint`・`mask.combine`・`mask.refine`。

pub mod combine;
pub mod paint;
pub mod refine;
pub mod shape;

use serde::{Deserialize, Serialize};

use crate::error::Issues;
use crate::ops::util::bad_input;
use crate::shape::Shape;
use crate::value::PixelFormat;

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
