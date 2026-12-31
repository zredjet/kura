//! 選択範囲・マスク表示・レイヤーサムネイル DTO（M21 / M22）。

use kura_core::edit::editor::{
    LayerThumbInfo, LayerThumbOutcome, MaskViewInfo, MaskViewOutcome, SelectionCombineMode,
    SelectionOp, SelectionOpOutcome, SelectionRefineSummary, SelectionSummary,
};
use kura_engine::doc::NodeId;
use kura_engine::geom::{FixedRect, IPoint};
use kura_engine::ops::mask::shape::{FillRule, ShapeKind};
use kura_engine::paint::{Connectivity, FixedPointList};
use kura_engine::specta_types::JsonValue;
use serde::{Deserialize, Serialize};
use specta::Type;

use super::input_dto::{EditRectDto, EditWarpFilterDto};
use super::output_dto::{EditColorSpaceDto, EditProblemDto};

/// 選択範囲の末尾 `mask.refine` 設定（M21 段 4）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSelectionRefineDto {
    pub morph: i32,
    pub feather: f64,
    pub invert: bool,
}

impl From<SelectionRefineSummary> for EditSelectionRefineDto {
    fn from(r: SelectionRefineSummary) -> Self {
        Self {
            morph: r.morph,
            feather: r.feather,
            invert: r.invert,
        }
    }
}

/// 画面状態の選択範囲の要約（M21 段 4。タイルは `/edit/{session}/selection/{gen}/{level}/{tx}/{ty}` で取得する）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSelectionDto {
    pub active: bool,
    pub provisional: bool,
    #[serde(rename = "gen")]
    pub generation: u64,
    pub level: u8,
    pub full_width: u64,
    pub full_height: u64,
    pub width: u64,
    pub height: u64,
    pub tile: u32,
    pub bounds: Option<EditRectDto>,
    pub tiles: Vec<[u32; 2]>,
    pub empty: bool,
    pub refine: EditSelectionRefineDto,
    pub can_undo: bool,
    pub can_redo: bool,
    pub unified_can_undo: bool,
    pub unified_can_redo: bool,
}

impl From<SelectionSummary> for EditSelectionDto {
    fn from(s: SelectionSummary) -> Self {
        Self {
            active: s.active,
            provisional: s.provisional,
            generation: s.generation,
            level: s.level,
            full_width: s.full.0,
            full_height: s.full.1,
            width: s.canvas.0,
            height: s.canvas.1,
            tile: s.tile,
            bounds: s.bounds.map(|r| EditRectDto {
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
            }),
            tiles: s.tiles,
            empty: s.empty,
            refine: s.refine.into(),
            can_undo: s.can_undo,
            can_redo: s.can_redo,
            unified_can_undo: s.unified_can_undo,
            unified_can_redo: s.unified_can_redo,
        }
    }
}

pub(super) fn default_true() -> bool {
    true
}

/// 選択範囲の組み合わせモード（M21 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditSelectionCombineDto {
    #[default]
    Replace,
    Add,
    Subtract,
    Intersect,
}

impl From<EditSelectionCombineDto> for SelectionCombineMode {
    fn from(c: EditSelectionCombineDto) -> Self {
        match c {
            EditSelectionCombineDto::Replace => Self::Replace,
            EditSelectionCombineDto::Add => Self::Add,
            EditSelectionCombineDto::Subtract => Self::Subtract,
            EditSelectionCombineDto::Intersect => Self::Intersect,
        }
    }
}

/// 選択図形の種類（M21 段 4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditSelectionShapeKindDto {
    Empty,
    Rect,
    Ellipse,
    Path,
}

impl From<EditSelectionShapeKindDto> for ShapeKind {
    fn from(k: EditSelectionShapeKindDto) -> Self {
        match k {
            EditSelectionShapeKindDto::Empty => Self::Empty,
            EditSelectionShapeKindDto::Rect => Self::Rect,
            EditSelectionShapeKindDto::Ellipse => Self::Ellipse,
            EditSelectionShapeKindDto::Path => Self::Path,
        }
    }
}

/// パスの塗りつぶし規則（M21 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditSelectionFillRuleDto {
    #[default]
    Nonzero,
    Evenodd,
}

impl From<EditSelectionFillRuleDto> for FillRule {
    fn from(r: EditSelectionFillRuleDto) -> Self {
        match r {
            EditSelectionFillRuleDto::Nonzero => Self::Nonzero,
            EditSelectionFillRuleDto::Evenodd => Self::Evenodd,
        }
    }
}

/// 自動選択の連結種別（M21 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditSelectionConnectivityDto {
    #[default]
    Four,
    Eight,
}

impl From<EditSelectionConnectivityDto> for Connectivity {
    fn from(c: EditSelectionConnectivityDto) -> Self {
        match c {
            EditSelectionConnectivityDto::Four => Self::Four,
            EditSelectionConnectivityDto::Eight => Self::Eight,
        }
    }
}

/// `1/256 px` 単位の固定小数点矩形（M21 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub struct EditFixedRectDto {
    pub x: i64,
    pub y: i64,
    pub w: u64,
    pub h: u64,
}

/// 整数点（M21 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub struct EditPointDto {
    pub x: i64,
    pub y: i64,
}

/// 選択範囲への操作（`edit_selection_op`。M21 段 4。`EditSession` を一切変更しない）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum EditSelectionOpDto {
    Shape {
        kind: EditSelectionShapeKindDto,
        #[serde(default)]
        rect: EditFixedRectDto,
        /// 閉じたサブパス列（各点は `1/256 px` 単位の `[x, y]`）。
        #[serde(default)]
        path: Vec<Vec<[i64; 2]>>,
        #[serde(default)]
        fill_rule: EditSelectionFillRuleDto,
        #[serde(default = "default_true")]
        antialias: bool,
        #[serde(default)]
        combine: EditSelectionCombineDto,
        #[serde(default)]
        preview: bool,
    },
    Wand {
        at: EditPointDto,
        tolerance: u8,
        #[serde(default)]
        connectivity: EditSelectionConnectivityDto,
        #[serde(default = "default_true")]
        contiguous: bool,
        #[serde(default)]
        combine: EditSelectionCombineDto,
        #[serde(default)]
        preview: bool,
    },
    ColorRange {
        color: [u8; 3],
        tolerance: u8,
        softness: u8,
        #[serde(default)]
        combine: EditSelectionCombineDto,
        #[serde(default)]
        preview: bool,
    },
    Paint {
        #[specta(type = Vec<JsonValue>)]
        actions: Vec<serde_json::Value>,
    },
    Refine {
        morph: i32,
        feather: f64,
        invert: bool,
        #[serde(default)]
        preview: bool,
    },
    /// 選択範囲マスク自体の自由変形（`canvas: Keep, outside: Mask` で `Gray8` 維持。M24 段 4）。
    Transform {
        corners: [[f64; 2]; 4],
        #[serde(default)]
        #[specta(optional)]
        filter: EditWarpFilterDto,
        #[serde(default)]
        preview: bool,
    },
    /// 選択範囲マスク自体の制御格子ワープ（`canvas: Keep, outside: Mask` で `Gray8` 維持。M24 段 4）。
    Warp {
        cols: u8,
        rows: u8,
        points: Vec<[f64; 2]>,
        #[serde(default)]
        #[specta(optional)]
        filter: EditWarpFilterDto,
        #[serde(default)]
        preview: bool,
    },
    CommitPreview,
    CancelPreview,
    SelectAll,
    Invert,
    Clear,
    Undo,
    Redo,
    LoadFromNode {
        node: u32,
        #[serde(default)]
        combine: EditSelectionCombineDto,
    },
    View,
}

impl From<EditSelectionOpDto> for SelectionOp {
    fn from(op: EditSelectionOpDto) -> Self {
        match op {
            EditSelectionOpDto::Shape {
                kind,
                rect,
                path,
                fill_rule,
                antialias,
                combine,
                preview,
            } => Self::Shape {
                kind: kind.into(),
                rect: FixedRect {
                    x: rect.x,
                    y: rect.y,
                    w: rect.w,
                    h: rect.h,
                },
                path: path
                    .into_iter()
                    .map(|sub| {
                        FixedPointList(sub.into_iter().map(|[x, y]| IPoint { x, y }).collect())
                    })
                    .collect(),
                fill_rule: fill_rule.into(),
                antialias,
                combine: combine.into(),
                preview,
            },
            EditSelectionOpDto::Wand {
                at,
                tolerance,
                connectivity,
                contiguous,
                combine,
                preview,
            } => Self::Wand {
                at: IPoint { x: at.x, y: at.y },
                tolerance,
                connectivity: connectivity.into(),
                contiguous,
                combine: combine.into(),
                preview,
            },
            EditSelectionOpDto::ColorRange {
                color,
                tolerance,
                softness,
                combine,
                preview,
            } => Self::ColorRange {
                color,
                tolerance,
                softness,
                combine: combine.into(),
                preview,
            },
            EditSelectionOpDto::Paint { actions } => Self::Paint { actions },
            EditSelectionOpDto::Refine {
                morph,
                feather,
                invert,
                preview,
            } => Self::Refine {
                morph,
                feather,
                invert,
                preview,
            },
            EditSelectionOpDto::Transform {
                corners,
                filter,
                preview,
            } => Self::Transform {
                corners,
                filter: filter.into(),
                preview,
            },
            EditSelectionOpDto::Warp {
                cols,
                rows,
                points,
                filter,
                preview,
            } => Self::Warp {
                cols,
                rows,
                points,
                filter: filter.into(),
                preview,
            },
            EditSelectionOpDto::CommitPreview => Self::CommitPreview,
            EditSelectionOpDto::CancelPreview => Self::CancelPreview,
            EditSelectionOpDto::SelectAll => Self::SelectAll,
            EditSelectionOpDto::Invert => Self::Invert,
            EditSelectionOpDto::Clear => Self::Clear,
            EditSelectionOpDto::Undo => Self::Undo,
            EditSelectionOpDto::Redo => Self::Redo,
            EditSelectionOpDto::LoadFromNode { node, combine } => Self::LoadFromNode {
                node: NodeId(node),
                combine: combine.into(),
            },
            EditSelectionOpDto::View => Self::View,
        }
    }
}

/// `edit_selection_op` の結果（M21 段 4）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditSelectionResultDto {
    Shown { selection: Box<EditSelectionDto> },
    Superseded,
    Failed { problem: EditProblemDto },
}

impl From<SelectionOpOutcome> for EditSelectionResultDto {
    fn from(o: SelectionOpOutcome) -> Self {
        match o {
            SelectionOpOutcome::Shown(s) => Self::Shown {
                selection: Box::new((*s).into()),
            },
            SelectionOpOutcome::Superseded => Self::Superseded,
            SelectionOpOutcome::Failed(p) => Self::Failed { problem: p.into() },
        }
    }
}

/// 確定済みマスクブランチプレビューの情報（M21 段 4・段 6。タイルは `/edit/{session}/mask/{key}/{level}/{tx}/{ty}`）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditMaskViewDto {
    pub key: String,
    pub rev: u64,
    pub node: u32,
    pub level: u8,
    pub full_width: u64,
    pub full_height: u64,
    pub width: u64,
    pub height: u64,
    pub tile: u32,
    pub tiles: Vec<[u32; 2]>,
    pub empty: bool,
    pub ms: f64,
}

impl From<MaskViewInfo> for EditMaskViewDto {
    fn from(v: MaskViewInfo) -> Self {
        Self {
            key: v.key,
            rev: v.rev,
            node: v.node.0,
            level: v.level,
            full_width: v.full.0,
            full_height: v.full.1,
            width: v.canvas.0,
            height: v.canvas.1,
            tile: v.tile,
            tiles: v.tiles,
            empty: v.empty,
            ms: v.ms,
        }
    }
}

/// `edit_mask_view` の結果（M21 段 4・段 6）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditMaskViewResultDto {
    Shown { view: Box<EditMaskViewDto> },
    Superseded,
    Failed { problem: EditProblemDto },
}

impl From<MaskViewOutcome> for EditMaskViewResultDto {
    fn from(o: MaskViewOutcome) -> Self {
        match o {
            MaskViewOutcome::Shown(v) => Self::Shown {
                view: Box::new((*v).into()),
            },
            MaskViewOutcome::Superseded => Self::Superseded,
            MaskViewOutcome::Failed(p) => Self::Failed { problem: p.into() },
        }
    }
}

/// レイヤーサムネイルの情報（M22 段 2。タイルは `/edit/{session}/layer/{key}/{level}/{tx}/{ty}`）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditLayerThumbDto {
    pub key: String,
    pub rev: u64,
    pub node: u32,
    pub level: u8,
    pub full_width: u64,
    pub full_height: u64,
    pub width: u64,
    pub height: u64,
    pub tile: u32,
    pub tiles: Vec<[u32; 2]>,
    pub empty: bool,
    pub color_space: EditColorSpaceDto,
    pub ms: f64,
}

impl From<LayerThumbInfo> for EditLayerThumbDto {
    fn from(v: LayerThumbInfo) -> Self {
        Self {
            key: v.key,
            rev: v.rev,
            node: v.node.0,
            level: v.level,
            full_width: v.full.0,
            full_height: v.full.1,
            width: v.canvas.0,
            height: v.canvas.1,
            tile: v.tile,
            tiles: v.tiles,
            empty: v.empty,
            color_space: v.color_space.into(),
            ms: v.ms,
        }
    }
}

/// `edit_layer_thumb` の結果（M22 段 2）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditLayerThumbResultDto {
    Shown { thumb: Box<EditLayerThumbDto> },
    Superseded,
    Failed { problem: EditProblemDto },
}

impl From<LayerThumbOutcome> for EditLayerThumbResultDto {
    fn from(o: LayerThumbOutcome) -> Self {
        match o {
            LayerThumbOutcome::Shown(v) => Self::Shown {
                thumb: Box::new((*v).into()),
            },
            LayerThumbOutcome::Superseded => Self::Superseded,
            LayerThumbOutcome::Failed(p) => Self::Failed { problem: p.into() },
        }
    }
}
