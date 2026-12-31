//! 画像・音声エディタ編集ステップ DTO（`EditPaintTargetDto`・`EditStepDto` と `Step` への変換）。

use kura_core::edit::editor::{PaintTarget, Step};
use kura_engine::doc::NodeId;
use kura_engine::geom::IPoint;
use kura_engine::session::{CommitMode, Edit};
use kura_engine::specta_types::JsonValue;
use serde::{Deserialize, Serialize};
use specta::Type;

use super::input_dto::{
    EditChainTargetDto, EditHandleDto, EditHandleModeDto, EditLayerMaskInitDto, EditLayerModeDto,
    EditLayerResizeSpecDto, EditLiquifyEdgeDto, EditMaskFillBlendDto, EditOutsideFillDto,
    EditPerspectiveModeDto, EditRotateCanvasDto, EditTransformCanvasDto, EditWarpFilterDto,
    default_handle_step, default_transform_canvas_keep, default_unit_quad,
};
use super::selection_dto::{EditPointDto, default_true};
use crate::error::{AppError, AppErrorCode};

/// 描画・修正の書き込み先（`EditStepDto::Paint` / `EditStepDto::PaintStream`。M23 段 4）。
/// 内部タグ付きの単位変種でも未知項目を拒否できるよう `{}` 形にする。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditPaintTargetDto {
    /// メインチェーン末尾互換（従来の `targetLayer` 省略相当）。
    BackboneTail {},
    /// 背景（`ParsedTree.root_paint_node`）への非破壊描画・修正。
    Background {},
    /// 指定した画素・画像レイヤーの代表ノード ID。
    Layer { node: u32 },
}

impl Default for EditPaintTargetDto {
    fn default() -> Self {
        Self::BackboneTail {}
    }
}

impl From<EditPaintTargetDto> for PaintTarget {
    fn from(t: EditPaintTargetDto) -> Self {
        match t {
            EditPaintTargetDto::BackboneTail {} => Self::BackboneTail,
            EditPaintTargetDto::Background {} => Self::Background,
            EditPaintTargetDto::Layer { node } => Self::Layer(NodeId(node)),
        }
    }
}

/// 編集操作 1 つ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum EditStepDto {
    /// 確定する（`merge` は同じ引数を続けて変える編集操作を 1 操作にまとめる：キーボードの矢印・数値の入力）。
    Commit {
        edit: Edit,
        mode: CommitMode,
    },
    /// 仮の値（スライダー・ドラッグの途中。履歴に入らない）。
    Preview {
        edit: Edit,
    },
    /// 仮の値を確定する（ドラッグを離したら `step`）。
    CommitPreview {
        mode: CommitMode,
    },
    /// 仮の値を捨てる。
    CancelPreview,
    Undo,
    Redo,
    /// まとめている途中の編集操作を閉じる（blur・Enter）。
    Seal,
    /// 描画・修正の動作（`paint.actions` の要素）を 1 操作で確定適用する：
    /// `target` でメインチェーン末尾・背景・指定レイヤー（画素・画像）を選べる（M23 段 4）。
    /// 旧 `targetLayer` も後方互換で受け付けるが、`target` との同時指定は拒否する。
    Paint {
        #[specta(type = Vec<JsonValue>)]
        actions: Vec<serde_json::Value>,
        #[serde(default)]
        #[specta(optional)]
        target_layer: Option<u32>,
        #[serde(default)]
        #[specta(optional)]
        target: Option<EditPaintTargetDto>,
    },
    /// 描画・修正の動作を `EditSession::preview_continue_if` で現在の仮の値へ積み重ねる（M23 段 4）。
    /// ポインタ離上時は `CommitPreview { mode: "step" }` で 1 操作確定、中止時は `CancelPreview` で 0 汚染破棄する。
    PaintStream {
        #[specta(type = Vec<JsonValue>)]
        actions: Vec<serde_json::Value>,
        #[serde(default)]
        #[specta(optional)]
        target: EditPaintTargetDto,
    },
    /// 音声のハンドル（表示している出力のフレーム）を、ノード `node` の引数にする（なければ末尾に足す）。Rust が下流の時間の
    /// コピーを逆にたどってノードの座標にする。外したノードは有効に戻す。コピーできなければ拒否する。
    Handle {
        handle: EditHandleDto,
        node: Option<u32>,
        mode: EditHandleModeDto,
    },
    /// EQ マッチの結果を既存 `audio.eq` ノードへ 1 Undo 単位で適用する（無効化されていた場合は同時に有効化。M34a）。
    ApplyEqMatch {
        node: u32,
        #[specta(type = JsonValue)]
        bands: serde_json::Value,
    },
    /// レベル・ホワイトバランスの［自動］（M19 段 5）：対象ノードの入力 0 を等倍で解析して通常の `SetParams` として書く。
    AutoAdjust {
        node: u32,
    },
    /// ホワイトバランス［グレー点スポイト］（M19 段 7）：対象ノードの入力 0 の 1 画素を等倍で取得し、
    /// 中立グレーにする `(temperature, tint)` を線形光逆算して 1 操作で書く。
    WhiteBalancePick {
        node: u32,
        frame: u32,
        x: i64,
        y: i64,
        #[serde(default)]
        in_node_space: bool,
    },
    /// プリセット（M14 レシピ）を指定位置 `at`（`0..=nodes.len()`）へ 1 操作で挿入する（M19 段 7）。
    ApplyPreset {
        recipe_id: i64,
        at: u32,
    },
    /// 選択範囲へマスク付き調整・効果ダイヤモンドを `Edit::InsertSubgraph` 1 操作で適用する（M21 段 4）。
    ApplySelectionAdjust {
        op: String,
        v: u16,
        #[specta(type = JsonValue)]
        params: serde_json::Value,
        #[serde(default)]
        at: Option<u32>,
    },
    /// 選択範囲を塗る（末尾 `mask.refine` ＋ `mask.fill` を 1 操作で挿入。M21 段 4）。
    ApplySelectionFill {
        color: [u8; 4],
        opacity: f64,
        #[serde(default)]
        blend: EditMaskFillBlendDto,
        #[serde(default)]
        at: Option<u32>,
    },
    /// 選択範囲を消す（末尾 `mask.refine` ＋ `mask.erase` を 1 操作で挿入。M21 段 4）。
    ApplySelectionErase {
        opacity: f64,
        #[serde(default)]
        at: Option<u32>,
    },
    /// 選択範囲で切り抜く（単一整数矩形は `image.crop` 1 ノード、それ以外は反転 `mask.erase` ＋ `image.crop` 1 操作。M21 段 4）。
    ApplySelectionCrop,
    /// 確定済みマスク付き操作（`layer.blend` / `mask.fill` / `mask.erase`）のマスクブランチへブラシを加筆する（M21 段 4・段 6）。
    PaintNodeMask {
        node: u32,
        #[specta(type = Vec<JsonValue>)]
        actions: Vec<serde_json::Value>,
    },
    /// マスク付き調整ダイヤモンド（`layer.blend`）のマスクを外し、調整ノードをメインチェーンへ昇格する（M21 段 4・段 6）。
    RemoveNodeMask {
        node: u32,
    },
    /// 選択範囲と文書の統合取り消し（M21 段 4）。
    UnifiedUndo,
    /// 選択範囲と文書の統合やり直し（M21 段 4）。
    UnifiedRedo,
    /// 画素レイヤーを追加する（M22 段 2）。
    AddPixelLayer {
        #[serde(default)]
        #[specta(optional)]
        target: EditChainTargetDto,
        #[serde(default)]
        #[specta(optional)]
        at: Option<u32>,
        #[serde(default)]
        #[specta(optional)]
        name: Option<String>,
    },
    /// ライブラリのアイテムから画像レイヤーを追加する（M22 段 2）。
    AddImageLayer {
        item_id: i64,
        #[serde(default)]
        #[specta(optional)]
        target: EditChainTargetDto,
        #[serde(default)]
        #[specta(optional)]
        at: Option<u32>,
        #[serde(default)]
        #[specta(optional)]
        name: Option<String>,
        #[serde(default)]
        #[specta(optional)]
        offset: Option<EditPointDto>,
    },
    /// 調整・効果レイヤーを追加する（任意で現在の選択範囲をマスクとして添付。M22 段 2）。
    AddAdjustmentLayer {
        op: String,
        v: u16,
        #[specta(type = JsonValue)]
        params: serde_json::Value,
        #[serde(default)]
        #[specta(optional)]
        target: EditChainTargetDto,
        #[serde(default)]
        #[specta(optional)]
        at: Option<u32>,
        #[serde(default)]
        #[specta(optional)]
        name: Option<String>,
        #[serde(default)]
        #[specta(optional)]
        attach_selection: bool,
    },
    /// グループレイヤー（通過または分離）を追加する（M22 段 2）。
    AddGroupLayer {
        #[serde(default)]
        #[specta(optional)]
        target: EditChainTargetDto,
        #[serde(default)]
        #[specta(optional)]
        at: Option<u32>,
        #[serde(default = "default_true")]
        #[specta(optional)]
        pass_through: bool,
        #[serde(default)]
        #[specta(optional)]
        name: Option<String>,
    },
    /// 指定レイヤー（グループ・クリップ基底なら子孫ごと）を 1 操作で削除する（M22 段 2）。
    RemoveLayer {
        layer: u32,
    },
    /// 指定レイヤーを直上へ 1 操作で複製する（M22 段 2）。
    DuplicateLayer {
        layer: u32,
    },
    /// 指定レイヤーを別位置・別階層へ 1 操作で移動する（M22 段 2）。
    MoveLayer {
        layer: u32,
        target: EditChainTargetDto,
        at: u32,
    },
    /// 同一チェーン上の選択レイヤー群を 1 操作でグループ化する（M22 段 2）。
    GroupLayers {
        layers: Vec<u32>,
        #[serde(default = "default_true")]
        #[specta(optional)]
        pass_through: bool,
        #[serde(default)]
        #[specta(optional)]
        name: Option<String>,
    },
    /// 指定グループを 1 操作で解除し、子レイヤーを親チェーンへ展開する（M22 段 2）。
    UngroupLayer {
        layer: u32,
    },
    /// 指定レイヤーのクリッピング ON/OFF を 1 操作で切り替える（M22 段 2）。
    SetLayerClipped {
        layer: u32,
        clipped: bool,
    },
    /// 指定レイヤーの名前・ロックを変更する（0 タイル再描画。M22 段 2）。
    SetLayerMeta {
        layer: u32,
        #[serde(default)]
        #[specta(optional)]
        name: Option<String>,
        #[serde(default)]
        #[specta(optional)]
        clear_name: bool,
        #[serde(default)]
        #[specta(optional)]
        locked: Option<bool>,
    },
    /// 指定レイヤーの表示／非表示を切り替える（M22 段 2）。
    SetLayerVisible {
        layer: u32,
        visible: bool,
    },
    /// 指定レイヤーの合成モード（通過⇔分離 1 操作変換含む）・不透明度を変更する（M22 段 2）。
    SetLayerBlend {
        layer: u32,
        #[serde(default)]
        #[specta(optional)]
        mode: Option<EditLayerModeDto>,
        #[serde(default)]
        #[specta(optional)]
        opacity: Option<f64>,
        #[serde(default = "default_handle_step")]
        #[specta(optional)]
        commit_mode: EditHandleModeDto,
    },
    /// 指定レイヤーへレイヤーマスク（全白／全黒／現在の選択範囲）を追加する（M22 段 2）。
    AddLayerMask {
        layer: u32,
        init: EditLayerMaskInitDto,
    },
    /// 指定レイヤーからレイヤーマスクだけを外す（M22 段 2）。
    RemoveLayerMask {
        layer: u32,
    },
    /// 指定レイヤーの位置・軸平行拡大縮小・通過グループ一括移動を更新する（M22 段 2）。
    SetLayerTransform {
        layer: u32,
        #[serde(default)]
        #[specta(optional)]
        offset: Option<EditPointDto>,
        #[serde(default)]
        #[specta(optional)]
        delta: Option<EditPointDto>,
        #[serde(default)]
        #[specta(optional)]
        resize: Option<EditLayerResizeSpecDto>,
        #[serde(default = "default_handle_step")]
        #[specta(optional)]
        commit_mode: EditHandleModeDto,
    },
    /// 指定レイヤーを直下のレイヤーまたは背景と 1 操作で結合する（M22 段 2）。
    MergeDown {
        layer: u32,
    },
    /// 同一チェーン上の 2 つ以上の選択レイヤーを 1 枚の画素レイヤーへ 1 操作で結合する（M22 段 2）。
    MergeLayers {
        layers: Vec<u32>,
    },
    /// 画像全体を 1 枚に統合（平坦化）する（1 Undo 単位。M22 段 2）。
    FlattenLayers,
    /// 対象（平坦メインチェーン・背景・画素／画像／分離グループ）へ自由変形（`image.transform` v1）を適用・再編集する（M24 段 4）。
    SetLayerFreeTransform {
        #[serde(default)]
        #[specta(optional)]
        target: EditPaintTargetDto,
        corners: [[f64; 2]; 4],
        #[serde(default)]
        #[specta(optional)]
        canvas: EditTransformCanvasDto,
        #[serde(default)]
        #[specta(optional)]
        outside: EditOutsideFillDto,
        #[serde(default)]
        #[specta(optional)]
        filter: EditWarpFilterDto,
        #[serde(default = "default_handle_step")]
        #[specta(optional)]
        commit_mode: EditHandleModeDto,
    },
    /// 対象（平坦メインチェーン・背景・画素／画像／分離グループ）へ制御格子ワープ（`image.warp` v1）を適用・再編集する（M24 段 4）。
    SetLayerWarp {
        #[serde(default)]
        #[specta(optional)]
        target: EditPaintTargetDto,
        cols: u8,
        rows: u8,
        points: Vec<[f64; 2]>,
        #[serde(default = "default_transform_canvas_keep")]
        #[specta(optional)]
        canvas: EditTransformCanvasDto,
        #[serde(default)]
        #[specta(optional)]
        outside: EditOutsideFillDto,
        #[serde(default)]
        #[specta(optional)]
        filter: EditWarpFilterDto,
        #[serde(default = "default_handle_step")]
        #[specta(optional)]
        commit_mode: EditHandleModeDto,
    },
    /// メインチェーン末尾（または指定 `image.perspective` ノード）へ遠近の補正（`image.perspective` v1）を適用・再編集する（M24 段 4）。
    ApplyPerspective {
        #[serde(default)]
        #[specta(optional)]
        mode: EditPerspectiveModeDto,
        #[serde(default)]
        #[specta(optional)]
        vertical: f64,
        #[serde(default)]
        #[specta(optional)]
        horizontal: f64,
        #[serde(default)]
        #[specta(optional)]
        aspect: f64,
        #[serde(default = "default_unit_quad")]
        #[specta(optional)]
        quad: [[f64; 2]; 4],
        #[serde(default)]
        #[specta(optional)]
        canvas: EditRotateCanvasDto,
        #[serde(default)]
        #[specta(optional)]
        filter: EditWarpFilterDto,
        #[serde(default)]
        #[specta(optional)]
        node: Option<u32>,
        #[serde(default = "default_handle_step")]
        #[specta(optional)]
        commit_mode: EditHandleModeDto,
    },
    /// 対象（平坦メインチェーン・背景・画素／画像／分離グループ）へゆがみ（`image.liquify` v1）をストリーミング追記・確定する（M24 段 4）。
    LiquifyStream {
        #[serde(default)]
        #[specta(optional)]
        target: EditPaintTargetDto,
        #[specta(type = Vec<JsonValue>)]
        strokes: Vec<serde_json::Value>,
        #[serde(default)]
        #[specta(optional)]
        filter: EditWarpFilterDto,
        #[serde(default)]
        #[specta(optional)]
        edge: EditLiquifyEdgeDto,
        #[serde(default = "default_true")]
        #[specta(optional)]
        stream: bool,
    },
    /// 確定済みマスク付き操作・レイヤーマスクブランチ末尾を自由変形する（`canvas: Keep, outside: Mask`、`Gray8` 維持。M24 段 4）。
    TransformNodeMask {
        node: u32,
        corners: [[f64; 2]; 4],
        #[serde(default)]
        #[specta(optional)]
        filter: EditWarpFilterDto,
        #[serde(default = "default_handle_step")]
        #[specta(optional)]
        commit_mode: EditHandleModeDto,
    },
    /// 確定済みマスク付き操作・レイヤーマスクブランチ末尾をワープする（`canvas: Keep, outside: Mask`、`Gray8` 維持。M24 段 4）。
    WarpNodeMask {
        node: u32,
        cols: u8,
        rows: u8,
        points: Vec<[f64; 2]>,
        #[serde(default)]
        #[specta(optional)]
        filter: EditWarpFilterDto,
        #[serde(default = "default_handle_step")]
        #[specta(optional)]
        commit_mode: EditHandleModeDto,
    },
    /// 選択範囲内の画素を切り出して自由変形する（外殻 `mix` 包摂の 1 単位ダイヤモンド DAG。M24 段 4）。
    TransformSelectedPixels {
        #[serde(default)]
        #[specta(optional)]
        target: EditPaintTargetDto,
        corners: [[f64; 2]; 4],
        #[serde(default)]
        #[specta(optional)]
        filter: EditWarpFilterDto,
        #[serde(default = "default_handle_step")]
        #[specta(optional)]
        commit_mode: EditHandleModeDto,
    },
    /// 文字レイヤー（`text.render` v1＋`layer.blend` v2、`InputRole::Fixed` フォント）を追加する（M25 段 4）。
    AddTextLayer {
        font_item_id: i64,
        #[serde(default)]
        #[specta(optional)]
        fallback_font_item_ids: Vec<i64>,
        #[specta(type = JsonValue)]
        params: serde_json::Value,
        #[serde(default)]
        #[specta(optional)]
        anchor: EditPointDto,
        #[serde(default)]
        #[specta(optional)]
        target: EditChainTargetDto,
        #[serde(default)]
        #[specta(optional)]
        at: Option<u32>,
        #[serde(default)]
        #[specta(optional)]
        name: Option<String>,
    },
    /// 文字レイヤーの内容・書式・フォントを非破壊更新する（0 ドリフト原子補償。M25 段 4）。
    UpdateTextLayer {
        layer: u32,
        #[specta(type = JsonValue)]
        params: serde_json::Value,
        #[serde(default)]
        #[specta(optional)]
        font_item_ids: Option<Vec<i64>>,
        #[serde(default = "default_handle_step")]
        #[specta(optional)]
        commit_mode: EditHandleModeDto,
    },
    /// 図形レイヤー（`shape.render` v1＋`layer.blend` v2）を追加する（M25 段 4）。
    AddShapeLayer {
        #[specta(type = JsonValue)]
        params: serde_json::Value,
        #[serde(default)]
        #[specta(optional)]
        anchor: EditPointDto,
        #[serde(default)]
        #[specta(optional)]
        target: EditChainTargetDto,
        #[serde(default)]
        #[specta(optional)]
        at: Option<u32>,
        #[serde(default)]
        #[specta(optional)]
        name: Option<String>,
    },
    /// 図形レイヤーの形状・塗り・線を非破壊更新する（0 ドリフト原子補償＋任意アンカー移動差分。M25 段 4・段 6）。
    UpdateShapeLayer {
        layer: u32,
        #[specta(type = JsonValue)]
        params: serde_json::Value,
        #[serde(default)]
        #[specta(optional)]
        anchor_delta: Option<EditPointDto>,
        #[serde(default = "default_handle_step")]
        #[specta(optional)]
        commit_mode: EditHandleModeDto,
    },
    /// 図形レイヤーの基本図形を等価な 3 次ベジェパスへ 1 Undo 単位で変換する（M25 段 4）。
    ConvertShapeToPath {
        layer: u32,
    },
    /// レイヤー効果（`layer.effects` v1）を追加・更新する（`effects_pad` 差分を 1 手原子補償。M25 段 4）。
    SetLayerEffects {
        layer: u32,
        #[specta(type = JsonValue)]
        params: serde_json::Value,
        #[serde(default = "default_handle_step")]
        #[specta(optional)]
        commit_mode: EditHandleModeDto,
    },
    /// レイヤー効果（`layer.effects` v1）を外し `blend.offset` を 1 操作で復元する（M25 段 4）。
    RemoveLayerEffects {
        layer: u32,
    },
    /// マスク付きレイヤーを 1 操作で分離グループへ包み、既存 `layer.effects`・合成モード・不透明度・可視状態を外殻へ移す（M27-2）。
    WrapMaskedLayerForEffects {
        layer: u32,
    },
}

impl TryFrom<EditStepDto> for Step {
    type Error = AppError;

    fn try_from(s: EditStepDto) -> Result<Self, AppError> {
        let step = match s {
            EditStepDto::Commit { edit, mode } => Self::Commit { edit, mode },
            EditStepDto::Preview { edit } => Self::Preview { edit },
            EditStepDto::CommitPreview { mode } => Self::CommitPreview { mode },
            EditStepDto::CancelPreview => Self::CancelPreview,
            EditStepDto::Undo => Self::Undo,
            EditStepDto::Redo => Self::Redo,
            EditStepDto::Seal => Self::Seal,
            EditStepDto::Paint {
                actions,
                target_layer,
                target,
            } => {
                let resolved = match (target, target_layer) {
                    (Some(_), Some(_)) => {
                        return Err(AppError::new(
                            AppErrorCode::Invalid,
                            "target と targetLayer は同時に指定できません",
                        ));
                    }
                    (Some(t), None) => t.into(),
                    (None, Some(node)) => PaintTarget::Layer(NodeId(node)),
                    (None, None) => PaintTarget::BackboneTail,
                };
                Self::Paint {
                    actions,
                    target: resolved,
                }
            }
            EditStepDto::PaintStream { actions, target } => Self::PaintStream {
                actions,
                target: target.into(),
            },
            EditStepDto::Handle { handle, node, mode } => Self::Handle {
                handle: handle.into(),
                node: node.map(NodeId),
                mode: mode.into(),
            },
            EditStepDto::ApplyEqMatch { node, bands } => Self::ApplyEqMatch {
                node: NodeId(node),
                bands,
            },
            EditStepDto::AutoAdjust { node } => Self::AutoAdjust { node: NodeId(node) },
            EditStepDto::WhiteBalancePick {
                node,
                frame,
                x,
                y,
                in_node_space,
            } => Self::WhiteBalancePick {
                node: NodeId(node),
                frame,
                x,
                y,
                in_node_space,
            },
            EditStepDto::ApplyPreset { recipe_id, at } => Self::ApplyPreset {
                recipe_id,
                at: usize::try_from(at).unwrap_or(usize::MAX),
            },
            EditStepDto::ApplySelectionAdjust { op, v, params, at } => Self::ApplySelectionAdjust {
                op,
                v,
                params,
                at: at.map(|i| usize::try_from(i).unwrap_or(usize::MAX)),
            },
            EditStepDto::ApplySelectionFill {
                color,
                opacity,
                blend,
                at,
            } => Self::ApplySelectionFill {
                color,
                opacity,
                blend: blend.into(),
                at: at.map(|i| usize::try_from(i).unwrap_or(usize::MAX)),
            },
            EditStepDto::ApplySelectionErase { opacity, at } => Self::ApplySelectionErase {
                opacity,
                at: at.map(|i| usize::try_from(i).unwrap_or(usize::MAX)),
            },
            EditStepDto::ApplySelectionCrop => Self::ApplySelectionCrop,
            EditStepDto::PaintNodeMask { node, actions } => Self::PaintNodeMask {
                node: NodeId(node),
                actions,
            },
            EditStepDto::RemoveNodeMask { node } => Self::RemoveNodeMask { node: NodeId(node) },
            EditStepDto::UnifiedUndo => Self::UnifiedUndo,
            EditStepDto::UnifiedRedo => Self::UnifiedRedo,
            EditStepDto::AddPixelLayer { target, at, name } => Self::AddPixelLayer {
                target: target.into(),
                at: at.map(|i| usize::try_from(i).unwrap_or(usize::MAX)),
                name,
            },
            EditStepDto::AddImageLayer {
                item_id,
                target,
                at,
                name,
                offset,
            } => Self::AddImageLayer {
                item_id,
                target: target.into(),
                at: at.map(|i| usize::try_from(i).unwrap_or(usize::MAX)),
                name,
                offset: offset.map(|p| IPoint { x: p.x, y: p.y }),
            },
            EditStepDto::AddAdjustmentLayer {
                op,
                v,
                params,
                target,
                at,
                name,
                attach_selection,
            } => Self::AddAdjustmentLayer {
                op,
                v,
                params,
                target: target.into(),
                at: at.map(|i| usize::try_from(i).unwrap_or(usize::MAX)),
                name,
                attach_selection,
            },
            EditStepDto::AddGroupLayer {
                target,
                at,
                pass_through,
                name,
            } => Self::AddGroupLayer {
                target: target.into(),
                at: at.map(|i| usize::try_from(i).unwrap_or(usize::MAX)),
                pass_through,
                name,
            },
            EditStepDto::RemoveLayer { layer } => Self::RemoveLayer {
                layer: NodeId(layer),
            },
            EditStepDto::DuplicateLayer { layer } => Self::DuplicateLayer {
                layer: NodeId(layer),
            },
            EditStepDto::MoveLayer { layer, target, at } => Self::MoveLayer {
                layer: NodeId(layer),
                target: target.into(),
                at: usize::try_from(at).unwrap_or(usize::MAX),
            },
            EditStepDto::GroupLayers {
                layers,
                pass_through,
                name,
            } => Self::GroupLayers {
                layers: layers.into_iter().map(NodeId).collect(),
                pass_through,
                name,
            },
            EditStepDto::UngroupLayer { layer } => Self::UngroupLayer {
                layer: NodeId(layer),
            },
            EditStepDto::SetLayerClipped { layer, clipped } => Self::SetLayerClipped {
                layer: NodeId(layer),
                clipped,
            },
            EditStepDto::SetLayerMeta {
                layer,
                name,
                clear_name,
                locked,
            } => Self::SetLayerMeta {
                layer: NodeId(layer),
                name: if clear_name {
                    Some(None)
                } else {
                    name.map(Some)
                },
                locked,
            },
            EditStepDto::SetLayerVisible { layer, visible } => Self::SetLayerVisible {
                layer: NodeId(layer),
                visible,
            },
            EditStepDto::SetLayerBlend {
                layer,
                mode,
                opacity,
                commit_mode,
            } => Self::SetLayerBlend {
                layer: NodeId(layer),
                mode: mode.map(Into::into),
                opacity,
                commit_mode: commit_mode.into(),
            },
            EditStepDto::AddLayerMask { layer, init } => Self::AddLayerMask {
                layer: NodeId(layer),
                init: init.into(),
            },
            EditStepDto::RemoveLayerMask { layer } => Self::RemoveLayerMask {
                layer: NodeId(layer),
            },
            EditStepDto::SetLayerTransform {
                layer,
                offset,
                delta,
                resize,
                commit_mode,
            } => Self::SetLayerTransform {
                layer: NodeId(layer),
                offset: offset.map(|p| IPoint { x: p.x, y: p.y }),
                delta: delta.map(|p| IPoint { x: p.x, y: p.y }),
                resize: resize.map(Into::into),
                commit_mode: commit_mode.into(),
            },
            EditStepDto::MergeDown { layer } => Self::MergeDown {
                layer: NodeId(layer),
            },
            EditStepDto::MergeLayers { layers } => Self::MergeLayers {
                layers: layers.into_iter().map(NodeId).collect(),
            },
            EditStepDto::FlattenLayers => Self::FlattenLayers,
            EditStepDto::SetLayerFreeTransform {
                target,
                corners,
                canvas,
                outside,
                filter,
                commit_mode,
            } => Self::SetLayerFreeTransform {
                target: target.into(),
                corners,
                canvas: canvas.into(),
                outside: outside.into(),
                filter: filter.into(),
                commit_mode: commit_mode.into(),
            },
            EditStepDto::SetLayerWarp {
                target,
                cols,
                rows,
                points,
                canvas,
                outside,
                filter,
                commit_mode,
            } => Self::SetLayerWarp {
                target: target.into(),
                cols,
                rows,
                points,
                canvas: canvas.into(),
                outside: outside.into(),
                filter: filter.into(),
                commit_mode: commit_mode.into(),
            },
            EditStepDto::ApplyPerspective {
                mode,
                vertical,
                horizontal,
                aspect,
                quad,
                canvas,
                filter,
                node,
                commit_mode,
            } => Self::ApplyPerspective {
                mode: mode.into(),
                vertical,
                horizontal,
                aspect,
                quad,
                canvas: canvas.into(),
                filter: filter.into(),
                node: node.map(NodeId),
                commit_mode: commit_mode.into(),
            },
            EditStepDto::LiquifyStream {
                target,
                strokes,
                filter,
                edge,
                stream,
            } => Self::LiquifyStream {
                target: target.into(),
                strokes,
                filter: filter.into(),
                edge: edge.into(),
                stream,
            },
            EditStepDto::TransformNodeMask {
                node,
                corners,
                filter,
                commit_mode,
            } => Self::TransformNodeMask {
                node: NodeId(node),
                corners,
                filter: filter.into(),
                commit_mode: commit_mode.into(),
            },
            EditStepDto::WarpNodeMask {
                node,
                cols,
                rows,
                points,
                filter,
                commit_mode,
            } => Self::WarpNodeMask {
                node: NodeId(node),
                cols,
                rows,
                points,
                filter: filter.into(),
                commit_mode: commit_mode.into(),
            },
            EditStepDto::TransformSelectedPixels {
                target,
                corners,
                filter,
                commit_mode,
            } => Self::TransformSelectedPixels {
                target: target.into(),
                corners,
                filter: filter.into(),
                commit_mode: commit_mode.into(),
            },
            EditStepDto::AddTextLayer {
                font_item_id,
                fallback_font_item_ids,
                params,
                anchor,
                target,
                at,
                name,
            } => Self::AddTextLayer {
                font_item_id,
                fallback_font_item_ids,
                params,
                anchor: IPoint {
                    x: anchor.x,
                    y: anchor.y,
                },
                target: target.into(),
                at: at.map(|n| n as usize),
                name,
            },
            EditStepDto::UpdateTextLayer {
                layer,
                params,
                font_item_ids,
                commit_mode,
            } => Self::UpdateTextLayer {
                layer: NodeId(layer),
                params,
                font_item_ids,
                commit_mode: commit_mode.into(),
            },
            EditStepDto::AddShapeLayer {
                params,
                anchor,
                target,
                at,
                name,
            } => Self::AddShapeLayer {
                params,
                anchor: IPoint {
                    x: anchor.x,
                    y: anchor.y,
                },
                target: target.into(),
                at: at.map(|n| n as usize),
                name,
            },
            EditStepDto::UpdateShapeLayer {
                layer,
                params,
                anchor_delta,
                commit_mode,
            } => Self::UpdateShapeLayer {
                layer: NodeId(layer),
                params,
                anchor_delta: anchor_delta.map(|p| kura_engine::geom::IPoint { x: p.x, y: p.y }),
                commit_mode: commit_mode.into(),
            },
            EditStepDto::ConvertShapeToPath { layer } => Self::ConvertShapeToPath {
                layer: NodeId(layer),
            },
            EditStepDto::SetLayerEffects {
                layer,
                params,
                commit_mode,
            } => Self::SetLayerEffects {
                layer: NodeId(layer),
                params,
                commit_mode: commit_mode.into(),
            },
            EditStepDto::RemoveLayerEffects { layer } => Self::RemoveLayerEffects {
                layer: NodeId(layer),
            },
            EditStepDto::WrapMaskedLayerForEffects { layer } => Self::WrapMaskedLayerForEffects {
                layer: NodeId(layer),
            },
        };
        Ok(step)
    }
}
