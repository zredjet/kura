//! レイヤーの 1 Undo 単位編集操作・画素描画ルーティング・軸平行拡大縮小・通過グループ一括移動
//! （M22 段 2。docs/editing.md §22.3）。

mod attrs;
mod free_transform;
mod graph;
mod paint;
mod perspective_liquify;
mod structure;
mod transform;
mod vector_text;

pub(super) use graph::canvas_blank_spec;
#[allow(unused_imports)]
pub(super) use graph::commit_graph_replace;
#[allow(unused_imports)]
pub(super) use structure::add_image_layer_by_hash;

pub(in crate::edit::editor) use attrs::{
    add_layer_mask, remove_layer_mask, set_layer_blend, set_layer_meta, set_layer_visible,
};
pub(in crate::edit::editor) use free_transform::{set_layer_free_transform, set_layer_warp};
pub(in crate::edit::editor) use paint::{PaintExecMode, paint_target, splice_after_root_preamble};
pub(in crate::edit::editor) use perspective_liquify::{apply_perspective, liquify_target};
pub(in crate::edit::editor) use structure::{
    add_adjustment_layer, add_group_layer, add_image_layer, add_pixel_layer, duplicate_layer,
    group_layers, move_layer, remove_layer, set_layer_clipped, ungroup_layer,
    wrap_masked_layer_for_effects,
};
pub(in crate::edit::editor) use transform::set_layer_transform;
pub(in crate::edit::editor) use vector_text::{
    add_shape_layer, add_text_layer, compensate_effects_edit, convert_shape_to_path,
    remove_layer_effects, set_layer_effects, update_shape_layer, update_text_layer,
};
