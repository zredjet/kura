//! レイヤー文書構造・`ChainTarget` チェーン編集・画素描画ルーティング・結合／平坦化・レイヤーサムネイル配信
//! （M22 段 2。docs/editing.md §22.3・§17 E73、ADR-264）。

pub(super) mod merge;
pub(super) mod ops;
pub(super) mod thumb;

pub use kura_core::edit::layer_import as import;
pub use kura_core::edit::layer_tree as tree;

pub use kura_core::edit::layer_import::{
    LayerImportWarning, UnfoldedLayers, unfold_initial_layers,
};
pub use kura_core::edit::layer_tree::compute_ml_input_key;
pub use kura_edit_contract::{
    ChainTarget, LayerInterpolation, LayerKind, LayerMaskInit, LayerMode, LayerResizeSpec,
    LayerSummary, LayerTree, MAX_LAYER_DEPTH, PaintTarget,
};

pub(super) use thumb::PublishedLayerThumb;
pub use thumb::{
    LAYER_THUMB_LONG_EDGE, LayerThumbInfo, LayerThumbOutcome, PUBLISHED_LAYER_THUMB_LRU,
    PUBLISHED_LAYER_THUMB_MAX_BYTES, layer_thumb,
};
