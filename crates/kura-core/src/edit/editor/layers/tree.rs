//! 文書グラフからの [`LayerTree`] 解析・[`ChainTarget`] 解決・単位所有ノード抽出（M22 段 2。docs/editing.md §22.3）。

use std::collections::{BTreeMap, BTreeSet};

use kura_engine::doc::{
    DecodeOptions, Graph, InputId, InputRole, LayerRole, Node, NodeId, OutputId, PortRef,
};
use kura_engine::geom::IPoint;
use kura_engine::imaging::warp::TransformCanvas;
use kura_engine::mapping::SpaceMap;
use kura_engine::ops::image::resize::{ResizeFilter, ResizeParams};
use kura_engine::ops::image::transform::TransformParams;
use kura_engine::ops::image::warp::WarpParams;
use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
use kura_engine::ops::layer::effects::{LayerEffectsParams, effects_pad};
use kura_engine::ops::shape::render::{ShapeRenderParams, shape_bounds};
use kura_engine::ops::text::render::{TextRenderParams, text_layout_metrics};
use kura_engine::render::cache::{Fingerprint, FingerprintedInput};
use kura_engine::session::Snapshot;
use kura_engine::shape::Dim;
use kura_engine::value::{FontData, PixelFormat, Value};
use kura_engine::{Digest, Limits, Plan, Shape};

use super::{ChainTarget, LayerInterpolation, LayerKind, LayerMode, LayerSummary, LayerTree};
use crate::edit::editor::EditorError;
use crate::edit::editor::view::shape_size;

/// チェーンの出口の接続先（親出力または親合流ノードの入力ポート）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChainExit {
    Output(OutputId),
    NodeInput { node: NodeId, port: usize },
}

/// 解析済みレイヤー 1 件の内部表現（書き換え・PSD 書き出しに必要なノード参照すべてを保持）。
#[derive(Debug, Clone)]
pub(in crate::edit) struct ParsedLayer {
    pub(in crate::edit) id: NodeId,
    pub(in crate::edit) kind: LayerKind,
    pub(in crate::edit) parent: Option<NodeId>,
    pub(in crate::edit) chain: ChainTarget,
    pub(super) index_in_chain: usize,
    pub(in crate::edit) prev: PortRef,
    pub(in crate::edit) clipped: bool,
    pub(in crate::edit) clipped_base: bool,
    pub(super) depth: u8,
    pub(in crate::edit) name: Option<String>,
    pub(in crate::edit) locked: bool,
    pub(in crate::edit) visible: bool,
    pub(in crate::edit) mode: LayerMode,
    pub(in crate::edit) opacity: f64,
    pub(in crate::edit) offset: IPoint,
    /// `offset` を持つノード（通常は `id`、クリッピング基底では内側の配置 `L0_place`）。
    pub(super) offset_node: NodeId,
    /// クリッピング基底時の疎キャンバス `B0`（`image.blank`）と配置合流 `L0_place`。
    #[allow(dead_code)]
    pub(super) clip_blank: Option<NodeId>,
    pub(super) clip_place: Option<NodeId>,
    /// 画素／画像／文字／図形／分離グループのブランチ出力ポート（`layer.effects` があればその出力）と、それを受ける `(ノード, ポート添字)`。
    pub(in crate::edit) branch_tail: Option<PortRef>,
    pub(in crate::edit) branch_consumer: Option<(NodeId, usize)>,
    /// レイヤー本体（`layer.effects` より上流）のブランチ出力ポートと接続先。
    /// 変形・拡大縮小・描画・ゆがみは常にここへ挿入し、`layer.effects` の上流に保つ（M25 段 4）。
    pub(in crate::edit) content_tail: Option<PortRef>,
    pub(in crate::edit) content_consumer: Option<(NodeId, usize)>,
    /// 分離グループの底にある `image.blank` ノード ID。
    pub(super) group_blank: Option<NodeId>,
    /// グループ出口（変形チェーンおよび `layer.effects` の手前）のポートと接続先。
    pub(super) group_exit: Option<PortRef>,
    pub(super) group_exit_consumer: Option<ChainExit>,
    /// 調整・効果の代表操作ノード ID。
    pub(super) op_node: Option<NodeId>,
    pub(in crate::edit) op_name: Option<String>,
    /// マスク入力ポート（`layer.blend` の 2 または `mask.fill`/`mask.erase` の 1）。
    pub(in crate::edit) mask_port: Option<PortRef>,
    /// ブランチ末尾の有効・排他 `image.resize` ノード ID と補間種別。
    pub(in crate::edit) resize_node: Option<NodeId>,
    pub(super) interpolation: Option<LayerInterpolation>,
    /// ブランチ末尾の有効・排他 `image.transform` ノード ID（M24 段 4）。
    pub(in crate::edit) transform_node: Option<NodeId>,
    /// ブランチ末尾の有効・排他 `image.warp` ノード ID（M24 段 4）。
    pub(in crate::edit) warp_node: Option<NodeId>,
    /// ブランチ末尾の有効・排他 `image.liquify` ノード ID（M24 段 4）。
    pub(in crate::edit) liquify_node: Option<NodeId>,
    /// ブランチ末尾の連続変形チェーンに 1 つ以上の有効な幾何・変形操作が含まれるか（分離グループの座標・PSD 判定用。M24 段 4）。
    pub(in crate::edit) has_branch_transform: bool,
    /// 画素・画像レイヤーブランチ末尾（`layer.effects` 上流）の有効・排他 `paint.actions` ノード ID。
    pub(super) paint_node: Option<NodeId>,
    /// ブランチのルートにある固定素材（または追加主入力）スロット ID。
    pub(super) fixed_input: Option<InputId>,
    /// 既存 M19/M21 の非 `layer.blend` 単独操作か。
    pub(in crate::edit) standalone: bool,
    /// 選択範囲内画素の自由変形 1 単位ダイヤモンド（`LayerRole::SelectionTransform`）か（M24 段 4）。
    pub(in crate::edit) selection_transform: bool,
    /// 文字レイヤーの `text.render` ノード ID（M25 段 4）。
    pub(in crate::edit) text_node: Option<NodeId>,
    /// 図形レイヤーの `shape.render` ノード ID（M25 段 4）。
    pub(in crate::edit) shape_node: Option<NodeId>,
    /// ブランチ末尾の排他 `layer.effects` ノード ID（有効・無効を問わず吸収。M25 段 4）。
    pub(in crate::edit) effects_node: Option<NodeId>,
    /// `effects_node` が存在し有効かつ 1 つ以上の実効効果を持つか（M25 段 4）。
    pub(in crate::edit) effects_enabled: bool,
    /// `effects_node` が有効なときの実拡張量 `[left, top, right, bottom]`（無効・不在時は None。M25 段 4）。
    pub(in crate::edit) effects_pad: Option<[u32; 4]>,
}

impl ParsedLayer {
    /// このレイヤーブランチに 1 つ以上の有効な末尾変形（`resize`/`transform`/`warp`/`liquify`）が付いているか。
    pub(in crate::edit) fn has_branch_transform(&self) -> bool {
        self.has_branch_transform
            || self.resize_node.is_some()
            || self.transform_node.is_some()
            || self.warp_node.is_some()
            || self.liquify_node.is_some()
    }

    /// レイヤー本体（`layer.effects` 適用前）のキャンバス上左上位置を返す（M25 段 4）。
    /// 通常ブランチでは `offset + (effects_pad.left, effects_pad.top)`、`ClippedBase` では `offset`（`l0_place.offset`）そのもの。
    pub(in crate::edit) fn body_offset(&self) -> Result<IPoint, EditorError> {
        if self.clipped_base {
            return Ok(self.offset);
        }
        if let Some([l, t, _, _]) = self.effects_pad {
            let x =
                self.offset
                    .x
                    .checked_add(i64::from(l))
                    .ok_or_else(|| EditorError::Invalid {
                        message: "オフセット X が範囲外です".into(),
                        issues: Vec::new(),
                    })?;
            let y =
                self.offset
                    .y
                    .checked_add(i64::from(t))
                    .ok_or_else(|| EditorError::Invalid {
                        message: "オフセット Y が範囲外です".into(),
                        issues: Vec::new(),
                    })?;
            Ok(IPoint { x, y })
        } else {
            Ok(self.offset)
        }
    }
}

/// 1 本のチェーンの解析結果。
#[derive(Debug, Clone)]
pub(in crate::edit) struct ParsedChain {
    #[allow(dead_code)]
    pub(super) target: ChainTarget,
    pub(super) entry: PortRef,
    #[allow(dead_code)]
    pub(super) exit: PortRef,
    pub(super) exit_consumer: ChainExit,
    /// 背面（0）→ 前面（len-1）の順で並んだレイヤー ID 列。
    pub(in crate::edit) items: Vec<NodeId>,
}

/// 文書全体の内部解析結果。
#[derive(Debug, Clone)]
pub(in crate::edit) struct ParsedTree {
    /// 親メインチェーンの真のルート（`Input(0)`・展開済み `image.blank`・平坦化済み固定素材等）。`root_paint_node` とは厳密分離する。
    pub(in crate::edit) root_input: PortRef,
    /// 背景プリアンブル（`paint.actions` / `image.transform(keep)` / `image.warp(keep)` / `image.liquify` の連続）
    /// の末尾ポート（プリアンブルが空なら `root_input`）。`ChainTarget::Root.entry` と一致する。
    pub(in crate::edit) root_chain_entry: PortRef,
    /// 背景プリアンブル内で最後の有効ノードの出口（全無効または空なら `root_input`）。`export_psd` 向け。
    pub(in crate::edit) root_effective_entry_port: PortRef,
    /// 背景プリアンブル末尾が `paint.actions` のときのノード ID（有効・無効を問わず吸収。M23 段 4）。
    /// 背景の上に調整レイヤーや通過グループがあると `consumers >= 2` になるため排他条件は課さない。
    pub(in crate::edit) root_paint_node: Option<NodeId>,
    /// `root_paint_node` が有効（`enabled == true`）か。`root_paint_node` が `None` のときは `false`。
    pub(in crate::edit) root_paint_enabled: bool,
    /// 背景プリアンブル末尾が有効な `image.transform`（`canvas: keep`）のときのノード ID（M24 段 4）。
    pub(in crate::edit) root_transform_node: Option<NodeId>,
    /// 背景プリアンブル末尾が有効な `image.warp`（`canvas: keep`）のときのノード ID（M24 段 4）。
    pub(in crate::edit) root_warp_node: Option<NodeId>,
    /// 背景プリアンブル末尾が `image.liquify` のときのノード ID（有効・無効を問わず吸収。M24 段 4）。
    pub(in crate::edit) root_liquify_node: Option<NodeId>,
    /// `root_liquify_node` が有効（`enabled == true`）か。`root_liquify_node` が `None` のときは `false`。
    pub(in crate::edit) root_liquify_enabled: bool,
    pub(in crate::edit) layers: Vec<ParsedLayer>,
    pub(super) by_id: BTreeMap<NodeId, usize>,
    pub(super) chains: BTreeMap<ChainTargetKey, ParsedChain>,
}

/// `ChainTarget` を `BTreeMap` のキーにするための順序付きキー。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ChainTargetKey {
    Root,
    Group(NodeId),
    Clip(NodeId),
}

impl From<ChainTarget> for ChainTargetKey {
    fn from(t: ChainTarget) -> Self {
        match t {
            ChainTarget::Root => Self::Root,
            ChainTarget::Group(id) => Self::Group(id),
            ChainTarget::Clip(id) => Self::Clip(id),
        }
    }
}

impl ParsedTree {
    /// 背景の視覚的な実効出口ポート（`export_psd` 向け）：
    /// 背景プリアンブル（`paint.actions`・`image.transform(keep)`・`image.warp(keep)`・`image.liquify`）内で
    /// 最後の有効ノードの出力、すべて無効または不在なら真のルート `root_input` を返す。
    pub(in crate::edit) fn root_effective_entry(&self) -> PortRef {
        self.root_effective_entry_port
    }

    pub(in crate::edit) fn layer(&self, id: NodeId) -> Option<&ParsedLayer> {
        self.by_id.get(&id).map(|&i| &self.layers[i])
    }

    pub(in crate::edit) fn chain(&self, target: ChainTarget) -> Option<&ParsedChain> {
        self.chains.get(&ChainTargetKey::from(target))
    }

    /// `ancestor` が `descendant` と同一または厳密な祖先（グループまたはクリッピング基底）か。
    pub(super) fn is_ancestor_or_self(&self, ancestor: NodeId, descendant: NodeId) -> bool {
        let mut cur = Some(descendant);
        let mut hops = 0usize;
        while let Some(id) = cur {
            if id == ancestor {
                return true;
            }
            hops += 1;
            if hops > self.layers.len() + 1 {
                break;
            }
            cur = self.layer(id).and_then(|l| l.parent);
        }
        false
    }

    /// `root` をルートとする部分木の相対最大深さ（リーフは 0、子を持つグループ／クリッピング基底は `1 + max(child)`）。
    pub(super) fn subtree_height(&self, root: NodeId) -> usize {
        let mut best = 0usize;
        let mut stack = vec![(root, 0usize)];
        let mut seen = BTreeSet::new();
        while let Some((id, d)) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            best = best.max(d);
            for target in [ChainTarget::Group(id), ChainTarget::Clip(id)] {
                if let Some(ch) = self.chain(target) {
                    for &child in &ch.items {
                        stack.push((child, d + 1));
                    }
                }
            }
        }
        best
    }

    /// `target` のチェーンへ直接置かれる子の深さ（`Root` → 0、`Group(g)` / `Clip(b)` → `parent.depth + 1`）。
    pub(super) fn child_depth_of(&self, target: ChainTarget) -> Option<usize> {
        match target {
            ChainTarget::Root => Some(0),
            ChainTarget::Group(id) | ChainTarget::Clip(id) => {
                self.layer(id).map(|l| usize::from(l.depth) + 1)
            }
        }
    }

    /// レイヤーの `Root` チェーン上の最上位祖先 ID を返す（`Root` 直下なら自身）。
    pub(in crate::edit::editor) fn root_ancestor(&self, id: NodeId) -> Option<NodeId> {
        let mut cur = id;
        let mut hops = 0usize;
        loop {
            let l = self.layer(cur)?;
            match l.parent {
                None => return Some(cur),
                Some(p) => {
                    hops += 1;
                    if hops > self.layers.len() + 1 {
                        return None;
                    }
                    cur = p;
                }
            }
        }
    }

    /// レイヤー自身またはいずれかの祖先（グループ・クリッピング基底）がロックされているか。
    pub(in crate::edit::editor) fn is_effectively_locked(&self, id: NodeId) -> bool {
        let mut cur = Some(id);
        let mut hops = 0usize;
        while let Some(cid) = cur {
            hops += 1;
            if hops > self.layers.len() + 1 {
                break;
            }
            let Some(l) = self.layer(cid) else {
                break;
            };
            if l.locked {
                return true;
            }
            cur = l.parent;
        }
        false
    }

    /// レイヤーとその全子孫（グループ子・クリップ子）にロックされたものが含まれるか。
    pub(super) fn subtree_has_locked(&self, root: NodeId) -> bool {
        let mut stack = vec![root];
        let mut seen = BTreeSet::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(l) = self.layer(id) else {
                continue;
            };
            if l.locked {
                return true;
            }
            for target in [ChainTarget::Group(id), ChainTarget::Clip(id)] {
                if let Some(ch) = self.chain(target) {
                    stack.extend(ch.items.iter().copied());
                }
            }
        }
        false
    }
}

/// グラフから [`ParsedTree`] を解析する（失敗せず任意 DAG に対しても安全にフォールバックする）。
pub(in crate::edit) fn parse_graph(g: &Graph, output: OutputId) -> Option<ParsedTree> {
    let out_spec = g.outputs.iter().find(|o| o.id == output)?;
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let mut consumers: BTreeMap<NodeId, usize> = BTreeMap::new();
    for n in &g.nodes {
        for &p in &n.inputs {
            if let PortRef::Node { id } = p {
                *consumers.entry(id).or_default() += 1;
            }
        }
    }
    for o in &g.outputs {
        if let PortRef::Node { id } = o.from {
            *consumers.entry(id).or_default() += 1;
        }
    }

    // Root の真の起点（入力 0 連鎖をたどって着いた Input、または 0 入力ノード）と、
    // その直後に連続する背景プリアンブル（単一入力 `paint.actions` / `image.transform(keep)` /
    // `image.warp(keep)` / `image.liquify` および自己完結した `SelectionTransform`）を特定する。
    // `ChainTarget::Root.entry` は有効・無効によらず常にプリアンブル出口とし、無効化時の偽調整行化・MergeDown 破壊を防ぐ。
    let root_input = find_root_entry(&by_id, out_spec.from, g.nodes.len())?;
    let preamble =
        detect_root_preamble(&by_id, &consumers, root_input, out_spec.from, g.nodes.len());
    let root_chain_entry = preamble.chain_entry;

    let mut ctx = ParseCx {
        by_id: &by_id,
        consumers: &consumers,
        max_steps: g.nodes.len().saturating_add(1),
        layers: Vec::new(),
        layer_index: BTreeMap::new(),
        chains: BTreeMap::new(),
        visited_reps: BTreeSet::new(),
    };
    ctx.parse_chain(
        ChainTarget::Root,
        root_chain_entry,
        out_spec.from,
        ChainExit::Output(output),
        None,
        0,
    );

    Some(ParsedTree {
        root_input,
        root_chain_entry,
        root_effective_entry_port: preamble.effective_entry,
        root_paint_node: preamble.paint_node,
        root_paint_enabled: preamble.paint_enabled,
        root_transform_node: preamble.transform_node,
        root_warp_node: preamble.warp_node,
        root_liquify_node: preamble.liquify_node,
        root_liquify_enabled: preamble.liquify_enabled,
        layers: ctx.layers,
        by_id: ctx.layer_index,
        chains: ctx.chains,
    })
}

/// 単一 ML ルート（`InputRole::Fixed` → 0 個以上の `mask.paint` → 任意の末尾 `mask.refine`）の解析結果（M26 段 3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::edit::editor) struct SingleMlMaskRoot {
    /// ルートスロットの固定素材ハッシュ（`edit_ml_assets` 登録済みかは別途照合）。
    pub(in crate::edit::editor) hash: Digest,
    /// ルートの入力スロット ID。
    pub(in crate::edit::editor) input_id: InputId,
    /// ルートスロットを受け取る `(ノード ID, 入力ポート添字)`（`edit_ml_regenerate_mask` の 1 操作で差し替え先）。
    pub(in crate::edit::editor) consumer: (NodeId, usize),
}

/// ML 修復パッチレイヤー（`layer.blend` の `inputs[1]` が `InputRole::Fixed` かつ既定デコード）の解析結果（M32b-2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::edit::editor) struct MlPatchOrigin {
    /// 修復パッチ固定素材のハッシュ（`edit_ml_assets` に `coreml.lama/1` として登録済みかは別途照合）。
    pub(in crate::edit::editor) hash: Digest,
    /// `inputs[1]` の入力スロット ID。
    pub(in crate::edit::editor) input_id: InputId,
}

/// 対象レイヤーが直接 `layer.blend(prev, Fixed(hash), ...)` の修復パッチ形であるか検査する（M32b-2）。
pub(in crate::edit::editor) fn inspect_ml_patch_origin(
    g: &Graph,
    layer: &ParsedLayer,
) -> Option<MlPatchOrigin> {
    if layer.selection_transform || layer.clipped_base || layer.standalone {
        return None;
    }
    let owner = g.nodes.iter().find(|n| n.id == layer.id)?;
    if owner.op != "layer.blend" || owner.inputs.len() < 2 {
        return None;
    }
    let PortRef::Input { id } = owner.inputs[1] else {
        return None;
    };
    let slot = g.inputs.iter().find(|s| s.id == id)?;
    if let InputRole::Fixed { hash } = slot.role
        && slot.decode == DecodeOptions::default()
    {
        return Some(MlPatchOrigin { hash, input_id: id });
    }
    None
}

/// 対象レイヤーのマスクチェーンが「単一の `InputRole::Fixed`（既定デコード）→ 0 個以上の `mask.paint` →
/// 任意の末尾 `mask.refine`」の線形排他チェーンであるか検査し、該当すればルートと接続先を返す（docs/editing.md §26.4）。
/// 複数 `Fixed` を混ぜた `mask.combine` や `image.transform`/`image.warp` を含む複合マスクチェーン、`SelectionTransform` は `None`。
pub(in crate::edit::editor) fn inspect_single_ml_mask_root(
    g: &Graph,
    layer: &ParsedLayer,
) -> Option<SingleMlMaskRoot> {
    if layer.selection_transform {
        return None;
    }
    let mask_port = layer.mask_port?;
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let mut consumer_counts: BTreeMap<NodeId, usize> = BTreeMap::new();
    for n in &g.nodes {
        for p in &n.inputs {
            if let PortRef::Node { id } = *p {
                *consumer_counts.entry(id).or_insert(0) += 1;
            }
        }
    }
    for o in &g.outputs {
        if let PortRef::Node { id } = o.from {
            *consumer_counts.entry(id).or_insert(0) += 1;
        }
    }
    let owner = by_id.get(&layer.id).copied()?;
    let mask_port_idx = match owner.op.as_str() {
        "layer.blend" => 2,
        "mask.fill" | "mask.erase" => 1,
        _ => return None,
    };
    let default_decode = DecodeOptions::default();
    let mut cur = mask_port;
    let mut consumer = (layer.id, mask_port_idx);
    let mut allow_refine = true;
    let mut allow_outer_pure_invert = true;
    let mut steps = 0usize;
    loop {
        match cur {
            PortRef::Input { id } => {
                let slot = g.inputs.iter().find(|s| s.id == id)?;
                if let InputRole::Fixed { hash } = slot.role
                    && slot.decode == default_decode
                {
                    return Some(SingleMlMaskRoot {
                        hash,
                        input_id: id,
                        consumer,
                    });
                }
                return None;
            }
            PortRef::Node { id } => {
                steps += 1;
                if steps > 64 {
                    return None;
                }
                if consumer_counts.get(&id).copied().unwrap_or(0) != 1 {
                    return None;
                }
                let n = by_id.get(&id).copied()?;
                if n.op == "mask.refine" && n.inputs.len() == 1 {
                    // 既存保存済みレシピ互換：外側の純反転 `mask.refine(morph:0, feather:0.0, invert:true)` を
                    // 1 段だけ辿り、その直下にある本来の `mask.refine` も許容する。
                    if allow_outer_pure_invert && n.enabled && is_pure_invert_refine(&n.params) {
                        allow_outer_pure_invert = false;
                        consumer = (id, 0);
                        cur = n.inputs[0];
                    } else if allow_refine {
                        allow_outer_pure_invert = false;
                        allow_refine = false;
                        consumer = (id, 0);
                        cur = n.inputs[0];
                    } else {
                        return None;
                    }
                } else if n.op == "mask.paint" && n.inputs.len() == 1 {
                    allow_outer_pure_invert = false;
                    allow_refine = false;
                    consumer = (id, 0);
                    cur = n.inputs[0];
                } else {
                    return None;
                }
            }
        }
    }
}

fn is_pure_invert_refine(params: &serde_json::Value) -> bool {
    params.get("invert").and_then(|v| v.as_bool()) == Some(true)
        && params.get("morph").and_then(|v| v.as_i64()).unwrap_or(0) == 0
        && params
            .get("feather")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .abs()
            <= f64::EPSILON
}

/// 構造指紋 `input_key`（32 バイト）を、対象入力ポートの等倍構造指紋＋配置 `(body_offset, prev_dims)` から決定的に算出する（docs/editing.md §26.3）。
pub(crate) fn compute_ml_input_key(
    port_fp: Fingerprint,
    body_offset: IPoint,
    prev_dims: (u64, u64),
) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"kura.ml.input_key/1");
    h.update(&port_fp.0.0);
    h.update(&body_offset.x.to_le_bytes());
    h.update(&body_offset.y.to_le_bytes());
    h.update(&prev_dims.0.to_le_bytes());
    h.update(&prev_dims.1.to_le_bytes());
    *h.finalize().as_bytes()
}

/// マスクブランチの部分木が下地画素を参照する操作（`mask.wand` / `mask.color_range`）または下地 `prev` ポートを直接読むか検査する（M27-2）。
/// `mask.shape` は寸法参照のみのためリーフとして扱い、下地チェーン `prev` 側へは進入せずマスク自身の部分木のみを走査する。
pub(in crate::edit::editor) fn mask_port_reads_prev_pixels(
    g: &Graph,
    prev: PortRef,
    mask_port: Option<PortRef>,
) -> bool {
    let Some(mask_root) = mask_port else {
        return false;
    };
    if mask_root == prev {
        return true;
    }
    let PortRef::Node { id: start_id } = mask_root else {
        return false;
    };
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let mut seen = BTreeSet::new();
    let mut stack = vec![start_id];
    while let Some(nid) = stack.pop() {
        if !seen.insert(nid) {
            continue;
        }
        let Some(n) = by_id.get(&nid) else {
            continue;
        };
        if matches!(n.op.as_str(), "mask.wand" | "mask.color_range") {
            return true;
        }
        if matches!(n.op.as_str(), "layer.blend" | "mask.shape") {
            continue;
        }
        for &p in &n.inputs {
            if p == prev {
                return true;
            }
            if let PortRef::Node { id: dep } = p {
                stack.push(dep);
            }
        }
    }
    false
}

/// `port` が `layer_id` のいずれかの祖先 `IsolatedGroup` の透明下地 `group_blank`（`g0`）そのものを指すか（M27-2）。
pub(in crate::edit::editor) fn is_enclosing_isolated_group_blank(
    parsed: &ParsedTree,
    layer_id: NodeId,
    port: PortRef,
) -> bool {
    let PortRef::Node { id: port_id } = port else {
        return false;
    };
    let mut cur = parsed.layer(layer_id).and_then(|l| l.parent);
    let mut hops = 0usize;
    while let Some(pid) = cur {
        hops += 1;
        if hops > parsed.layers.len() + 1 {
            break;
        }
        let Some(parent) = parsed.layer(pid) else {
            break;
        };
        if parent.kind == LayerKind::IsolatedGroup && parent.group_blank == Some(port_id) {
            return true;
        }
        cur = parent.parent;
    }
    false
}

/// 恒等な分離グループ（`body_offset == (0, 0)`・ブランチ変形なし）の `g0`（`image.blank`）直下に置かれた
/// 文字・図形・調整レイヤー等について、親グループ越しに元の下地キャンバス `prev` ポートを解決する（M27-2）。
pub(in crate::edit::editor) fn resolve_effective_ml_prev(
    parsed: &ParsedTree,
    layer: &ParsedLayer,
) -> PortRef {
    let mut cur = layer;
    let mut hops = 0usize;
    while hops <= parsed.layers.len() {
        hops += 1;
        if let ChainTarget::Group(parent_id) = cur.chain
            && let Some(parent) = parsed.layer(parent_id)
            && parent.kind == LayerKind::IsolatedGroup
            && parent
                .group_blank
                .is_some_and(|g0| cur.prev == PortRef::Node { id: g0 })
            && parent.body_offset().ok() == Some(IPoint { x: 0, y: 0 })
            && !parent.has_branch_transform()
        {
            cur = parent;
            continue;
        }
        break;
    }
    cur.prev
}

/// 指定レイヤーに対する ML 推論・鮮度判定の入力ポート・本体配置座標・目標キャンバス寸法 `(port, body_offset, prev_dims)` を解決する。
pub(in crate::edit::editor) fn layer_ml_input_spec(
    g: &Graph,
    parsed: &ParsedTree,
    plan: &Plan,
    shapes: &BTreeMap<InputId, Shape>,
    inputs: &BTreeMap<InputId, FingerprintedInput>,
    limits: &Limits,
    layer: &ParsedLayer,
) -> Option<(PortRef, IPoint, (u64, u64))> {
    if layer.selection_transform {
        return None;
    }
    match layer.kind {
        LayerKind::Image | LayerKind::Pixel | LayerKind::IsolatedGroup => {
            let prev_dims =
                resolve_port_image_dims_and_fmt(g, plan, shapes, inputs, limits, layer.prev)
                    .map(|(w, h, _)| (w, h))?;
            let port = layer.content_tail?;
            let offset = layer.body_offset().ok()?;
            Some((port, offset, prev_dims))
        }
        LayerKind::Adjustment
        | LayerKind::PassThroughGroup
        | LayerKind::Text
        | LayerKind::Shape => {
            let effective_prev = resolve_effective_ml_prev(parsed, layer);
            let prev_dims =
                resolve_port_image_dims_and_fmt(g, plan, shapes, inputs, limits, effective_prev)
                    .map(|(w, h, _)| (w, h))?;
            Some((effective_prev, IPoint { x: 0, y: 0 }, prev_dims))
        }
    }
}

/// 修復パッチレイヤー（`coreml.lama/1`）のベースポート解決エラー（M32b-2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::edit::editor) enum PatchBaseError {
    /// クリッピングチェーン・単独ノード・選択変形など非対応構成。
    UnsupportedStructure,
    /// 移動・変形された分離グループ内の透明下地 `g0` を参照している。
    BlankEnclosingGroup,
    /// ベース寸法を解決できない（`Dim::AtMost` 未描画など）。
    UnresolvedDims,
}

/// 修復パッチレイヤーのベースポート・配置オフセット・ベース寸法を解決する共通ヘルパー（M32b-2）。
/// `tree.rs` の鮮度判定と `ml_regenerate_patch` の双方で同一規則を共有する。
#[allow(clippy::too_many_arguments)]
pub(in crate::edit::editor) fn resolve_patch_base_spec(
    g: &Graph,
    parsed: &ParsedTree,
    plan: &Plan,
    shapes: &BTreeMap<InputId, Shape>,
    inputs: &BTreeMap<InputId, FingerprintedInput>,
    limits: &Limits,
    layer: &ParsedLayer,
    fallback_dims: Option<(u64, u64)>,
) -> Result<(PortRef, IPoint, (u64, u64)), PatchBaseError> {
    if layer.selection_transform || layer.clipped || layer.clipped_base || layer.standalone {
        return Err(PatchBaseError::UnsupportedStructure);
    }
    let effective_prev = resolve_effective_ml_prev(parsed, layer);
    if is_enclosing_isolated_group_blank(parsed, layer.id, effective_prev) {
        return Err(PatchBaseError::BlankEnclosingGroup);
    }
    let dims = resolve_port_image_dims_and_fmt(g, plan, shapes, inputs, limits, effective_prev)
        .map(|(w, h, _)| (w, h))
        .or(fallback_dims)
        .ok_or(PatchBaseError::UnresolvedDims)?;
    Ok((effective_prev, layer.offset, dims))
}

/// `build_layer_tree` の O(1) ML 由来・鮮度キャッシュのキー（M26 段 3）。
pub(in crate::edit::editor) type MlMetaCacheKey = (NodeId, Digest, [u8; 32], Option<String>);

/// `build_layer_tree` の O(1) ML 由来・鮮度キャッシュ（M26 段 3）。
pub(in crate::edit::editor) type MlMetaCache = BTreeMap<MlMetaCacheKey, (Option<String>, bool)>;

/// [`build_layer_tree`] の ML マスク由来・鮮度（O(1)）解決に使うセッション内コンテキスト（M26 段 3）。
pub(in crate::edit::editor) struct MlLayerMetaCtx<'a> {
    pub(in crate::edit::editor) runtime: &'a crate::edit::runtime::EngineRuntime,
    pub(in crate::edit::editor) db: &'a crate::db::Db,
    pub(in crate::edit::editor) remembered_generators: &'a BTreeMap<NodeId, String>,
    pub(in crate::edit::editor) remembered_hash_generators: &'a BTreeMap<Digest, String>,
    pub(in crate::edit::editor) meta_cache: &'a mut MlMetaCache,
    /// `Dim::AtMost`（`image.trim_alpha` 等）出力の確定済み等倍寸法。
    pub(in crate::edit::editor) resolved_output_size: Option<(u64, u64)>,
}

/// 公開用の [`LayerTree`] を `Plan`・入力形・読み込み済み入力・`Limits`・`Snapshot` から組む（画像ビュー情報に載せる用）。
/// `Dim::AtMost` 出力（`text.render` ブランチおよびその下流変形・効果）は `resolve_port_image_dims_and_fmt` により
/// 冷キャッシュ・レベル 2 プレビュー時でも実寸法を厳密解決し、上界 `Dim::AtMost::max()` を UI バウンディングボックスへ絶対に出さない。
/// `ml_ctx` が与えられ、かつ単一 ML 根候補を持つレイヤーが存在するときのみ、画素描画 0 の `Engine::fingerprints` と
/// `edit_ml_assets`/`edit_ml_asset_keys` の O(1) 索引照合（＋セッション内キャッシュ）で `ml_mask_generator`・`ml_mask_stale` を埋める。
pub(in crate::edit::editor) fn build_layer_tree(
    plan: &Plan,
    shapes: &BTreeMap<InputId, Shape>,
    inputs: &BTreeMap<InputId, FingerprintedInput>,
    limits: &Limits,
    snap: &Snapshot,
    output: OutputId,
    mut ml_ctx: Option<MlLayerMetaCtx<'_>>,
) -> Option<LayerTree> {
    let full = plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == output)
        .map(|(_, s)| s)?;
    if !matches!(full, Shape::Image { .. } | Shape::Frames { .. }) {
        return None;
    }
    let g = snap.to_graph();
    let parsed = parse_graph(&g, output)?;
    let canvas = shape_size(&full);

    let single_ml_roots: Vec<Option<SingleMlMaskRoot>> = parsed
        .layers
        .iter()
        .map(|l| inspect_single_ml_mask_root(&g, l))
        .collect();
    let ml_patch_origins: Vec<Option<MlPatchOrigin>> = parsed
        .layers
        .iter()
        .map(|l| inspect_ml_patch_origin(&g, l))
        .collect();
    let fingerprints = if single_ml_roots.iter().any(Option::is_some)
        || ml_patch_origins.iter().any(Option::is_some)
    {
        ml_ctx.as_ref().and_then(|ctx| {
            let plan_in = crate::edit::editor::histogram::plan_inputs(plan, inputs);
            ctx.runtime.preview(|e| e.fingerprints(plan, &plan_in)).ok()
        })
    } else {
        None
    };

    let layers = parsed
        .layers
        .iter()
        .zip(single_ml_roots.iter())
        .zip(ml_patch_origins.iter())
        .map(|((l, single_root), patch_origin)| {
            // バウンディングボックス用の等倍寸法およびブランチ出力画素形式：
            // 画素／画像／文字／図形／分離グループはブランチ出力（通常ブランチは効果適用後、ClippedBase は基底本体）、その他は代表ノード出力
            let dim_port = l.branch_tail.unwrap_or(PortRef::Node { id: l.id });
            let resolved =
                resolve_port_image_dims_and_fmt(&g, plan, shapes, inputs, limits, dim_port);
            let dims = resolved.map(|(w, h, _)| (w, h));
            let format = resolved
                .map(|(_, _, fmt)| fmt)
                .or_else(|| port_pixel_format(plan, shapes, dim_port))
                .and_then(pixel_format_name);
            let transform_base_dims = l.transform_node.or(l.warp_node).and_then(|tid| {
                g.nodes
                    .iter()
                    .find(|n| n.id == tid)
                    .and_then(|n| n.inputs.first().copied())
                    .and_then(|in_port| {
                        resolve_port_image_dims_and_fmt(&g, plan, shapes, inputs, limits, in_port)
                    })
                    .map(|(w, h, _)| (w, h))
            });
            let text_origin = l
                .text_node
                .and_then(|tid| compute_text_origin(&g, inputs, limits, tid));
            let text_font_hashes = l.text_node.and_then(|tid| {
                let tn = g.nodes.iter().find(|n| n.id == tid)?;
                let mut hashes = Vec::with_capacity(tn.inputs.len());
                for port in &tn.inputs {
                    if let PortRef::Input { id } = *port
                        && let Some(spec) = g.inputs.iter().find(|i| i.id == id)
                        && let kura_engine::doc::InputRole::Fixed { hash } = spec.role
                    {
                        hashes.push(blake3::Hash::from(hash.0).to_hex().to_string());
                    }
                }
                (!hashes.is_empty()).then_some(hashes)
            });
            let shape_origin = l.shape_node.and_then(|sid| compute_shape_origin(&g, sid));
            let (ml_mask_generator, ml_mask_stale) = match (single_root, &fingerprints, &mut ml_ctx)
            {
                (Some(root), Some(fps), Some(ctx)) => {
                    if let Some((in_port, body_offset, prev_dims)) =
                        layer_ml_input_spec(&g, &parsed, plan, shapes, inputs, limits, l)
                        && let Some(port_fp) = fps.port(in_port)
                    {
                        let input_key = compute_ml_input_key(port_fp, body_offset, prev_dims);
                        let remembered = ctx
                            .remembered_generators
                            .get(&l.id)
                            .or_else(|| ctx.remembered_hash_generators.get(&root.hash))
                            .cloned();
                        let cache_key = (l.id, root.hash, input_key, remembered.clone());
                        if let Some(cached) = ctx.meta_cache.get(&cache_key) {
                            cached.clone()
                        } else {
                            let resolved_ml = ctx
                                .db
                                .read(|c| {
                                    crate::edit::ml_assets::resolve_generator_by_hash(
                                        c,
                                        &root.hash.0,
                                        &input_key,
                                        remembered.as_deref(),
                                    )
                                })
                                .ok()
                                .flatten();
                            let pair = match resolved_ml {
                                Some((generator, stale)) if generator != "coreml.lama/1" => {
                                    (Some(generator), stale)
                                }
                                _ => (None, false),
                            };
                            if ctx.meta_cache.len() >= 256 {
                                ctx.meta_cache.clear();
                            }
                            ctx.meta_cache.insert(cache_key, pair.clone());
                            pair
                        }
                    } else {
                        (None, false)
                    }
                }
                _ => (None, false),
            };
            let (ml_patch_generator, ml_patch_stale) =
                match (patch_origin, &fingerprints, &mut ml_ctx) {
                    (Some(origin), Some(fps), Some(ctx)) => {
                        let resolved_spec = resolve_patch_base_spec(
                            &g,
                            &parsed,
                            plan,
                            shapes,
                            inputs,
                            limits,
                            l,
                            ctx.resolved_output_size,
                        );
                        if let Ok((base_port, patch_offset, (pw, ph))) = resolved_spec
                            && let Some(base_fp) = fps.port(base_port)
                        {
                            let input_key = compute_ml_input_key(base_fp, patch_offset, (pw, ph));
                            let lama_tag = Some("coreml.lama/1".to_string());
                            let cache_key = (l.id, origin.hash, input_key, lama_tag);
                            if let Some(cached) = ctx.meta_cache.get(&cache_key) {
                                cached.clone()
                            } else {
                                let resolved_patch = ctx
                                    .db
                                    .read(|c| {
                                        crate::edit::ml_assets::resolve_generator_by_hash(
                                            c,
                                            &origin.hash.0,
                                            &input_key,
                                            Some("coreml.lama/1"),
                                        )
                                    })
                                    .ok()
                                    .flatten();
                                let pair = match resolved_patch {
                                    Some((generator, stale)) if generator == "coreml.lama/1" => {
                                        (Some(generator), stale)
                                    }
                                    _ => (None, false),
                                };
                                if ctx.meta_cache.len() >= 256 {
                                    ctx.meta_cache.clear();
                                }
                                ctx.meta_cache.insert(cache_key, pair.clone());
                                pair
                            }
                        } else {
                            (None, false)
                        }
                    }
                    _ => (None, false),
                };
            LayerSummary {
                id: l.id,
                kind: l.kind,
                parent: l.parent,
                chain: l.chain,
                index_in_chain: l.index_in_chain,
                clipped: l.clipped,
                clipped_base: l.clipped_base,
                depth: l.depth,
                name: l.name.clone(),
                locked: l.locked,
                visible: l.visible,
                mode: l.mode,
                opacity: l.opacity,
                offset: l.offset,
                width: dims.map(|(w, _)| w),
                height: dims.map(|(_, h)| h),
                format,
                op_node: l.op_node,
                op_name: l.op_name.clone(),
                mask_node: l.mask_port.and_then(|p| match p {
                    PortRef::Node { id } => Some(id),
                    PortRef::Input { .. } => None,
                }),
                has_mask: l.mask_port.is_some(),
                mask_reads_prev_pixels: mask_port_reads_prev_pixels(&g, l.prev, l.mask_port),
                resize_node: l.resize_node,
                interpolation: l.interpolation,
                transform_node: l.transform_node,
                warp_node: l.warp_node,
                liquify_node: l.liquify_node,
                transform_base_width: transform_base_dims.map(|(w, _)| w),
                transform_base_height: transform_base_dims.map(|(_, h)| h),
                paint_node: l.paint_node,
                fixed_input: l.fixed_input,
                standalone: l.standalone,
                text_node: l.text_node,
                shape_node: l.shape_node,
                effects_node: l.effects_node,
                effects_enabled: l.effects_enabled,
                effects_pad: l.effects_pad,
                text_origin,
                text_font_hashes,
                shape_origin,
                has_downstream_transform: l.has_branch_transform(),
                ml_mask_generator,
                ml_mask_stale,
                ml_patch_generator,
                ml_patch_stale,
            }
        })
        .collect();

    let root_fmt = port_pixel_format(plan, shapes, parsed.root_input);
    let root_has_alpha = root_fmt.is_some_and(PixelFormat::has_alpha);
    let root_format = root_fmt.and_then(pixel_format_name);

    Some(LayerTree {
        root_input: parsed.root_input,
        root_paint_node: parsed.root_paint_node,
        root_transform_node: parsed.root_transform_node,
        root_warp_node: parsed.root_warp_node,
        root_liquify_node: parsed.root_liquify_node,
        root_has_alpha,
        root_format,
        canvas,
        layers,
    })
}

/// ポート `port` の等倍実寸法と画素形式 `(w, h, fmt)` を冷キャッシュ・縮小レベルプレビュー時にも決定的に解決する（M25 段 4）。
/// `Dim::Exact` は即返し、`Dim::AtMost`（`text.render` ブランチおよびその下流変形・効果）は `text_layout_metrics` と
/// 下流操作の決定的寸法伝播から真の実寸を算出し、`Dim::AtMost::max()` 上界は絶対に返さない。
pub(in crate::edit::editor) fn resolve_port_image_dims_and_fmt(
    g: &Graph,
    plan: &Plan,
    shapes: &BTreeMap<InputId, Shape>,
    inputs: &BTreeMap<InputId, FingerprintedInput>,
    limits: &Limits,
    port: PortRef,
) -> Option<(u64, u64, PixelFormat)> {
    // 1. 推論形がすでに Dim::Exact なら O(1) で即返す
    let shape = match port {
        PortRef::Node { id } => plan.node_shape(id),
        PortRef::Input { id } => shapes.get(&id).copied(),
    };
    if let Some(
        Shape::Image {
            w: Dim::Exact(w),
            h: Dim::Exact(h),
            fmt,
        }
        | Shape::Frames {
            w: Dim::Exact(w),
            h: Dim::Exact(h),
            fmt,
            ..
        },
    ) = shape
    {
        return Some((w, h, fmt));
    }

    // 2. Dim::AtMost（text.render 等）を含むブランチをグラフから決定的に実寸解決する
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let mut memo: BTreeMap<NodeId, (u64, u64, PixelFormat)> = BTreeMap::new();
    let mut visiting: BTreeSet<NodeId> = BTreeSet::new();
    resolve_port_rec(
        &by_id,
        plan,
        shapes,
        inputs,
        limits,
        port,
        &mut memo,
        &mut visiting,
    )
}

#[allow(clippy::too_many_arguments)]
fn resolve_port_rec(
    by_id: &BTreeMap<NodeId, &Node>,
    plan: &Plan,
    shapes: &BTreeMap<InputId, Shape>,
    inputs: &BTreeMap<InputId, FingerprintedInput>,
    limits: &Limits,
    port: PortRef,
    memo: &mut BTreeMap<NodeId, (u64, u64, PixelFormat)>,
    visiting: &mut BTreeSet<NodeId>,
) -> Option<(u64, u64, PixelFormat)> {
    match port {
        PortRef::Input { id } => match shapes.get(&id).copied()? {
            Shape::Image {
                w: Dim::Exact(w),
                h: Dim::Exact(h),
                fmt,
            }
            | Shape::Frames {
                w: Dim::Exact(w),
                h: Dim::Exact(h),
                fmt,
                ..
            } => Some((w, h, fmt)),
            _ => None,
        },
        PortRef::Node { id } => {
            if let Some(&cached) = memo.get(&id) {
                return Some(cached);
            }
            if let Some(
                Shape::Image {
                    w: Dim::Exact(w),
                    h: Dim::Exact(h),
                    fmt,
                }
                | Shape::Frames {
                    w: Dim::Exact(w),
                    h: Dim::Exact(h),
                    fmt,
                    ..
                },
            ) = plan.node_shape(id)
            {
                memo.insert(id, (w, h, fmt));
                return Some((w, h, fmt));
            }
            if !visiting.insert(id) {
                return None;
            }
            let result = (|| -> Option<(u64, u64, PixelFormat)> {
                let node = by_id.get(&id).copied()?;
                let inferred_fmt = port_pixel_format(plan, shapes, PortRef::Node { id });
                if !node.enabled {
                    let in0 = *node.inputs.first()?;
                    return resolve_port_rec(
                        by_id, plan, shapes, inputs, limits, in0, memo, visiting,
                    );
                }
                match node.op.as_str() {
                    "text.render" => {
                        let mut params: TextRenderParams =
                            serde_json::from_value(node.params.clone()).ok()?;
                        params.scale_level = 0;
                        let fonts = collect_node_fonts(node, inputs)?;
                        let m = text_layout_metrics(&params, &fonts, limits).ok()?;
                        Some((
                            u64::from(m.width),
                            u64::from(m.height),
                            inferred_fmt.unwrap_or(PixelFormat::Rgba8),
                        ))
                    }
                    "shape.render" => {
                        let mut params: ShapeRenderParams =
                            serde_json::from_value(node.params.clone()).ok()?;
                        params.scale_level = 0;
                        let b = shape_bounds(&params).ok()?;
                        Some((
                            u64::from(b.full_width),
                            u64::from(b.full_height),
                            inferred_fmt.unwrap_or(PixelFormat::Rgba8),
                        ))
                    }
                    "layer.effects" => {
                        let in0 = *node.inputs.first()?;
                        let (iw, ih, in_fmt) = resolve_port_rec(
                            by_id, plan, shapes, inputs, limits, in0, memo, visiting,
                        )?;
                        let mut params: LayerEffectsParams =
                            serde_json::from_value(node.params.clone()).ok()?;
                        params.preview_pad = None;
                        let [l, t, r, b] = effects_pad(&params);
                        let ow = iw.checked_add(u64::from(l))?.checked_add(u64::from(r))?;
                        let oh = ih.checked_add(u64::from(t))?.checked_add(u64::from(b))?;
                        Some((ow, oh, inferred_fmt.unwrap_or(in_fmt)))
                    }
                    "image.transform" => {
                        let in0 = *node.inputs.first()?;
                        let (iw, ih, in_fmt) = resolve_port_rec(
                            by_id, plan, shapes, inputs, limits, in0, memo, visiting,
                        )?;
                        let mut params: TransformParams =
                            serde_json::from_value(node.params.clone()).ok()?;
                        params.preview_bounds = None;
                        let (_, _, ow, oh) =
                            kura_engine::ops::image::transform::output_bounds_exact(
                                &params, iw, ih,
                            );
                        Some((ow, oh, inferred_fmt.unwrap_or(in_fmt)))
                    }
                    "image.warp" => {
                        let in0 = *node.inputs.first()?;
                        let (iw, ih, in_fmt) = resolve_port_rec(
                            by_id, plan, shapes, inputs, limits, in0, memo, visiting,
                        )?;
                        let mut params: WarpParams =
                            serde_json::from_value(node.params.clone()).ok()?;
                        params.preview_bounds = None;
                        params.preview_level = 0;
                        let (_, _, ow, oh) =
                            kura_engine::ops::image::warp::output_bounds_exact(&params, iw, ih);
                        Some((ow, oh, inferred_fmt.unwrap_or(in_fmt)))
                    }
                    "image.resize" => {
                        let in0 = *node.inputs.first()?;
                        let (iw, ih, in_fmt) = resolve_port_rec(
                            by_id, plan, shapes, inputs, limits, in0, memo, visiting,
                        )?;
                        let params: ResizeParams =
                            serde_json::from_value(node.params.clone()).ok()?;
                        let (ow, oh) = kura_engine::ops::image::resize::out_size(&params, iw, ih);
                        Some((ow, oh, inferred_fmt.unwrap_or(in_fmt)))
                    }
                    _ => {
                        // 空間寸法を保存する操作（paint.actions / image.liquify / layer.blend / SpaceMap::Identity の調整・フィルタ等）のみ伝播
                        let preserves_dims =
                            matches!(
                                node.op.as_str(),
                                "paint.actions" | "image.liquify" | "layer.blend"
                            ) || matches!(plan.node_maps(id), Some((SpaceMap::Identity, _)));
                        if !preserves_dims {
                            return None;
                        }
                        let in0 = *node.inputs.first()?;
                        let (iw, ih, in_fmt) = resolve_port_rec(
                            by_id, plan, shapes, inputs, limits, in0, memo, visiting,
                        )?;
                        Some((iw, ih, inferred_fmt.unwrap_or(in_fmt)))
                    }
                }
            })();
            visiting.remove(&id);
            if let Some(res) = result {
                memo.insert(id, res);
            }
            result
        }
    }
}

/// `text.render` ノードの全フォント入力（主＋フォールバック）を `inputs` から収集する。
pub(in crate::edit::editor) fn collect_node_fonts<'a>(
    node: &Node,
    inputs: &'a BTreeMap<InputId, FingerprintedInput>,
) -> Option<Vec<&'a FontData>> {
    let mut fonts = Vec::with_capacity(node.inputs.len());
    for &port in &node.inputs {
        let PortRef::Input { id } = port else {
            return None;
        };
        let inp = inputs.get(&id)?;
        let Value::Font(font) = &inp.value else {
            return None;
        };
        fonts.push(font.as_ref());
    }
    if fonts.is_empty() { None } else { Some(fonts) }
}

fn compute_text_origin(
    g: &Graph,
    inputs: &BTreeMap<InputId, FingerprintedInput>,
    limits: &Limits,
    text_node: NodeId,
) -> Option<[i64; 2]> {
    let node = g.nodes.iter().find(|n| n.id == text_node)?;
    if node.op != "text.render" {
        return None;
    }
    let mut params: TextRenderParams = serde_json::from_value(node.params.clone()).ok()?;
    params.scale_level = 0;
    let fonts = collect_node_fonts(node, inputs)?;
    let m = text_layout_metrics(&params, &fonts, limits).ok()?;
    Some([m.origin_x, m.origin_y])
}

fn compute_shape_origin(g: &Graph, shape_node: NodeId) -> Option<[i64; 2]> {
    let node = g.nodes.iter().find(|n| n.id == shape_node)?;
    if node.op != "shape.render" {
        return None;
    }
    let mut params: ShapeRenderParams = serde_json::from_value(node.params.clone()).ok()?;
    params.scale_level = 0;
    let b = shape_bounds(&params).ok()?;
    Some([b.origin_x, b.origin_y])
}

fn port_pixel_format(
    plan: &Plan,
    shapes: &BTreeMap<InputId, Shape>,
    port: PortRef,
) -> Option<PixelFormat> {
    let shape = match port {
        PortRef::Node { id } => plan.node_shape(id),
        PortRef::Input { id } => shapes.get(&id).copied(),
    };
    match shape {
        Some(Shape::Image { fmt, .. } | Shape::Frames { fmt, .. }) => Some(fmt),
        _ => None,
    }
}

fn pixel_format_name(fmt: PixelFormat) -> Option<String> {
    serde_json::to_value(fmt)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
}

fn find_root_entry(
    by_id: &BTreeMap<NodeId, &Node>,
    from: PortRef,
    max_nodes: usize,
) -> Option<PortRef> {
    let mut cur = from;
    for _ in 0..=max_nodes {
        match cur {
            PortRef::Input { .. } => return Some(cur),
            PortRef::Node { id } => {
                let n = by_id.get(&id)?;
                match n.inputs.first().copied() {
                    Some(prev) => cur = prev,
                    None => return Some(cur),
                }
            }
        }
    }
    None
}

struct RootPreamble {
    chain_entry: PortRef,
    effective_entry: PortRef,
    paint_node: Option<NodeId>,
    paint_enabled: bool,
    transform_node: Option<NodeId>,
    warp_node: Option<NodeId>,
    liquify_node: Option<NodeId>,
    liquify_enabled: bool,
}

/// `SelectionTransform`（`layer.blend(..., composite = mix, role = SelectionTransform)`）の
/// 第 2 入力ブランチが `prev` を入口とし、外部共有や先行プリアンブル跨ぎのない自己完結単位かを検査する。
fn is_self_contained_selection_transform(
    node: &Node,
    prev: PortRef,
    root_input: PortRef,
    by_id: &BTreeMap<NodeId, &Node>,
    consumers: &BTreeMap<NodeId, usize>,
    preamble_nodes: &BTreeSet<NodeId>,
    max_nodes: usize,
) -> bool {
    if node.op != "layer.blend"
        || node.inputs.len() != 2
        || node.inputs[0] != prev
        || node.meta.as_ref().and_then(|m| m.role) != Some(LayerRole::SelectionTransform)
    {
        return false;
    }
    let is_mix = serde_json::from_value::<BlendParams>(node.params.clone())
        .is_ok_and(|bp| bp.composite == LayerComposite::Mix);
    if !is_mix {
        return false;
    }
    let mut unit_nodes: BTreeSet<NodeId> = BTreeSet::new();
    let mut internal_refs: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut stack: Vec<NodeId> = Vec::new();
    let top_port = node.inputs[1];
    if top_port != prev
        && let PortRef::Node { id: dep } = top_port
    {
        if dep == node.id
            || preamble_nodes.contains(&dep)
            || (PortRef::Node { id: dep }) == root_input
        {
            return false;
        }
        *internal_refs.entry(dep).or_default() += 1;
        unit_nodes.insert(dep);
        stack.push(dep);
    }
    while let Some(u) = stack.pop() {
        if unit_nodes.len() > max_nodes {
            return false;
        }
        let Some(&un) = by_id.get(&u) else {
            return false;
        };
        for &inp in &un.inputs {
            if inp == prev {
                continue;
            }
            if let PortRef::Node { id: dep } = inp {
                if dep == node.id
                    || preamble_nodes.contains(&dep)
                    || (PortRef::Node { id: dep }) == root_input
                {
                    return false;
                }
                *internal_refs.entry(dep).or_default() += 1;
                if unit_nodes.insert(dep) {
                    stack.push(dep);
                }
            }
        }
    }
    unit_nodes.iter().all(|u| {
        consumers.get(u).copied().unwrap_or(0) == internal_refs.get(u).copied().unwrap_or(0)
    })
}

fn is_background_preamble_op(
    node: &Node,
    prev: PortRef,
    root_input: PortRef,
    by_id: &BTreeMap<NodeId, &Node>,
    consumers: &BTreeMap<NodeId, usize>,
    preamble_nodes: &BTreeSet<NodeId>,
    max_nodes: usize,
) -> bool {
    if node.inputs.len() == 1 && node.inputs[0] == prev {
        return match node.op.as_str() {
            "paint.actions" | "image.liquify" => true,
            "image.transform" => serde_json::from_value::<TransformParams>(node.params.clone())
                .is_ok_and(|p| p.canvas == TransformCanvas::Keep),
            "image.warp" => serde_json::from_value::<WarpParams>(node.params.clone())
                .is_ok_and(|p| p.canvas == TransformCanvas::Keep),
            _ => false,
        };
    }
    is_self_contained_selection_transform(
        node,
        prev,
        root_input,
        by_id,
        consumers,
        preamble_nodes,
        max_nodes,
    )
}

/// 真のルート `root_input` の直後に連続する背景プリアンブル（`paint.actions` / `image.transform(keep)` /
/// `image.warp(keep)` / `image.liquify` / 自己完結 `SelectionTransform`）を検出する（M23 段 4・M24 段 4）。
/// 背景の上に調整レイヤーや通過グループがあると `consumers >= 2` になるため外殻の排他条件は課さず、
/// 無効化時も独立調整行へ分裂させないため有効・無効を問わず吸収する。
/// 追記・その場再編集用の `root_*_node` は必ずプリアンブル最末尾ノードのみを返し、時系列逆転を防ぐ。
fn detect_root_preamble(
    by_id: &BTreeMap<NodeId, &Node>,
    consumers: &BTreeMap<NodeId, usize>,
    root_input: PortRef,
    exit: PortRef,
    max_nodes: usize,
) -> RootPreamble {
    let default = RootPreamble {
        chain_entry: root_input,
        effective_entry: root_input,
        paint_node: None,
        paint_enabled: false,
        transform_node: None,
        warp_node: None,
        liquify_node: None,
        liquify_enabled: false,
    };
    let mut rev: Vec<&Node> = Vec::new();
    let mut cur = exit;
    let mut seen = BTreeSet::new();
    let mut reached = false;
    for _ in 0..=max_nodes {
        if cur == root_input {
            reached = true;
            break;
        }
        let PortRef::Node { id } = cur else {
            break;
        };
        if !seen.insert(id) {
            break;
        }
        let Some(&n) = by_id.get(&id) else {
            break;
        };
        let Some(&prev) = n.inputs.first() else {
            break;
        };
        rev.push(n);
        cur = prev;
    }
    if !reached {
        return default;
    }
    rev.reverse();

    let mut chain_entry = root_input;
    let mut effective_entry = root_input;
    let mut last_node: Option<&Node> = None;
    let mut preamble_nodes: BTreeSet<NodeId> = BTreeSet::new();
    for n in rev {
        if !is_background_preamble_op(
            n,
            chain_entry,
            root_input,
            by_id,
            consumers,
            &preamble_nodes,
            max_nodes,
        ) {
            break;
        }
        chain_entry = PortRef::Node { id: n.id };
        if n.enabled {
            effective_entry = PortRef::Node { id: n.id };
        }
        preamble_nodes.insert(n.id);
        last_node = Some(n);
    }

    let mut out = RootPreamble {
        chain_entry,
        effective_entry,
        ..default
    };
    if let Some(last) = last_node {
        match last.op.as_str() {
            "paint.actions" => {
                out.paint_node = Some(last.id);
                out.paint_enabled = last.enabled;
            }
            "image.transform" if last.enabled => {
                out.transform_node = Some(last.id);
            }
            "image.warp" if last.enabled => {
                out.warp_node = Some(last.id);
            }
            "image.liquify" => {
                out.liquify_node = Some(last.id);
                out.liquify_enabled = last.enabled;
            }
            _ => {}
        }
    }
    out
}

/// `LayerRole::SelectionTransform` 単位の `inputs[1]` サブツリーから内側の `image.transform` ノード ID を探す。
fn find_selection_transform_inner_node(
    by_id: &BTreeMap<NodeId, &Node>,
    top_port: PortRef,
    prev: PortRef,
    max_steps: usize,
) -> Option<NodeId> {
    let mut stack = vec![top_port];
    let mut seen = BTreeSet::new();
    let mut steps = 0usize;
    while let Some(port) = stack.pop() {
        if port == prev {
            continue;
        }
        steps += 1;
        if steps > max_steps.saturating_add(16) {
            break;
        }
        let PortRef::Node { id } = port else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        let Some(&n) = by_id.get(&id) else {
            continue;
        };
        if n.op == "image.transform" {
            return Some(id);
        }
        for &in_port in &n.inputs {
            stack.push(in_port);
        }
    }
    None
}

struct ParseCx<'a> {
    by_id: &'a BTreeMap<NodeId, &'a Node>,
    consumers: &'a BTreeMap<NodeId, usize>,
    max_steps: usize,
    layers: Vec<ParsedLayer>,
    layer_index: BTreeMap<NodeId, usize>,
    chains: BTreeMap<ChainTargetKey, ParsedChain>,
    visited_reps: BTreeSet<NodeId>,
}

impl<'a> ParseCx<'a> {
    fn is_exclusive(&self, id: NodeId) -> bool {
        self.consumers.get(&id).copied().unwrap_or(0) == 1
    }

    fn walk_chain(&self, entry: PortRef, exit: PortRef) -> Option<Vec<(PortRef, NodeId)>> {
        let mut rev = Vec::new();
        let mut cur = exit;
        let mut seen = BTreeSet::new();
        for _ in 0..=self.max_steps {
            if cur == entry {
                rev.reverse();
                return Some(rev);
            }
            let PortRef::Node { id } = cur else {
                return None;
            };
            if !seen.insert(id) {
                return None;
            }
            let n = self.by_id.get(&id)?;
            let prev = *n.inputs.first()?;
            rev.push((prev, id));
            cur = prev;
        }
        None
    }

    fn parse_chain(
        &mut self,
        target: ChainTarget,
        entry: PortRef,
        exit: PortRef,
        exit_consumer: ChainExit,
        parent: Option<NodeId>,
        depth: u8,
    ) {
        let Some(steps) = self.walk_chain(entry, exit) else {
            return;
        };
        let mut item_ids = Vec::with_capacity(steps.len());
        for (idx, (prev, rep_id)) in steps.into_iter().enumerate() {
            if !self.visited_reps.insert(rep_id) {
                continue;
            }
            let Some(&node) = self.by_id.get(&rep_id) else {
                continue;
            };
            item_ids.push(rep_id);
            let parsed = self.classify_node(node, prev, target, idx, parent, depth);
            let has_group_sub = parsed
                .group_blank
                .zip(parsed.group_exit)
                .zip(parsed.group_exit_consumer);
            let is_pass_through = parsed.kind == LayerKind::PassThroughGroup;
            let pt_exit = parsed.group_exit;
            let pt_exit_consumer = parsed.group_exit_consumer;
            let clip_sub = parsed.clip_place.and_then(|lp| {
                if let Some(fx_id) = parsed.effects_node {
                    let fx_node = self.by_id.get(&fx_id)?;
                    let inner_top = fx_node.inputs.first().copied()?;
                    Some((
                        PortRef::Node { id: lp },
                        inner_top,
                        ChainExit::NodeInput {
                            node: fx_id,
                            port: 0,
                        },
                    ))
                } else {
                    let top = node.inputs.get(1).copied()?;
                    Some((
                        PortRef::Node { id: lp },
                        top,
                        ChainExit::NodeInput {
                            node: rep_id,
                            port: 1,
                        },
                    ))
                }
            });

            let layer_pos = self.layers.len();
            self.layers.push(parsed);
            self.layer_index.insert(rep_id, layer_pos);

            // 再帰：グループ子チェーン・クリッピング子チェーンを続けて解析する（深さは u8 飽和で安全上限）
            let next_depth = depth.saturating_add(1);
            if is_pass_through && let (Some(g_exit), Some(g_cons)) = (pt_exit, pt_exit_consumer) {
                self.parse_chain(
                    ChainTarget::Group(rep_id),
                    prev,
                    g_exit,
                    g_cons,
                    Some(rep_id),
                    next_depth,
                );
            } else if let Some(((g0, g_exit), g_cons)) = has_group_sub {
                self.parse_chain(
                    ChainTarget::Group(rep_id),
                    PortRef::Node { id: g0 },
                    g_exit,
                    g_cons,
                    Some(rep_id),
                    next_depth,
                );
            }
            if let Some((clip_entry, clip_exit, clip_cons)) = clip_sub {
                self.parse_chain(
                    ChainTarget::Clip(rep_id),
                    clip_entry,
                    clip_exit,
                    clip_cons,
                    Some(rep_id),
                    next_depth,
                );
            }
        }

        self.chains.insert(
            ChainTargetKey::from(target),
            ParsedChain {
                target,
                entry,
                exit,
                exit_consumer,
                items: item_ids,
            },
        );
    }

    fn classify_node(
        &self,
        node: &Node,
        prev: PortRef,
        chain: ChainTarget,
        index_in_chain: usize,
        parent: Option<NodeId>,
        depth: u8,
    ) -> ParsedLayer {
        let name = node.meta.as_ref().and_then(|m| m.name.clone());
        let locked = node.meta.as_ref().is_some_and(|m| m.locked);
        let role_hint = node.meta.as_ref().and_then(|m| m.role);

        if node.op != "layer.blend" {
            let mask_port = if matches!(node.op.as_str(), "mask.fill" | "mask.erase") {
                node.inputs.get(1).copied()
            } else {
                None
            };
            return ParsedLayer {
                id: node.id,
                kind: LayerKind::Adjustment,
                parent,
                chain,
                index_in_chain,
                prev,
                clipped: false,
                clipped_base: false,
                depth,
                name,
                locked,
                visible: node.enabled,
                mode: LayerMode::Blend(LayerBlendMode::Normal),
                opacity: 1.0,
                offset: IPoint { x: 0, y: 0 },
                offset_node: node.id,
                clip_blank: None,
                clip_place: None,
                branch_tail: None,
                branch_consumer: None,
                content_tail: None,
                content_consumer: None,
                group_blank: None,
                group_exit: None,
                group_exit_consumer: None,
                op_node: Some(node.id),
                op_name: Some(node.op.clone()),
                mask_port,
                resize_node: None,
                interpolation: None,
                transform_node: None,
                warp_node: None,
                liquify_node: None,
                has_branch_transform: false,
                paint_node: None,
                fixed_input: None,
                standalone: true,
                selection_transform: false,
                text_node: None,
                shape_node: None,
                effects_node: None,
                effects_enabled: false,
                effects_pad: None,
            };
        }

        let bp: BlendParams = serde_json::from_value(node.params.clone()).unwrap_or(BlendParams {
            mode: LayerBlendMode::Normal,
            opacity: 1.0,
            offset: IPoint { x: 0, y: 0 },
            composite: LayerComposite::Over,
        });
        let top_port = node.inputs.get(1).copied().unwrap_or(prev);
        let mask_port = node.inputs.get(2).copied();
        let clipped = bp.composite == LayerComposite::Atop;

        // 0. 選択範囲内画素の自由変形 1 単位ダイヤモンド（out = layer.blend(prev, F, mix, role=SelectionTransform)）
        //    通過グループや分離グループと誤分類せず 1 単位として扱う（docs/editing.md §24.5）。
        if bp.composite == LayerComposite::Mix && role_hint == Some(LayerRole::SelectionTransform) {
            let inner_transform =
                find_selection_transform_inner_node(self.by_id, top_port, prev, self.max_steps);
            return ParsedLayer {
                id: node.id,
                kind: LayerKind::Adjustment,
                parent,
                chain,
                index_in_chain,
                prev,
                clipped: false,
                clipped_base: false,
                depth,
                name,
                locked,
                visible: node.enabled,
                mode: LayerMode::Blend(LayerBlendMode::Normal),
                opacity: bp.opacity,
                offset: IPoint { x: 0, y: 0 },
                offset_node: node.id,
                clip_blank: None,
                clip_place: None,
                branch_tail: None,
                branch_consumer: None,
                content_tail: None,
                content_consumer: None,
                group_blank: None,
                group_exit: None,
                group_exit_consumer: None,
                op_node: inner_transform,
                op_name: Some("image.transform".into()),
                mask_port: None,
                resize_node: None,
                interpolation: None,
                transform_node: None,
                warp_node: None,
                liquify_node: None,
                has_branch_transform: false,
                paint_node: None,
                fixed_input: None,
                standalone: false,
                selection_transform: true,
                text_node: None,
                shape_node: None,
                effects_node: None,
                effects_enabled: false,
                effects_pad: None,
            };
        }

        // 1. 通過グループ（composite == "mix" かつ inputs[1] が prev へ辿り着く）
        if bp.composite == LayerComposite::Mix
            && (role_hint == Some(LayerRole::PassThroughGroup)
                || self.walk_chain(prev, top_port).is_some())
        {
            return ParsedLayer {
                id: node.id,
                kind: LayerKind::PassThroughGroup,
                parent,
                chain,
                index_in_chain,
                prev,
                clipped: false,
                clipped_base: false,
                depth,
                name,
                locked,
                visible: node.enabled,
                mode: LayerMode::PassThrough,
                opacity: bp.opacity,
                offset: IPoint { x: 0, y: 0 },
                offset_node: node.id,
                clip_blank: None,
                clip_place: None,
                branch_tail: None,
                branch_consumer: None,
                content_tail: None,
                content_consumer: None,
                group_blank: None,
                group_exit: Some(top_port),
                group_exit_consumer: Some(ChainExit::NodeInput {
                    node: node.id,
                    port: 1,
                }),
                op_node: None,
                op_name: None,
                mask_port,
                resize_node: None,
                interpolation: None,
                transform_node: None,
                warp_node: None,
                liquify_node: None,
                has_branch_transform: false,
                paint_node: None,
                fixed_input: None,
                standalone: false,
                selection_transform: false,
                text_node: None,
                shape_node: None,
                effects_node: None,
                effects_enabled: false,
                effects_pad: None,
            };
        }

        // 2. クリッピング基底（L0_place → atop... → [排他 layer.effects] → node）
        //    docs/editing.md §25.5：detect_clipped_base の前に node.inputs[1] 直前の排他 layer.effects（有効・無効とも）を剥離する。
        if bp.composite == LayerComposite::Over {
            let (peeled_fx, inner_top) = self.peel_exclusive_effects(top_port);
            if let Some(clip) = self.detect_clipped_base(inner_top, role_hint) {
                let l0_place = clip.place_node;
                let l0_branch = clip.l0_branch;
                let l0_role = l0_place.meta.as_ref().and_then(|m| m.role);
                let branch_info = self.inspect_branch(
                    l0_branch,
                    (l0_place.id, 1),
                    l0_role,
                    None, // ClippedBase の L0 は Adjustment/PassThrough 不可
                    false,
                );
                return ParsedLayer {
                    id: node.id,
                    kind: branch_info.kind,
                    parent,
                    chain,
                    index_in_chain,
                    prev,
                    clipped: false,
                    clipped_base: true,
                    depth,
                    name,
                    locked,
                    visible: node.enabled,
                    mode: LayerMode::Blend(bp.mode),
                    opacity: bp.opacity,
                    offset: clip.l0_offset,
                    offset_node: l0_place.id,
                    clip_blank: Some(clip.blank_id),
                    clip_place: Some(l0_place.id),
                    branch_tail: Some(l0_branch),
                    branch_consumer: Some((l0_place.id, 1)),
                    content_tail: Some(l0_branch),
                    content_consumer: Some((l0_place.id, 1)),
                    group_blank: branch_info.group_blank,
                    group_exit: branch_info.group_exit,
                    group_exit_consumer: branch_info.group_exit_consumer,
                    op_node: None,
                    op_name: None,
                    mask_port,
                    resize_node: branch_info.resize_node,
                    interpolation: branch_info.interpolation,
                    transform_node: branch_info.transform_node,
                    warp_node: branch_info.warp_node,
                    liquify_node: branch_info.liquify_node,
                    has_branch_transform: branch_info.has_branch_transform,
                    paint_node: branch_info.paint_node,
                    fixed_input: branch_info.fixed_input,
                    standalone: false,
                    selection_transform: false,
                    text_node: branch_info.text_node,
                    shape_node: branch_info.shape_node,
                    effects_node: peeled_fx.map(|f| f.node),
                    effects_enabled: peeled_fx.is_some_and(|f| f.enabled_active),
                    effects_pad: peeled_fx.and_then(|f| f.pad),
                };
            }
        }

        // 3. 通常レイヤー（分離グループ・調整ダイヤモンド・文字・図形・画素・画像）
        let branch_info = self.inspect_branch(top_port, (node.id, 1), role_hint, Some(prev), true);

        ParsedLayer {
            id: node.id,
            kind: branch_info.kind,
            parent,
            chain,
            index_in_chain,
            prev,
            clipped,
            clipped_base: false,
            depth,
            name,
            locked,
            visible: node.enabled,
            mode: LayerMode::Blend(bp.mode),
            opacity: bp.opacity,
            offset: if branch_info.kind == LayerKind::Adjustment {
                IPoint { x: 0, y: 0 }
            } else {
                bp.offset
            },
            offset_node: node.id,
            clip_blank: None,
            clip_place: None,
            branch_tail: if branch_info.kind == LayerKind::Adjustment {
                None
            } else {
                Some(top_port)
            },
            branch_consumer: if branch_info.kind == LayerKind::Adjustment {
                None
            } else {
                Some((node.id, 1))
            },
            content_tail: if branch_info.kind == LayerKind::Adjustment {
                None
            } else {
                Some(branch_info.content_tail.unwrap_or(top_port))
            },
            content_consumer: if branch_info.kind == LayerKind::Adjustment {
                None
            } else {
                Some(branch_info.content_consumer.unwrap_or((node.id, 1)))
            },
            group_blank: branch_info.group_blank,
            group_exit: branch_info.group_exit,
            group_exit_consumer: branch_info.group_exit_consumer,
            op_node: branch_info.op_node,
            op_name: branch_info.op_name,
            mask_port,
            resize_node: branch_info.resize_node,
            interpolation: branch_info.interpolation,
            transform_node: branch_info.transform_node,
            warp_node: branch_info.warp_node,
            liquify_node: branch_info.liquify_node,
            has_branch_transform: branch_info.has_branch_transform,
            paint_node: branch_info.paint_node,
            fixed_input: branch_info.fixed_input,
            standalone: false,
            selection_transform: false,
            text_node: branch_info.text_node,
            shape_node: branch_info.shape_node,
            effects_node: branch_info.effects_node,
            effects_enabled: branch_info.effects_enabled,
            effects_pad: branch_info.effects_pad,
        }
    }

    /// ブランチ末尾の排他 `layer.effects` ノード 1 個を有効・無効を問わず剥離する（M25 段 4。docs/editing.md §25.5）。
    fn peel_exclusive_effects(&self, port: PortRef) -> (Option<PeeledEffects>, PortRef) {
        if let PortRef::Node { id } = port
            && self.is_exclusive(id)
            && let Some(n) = self.by_id.get(&id)
            && n.op == "layer.effects"
            && let Some(&in0) = n.inputs.first()
        {
            let mut params: LayerEffectsParams =
                serde_json::from_value(n.params.clone()).unwrap_or_default();
            params.preview_pad = None;
            let enabled_active = n.enabled && params.has_active();
            let pad = if n.enabled {
                Some(effects_pad(&params))
            } else {
                None
            };
            return (
                Some(PeeledEffects {
                    node: id,
                    enabled_active,
                    pad,
                }),
                in0,
            );
        }
        (None, port)
    }

    fn detect_clipped_base(
        &self,
        top_port: PortRef,
        role_hint: Option<LayerRole>,
    ) -> Option<DetectedClippedBase<'a>> {
        let mut cur = top_port;
        let mut atop_count = 0usize;
        let mut seen = BTreeSet::new();
        for _ in 0..=self.max_steps {
            let PortRef::Node { id } = cur else {
                return None;
            };
            if !seen.insert(id) {
                return None;
            }
            let n = self.by_id.get(&id)?;
            if n.op != "layer.blend" {
                return None;
            }
            let bp: BlendParams = serde_json::from_value(n.params.clone()).ok()?;
            if bp.composite == LayerComposite::Atop {
                atop_count += 1;
                cur = *n.inputs.first()?;
                continue;
            }
            // atop を 1 つ以上辿った先（または ClippedBase ヒント付き）に L0_place = blend(B0, L0_branch, normal, 1.0, offset, over) があるか
            if (atop_count > 0 || role_hint == Some(LayerRole::ClippedBase))
                && bp.composite == LayerComposite::Over
                && let Some(PortRef::Node { id: b0_id }) = n.inputs.first().copied()
                && let Some(b0) = self.by_id.get(&b0_id)
                && b0.op == "image.blank"
                && let Some(&l0_branch) = n.inputs.get(1)
            {
                return Some(DetectedClippedBase {
                    blank_id: b0_id,
                    place_node: n,
                    l0_branch,
                    l0_offset: bp.offset,
                });
            }
            return None;
        }
        None
    }

    /// レイヤーの `inputs[1]` ブランチを解析して種類・末尾 `layer.effects`・変形チェーン・`paint`・グループ境界・固定素材を抽出する。
    fn inspect_branch(
        &self,
        top_port: PortRef,
        consumer: (NodeId, usize),
        role_hint: Option<LayerRole>,
        parent_prev: Option<PortRef>,
        peel_effects: bool,
    ) -> BranchInfo {
        // 調整レイヤー判定：ブランチが parent_prev へ繋がっている（かつ role_hint が別種でない）
        if let Some(prev) = parent_prev
            && top_port != prev
            && !matches!(
                role_hint,
                Some(
                    LayerRole::Pixel
                        | LayerRole::Image
                        | LayerRole::IsolatedGroup
                        | LayerRole::Text
                        | LayerRole::Shape
                )
            )
            && self.walk_chain(prev, top_port).is_some()
            && let PortRef::Node { id: op_id } = top_port
            && let Some(op_node) = self.by_id.get(&op_id)
        {
            return BranchInfo {
                kind: LayerKind::Adjustment,
                op_node: Some(op_id),
                op_name: Some(op_node.op.clone()),
                ..BranchInfo::default()
            };
        }

        // 0. ブランチ末尾の排他 `layer.effects`（有効・無効を問わず吸収）を先に剥離する（M25 段 4。docs/editing.md §25.5）
        let (peeled_fx, content_tail, content_consumer) = if peel_effects {
            let (fx, inner) = self.peel_exclusive_effects(top_port);
            let cons = if let Some(f) = fx {
                (f.node, 0)
            } else {
                consumer
            };
            (fx, inner, cons)
        } else {
            (None, top_port, consumer)
        };
        let effects_node = peeled_fx.map(|f| f.node);
        let effects_enabled = peeled_fx.is_some_and(|f| f.enabled_active);
        let effects_pad = peeled_fx.and_then(|f| f.pad);

        // 1. ブランチ末尾（layer.effects の上流）の有効・排他な変形チェーン（image.resize / image.transform / image.warp / image.liquify の連続）を
        //    すべて剥離して `group_exit` を決定する（M24 段 4・M25 段 4）。
        let mut resize_node = None;
        let mut interpolation = None;
        let mut transform_node = None;
        let mut warp_node = None;
        let mut liquify_node = None;
        let mut after_transforms = content_tail;
        let mut after_transforms_consumer = ChainExit::NodeInput {
            node: content_consumer.0,
            port: content_consumer.1,
        };
        let mut peeled_any = false;
        let mut peel_seen = BTreeSet::new();
        for step in 0..=self.max_steps {
            let PortRef::Node { id } = after_transforms else {
                break;
            };
            if !peel_seen.insert(id) {
                break;
            }
            let Some(n) = self.by_id.get(&id) else {
                break;
            };
            let is_transform_op = matches!(
                n.op.as_str(),
                "image.resize" | "image.transform" | "image.warp" | "image.liquify"
            );
            if !is_transform_op || !n.enabled || !self.is_exclusive(id) {
                break;
            }
            let Some(&in0) = n.inputs.first() else {
                break;
            };
            if step == 0 {
                match n.op.as_str() {
                    "image.resize" => {
                        resize_node = Some(id);
                        interpolation = serde_json::from_value::<ResizeParams>(n.params.clone())
                            .ok()
                            .map(|p| match p.filter {
                                ResizeFilter::Nearest => LayerInterpolation::Nearest,
                                ResizeFilter::Lanczos3
                                | ResizeFilter::Bilinear
                                | ResizeFilter::Box => LayerInterpolation::Smooth,
                            });
                    }
                    "image.transform" => transform_node = Some(id),
                    "image.warp" => warp_node = Some(id),
                    "image.liquify" => liquify_node = Some(id),
                    _ => {}
                }
            }
            peeled_any = true;
            after_transforms = in0;
            after_transforms_consumer = ChainExit::NodeInput { node: id, port: 0 };
        }

        // `paint_node` は `layer.effects` の上流末尾（content_tail）を検査する
        let paint_node = if let PortRef::Node { id } = content_tail
            && let Some(n) = self.by_id.get(&id)
            && n.op == "paint.actions"
            && n.enabled
            && self.is_exclusive(id)
        {
            Some(id)
        } else {
            None
        };

        // 2. ブランチの入力 0 を辿ってルート（text.render / shape.render / image.blank / Input スロット）と途中の layer.blend 有無を調べる
        let mut cur = after_transforms;
        let mut saw_blend = false;
        let mut text_root: Option<NodeId> = None;
        let mut shape_root: Option<NodeId> = None;
        let mut blank_root: Option<NodeId> = None;
        let mut input_root: Option<InputId> = None;
        let mut seen = BTreeSet::new();
        for _ in 0..=self.max_steps {
            match cur {
                PortRef::Input { id } => {
                    input_root = Some(id);
                    break;
                }
                PortRef::Node { id } => {
                    if !seen.insert(id) {
                        break;
                    }
                    let Some(n) = self.by_id.get(&id) else {
                        break;
                    };
                    if n.op == "text.render" {
                        text_root = Some(id);
                        break;
                    }
                    if n.op == "shape.render" {
                        shape_root = Some(id);
                        break;
                    }
                    if n.op == "image.blank" {
                        blank_root = Some(id);
                        break;
                    }
                    if n.op == "layer.blend"
                        && n.meta.as_ref().and_then(|m| m.role)
                            != Some(LayerRole::SelectionTransform)
                    {
                        saw_blend = true;
                    }
                    match n.inputs.first().copied() {
                        Some(p) => cur = p,
                        None => break,
                    }
                }
            }
        }

        // 文字レイヤー判定（text.render 起点）
        if let Some(tid) = text_root {
            return BranchInfo {
                kind: LayerKind::Text,
                content_tail: Some(content_tail),
                content_consumer: Some(content_consumer),
                resize_node,
                interpolation,
                transform_node,
                warp_node,
                liquify_node,
                has_branch_transform: peeled_any,
                text_node: Some(tid),
                effects_node,
                effects_enabled,
                effects_pad,
                ..BranchInfo::default()
            };
        }

        // 図形レイヤー判定（shape.render 起点）
        if let Some(sid) = shape_root {
            return BranchInfo {
                kind: LayerKind::Shape,
                content_tail: Some(content_tail),
                content_consumer: Some(content_consumer),
                resize_node,
                interpolation,
                transform_node,
                warp_node,
                liquify_node,
                has_branch_transform: peeled_any,
                shape_node: Some(sid),
                effects_node,
                effects_enabled,
                effects_pad,
                ..BranchInfo::default()
            };
        }

        // 分離グループ判定：明示 role_hint == IsolatedGroup かつ blank_root あり、または blank_root 上に子 layer.blend あり
        if let Some(g0) = blank_root
            && (role_hint == Some(LayerRole::IsolatedGroup) || saw_blend)
        {
            return BranchInfo {
                kind: LayerKind::IsolatedGroup,
                content_tail: Some(content_tail),
                content_consumer: Some(content_consumer),
                group_blank: Some(g0),
                group_exit: Some(after_transforms),
                group_exit_consumer: Some(after_transforms_consumer),
                resize_node,
                interpolation,
                transform_node,
                warp_node,
                liquify_node,
                has_branch_transform: peeled_any,
                effects_node,
                effects_enabled,
                effects_pad,
                ..BranchInfo::default()
            };
        }

        // 画素レイヤー判定：role_hint == Pixel（結合後の固定素材由来を含む）または blank_root あり
        if role_hint == Some(LayerRole::Pixel) || blank_root.is_some() {
            return BranchInfo {
                kind: LayerKind::Pixel,
                content_tail: Some(content_tail),
                content_consumer: Some(content_consumer),
                resize_node,
                interpolation,
                transform_node,
                warp_node,
                liquify_node,
                has_branch_transform: peeled_any,
                paint_node,
                fixed_input: input_root,
                effects_node,
                effects_enabled,
                effects_pad,
                ..BranchInfo::default()
            };
        }

        // 画像レイヤー（固定素材または追加主入力。M23 段 4 で非破壊描画 paint_node を保持）
        BranchInfo {
            kind: LayerKind::Image,
            content_tail: Some(content_tail),
            content_consumer: Some(content_consumer),
            resize_node,
            interpolation,
            transform_node,
            warp_node,
            liquify_node,
            has_branch_transform: peeled_any,
            paint_node,
            fixed_input: input_root,
            effects_node,
            effects_enabled,
            effects_pad,
            ..BranchInfo::default()
        }
    }
}

#[derive(Clone, Copy)]
struct PeeledEffects {
    node: NodeId,
    enabled_active: bool,
    pad: Option<[u32; 4]>,
}

struct DetectedClippedBase<'a> {
    blank_id: NodeId,
    place_node: &'a Node,
    l0_branch: PortRef,
    l0_offset: IPoint,
}

#[derive(Default)]
struct BranchInfo {
    kind: LayerKind,
    content_tail: Option<PortRef>,
    content_consumer: Option<(NodeId, usize)>,
    group_blank: Option<NodeId>,
    group_exit: Option<PortRef>,
    group_exit_consumer: Option<ChainExit>,
    op_node: Option<NodeId>,
    op_name: Option<String>,
    resize_node: Option<NodeId>,
    interpolation: Option<LayerInterpolation>,
    transform_node: Option<NodeId>,
    warp_node: Option<NodeId>,
    liquify_node: Option<NodeId>,
    has_branch_transform: bool,
    paint_node: Option<NodeId>,
    fixed_input: Option<InputId>,
    text_node: Option<NodeId>,
    shape_node: Option<NodeId>,
    effects_node: Option<NodeId>,
    effects_enabled: bool,
    effects_pad: Option<[u32; 4]>,
}

/// 1 つのレイヤー単位が排他所有するノード集合と、`prev` を参照する入口ポート群。
#[derive(Debug, Clone)]
pub(super) struct LayerUnit {
    pub(super) rep: NodeId,
    #[allow(dead_code)]
    pub(super) prev: PortRef,
    pub(super) nodes: BTreeSet<NodeId>,
    pub(super) entry_ports: Vec<(NodeId, usize)>,
}

/// グラフ `g` 内のレイヤー `layer` の排他所有ノード集合と `entry_ports` を抽出し、
/// 単位外から内部ノード（`rep` 以外）が共有参照されていないことを検証する。
pub(super) fn extract_unit(
    g: &Graph,
    parsed: &ParsedTree,
    layer: &ParsedLayer,
) -> Result<LayerUnit, EditorError> {
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let mut nodes = BTreeSet::new();
    let mut stack = vec![layer.id];
    while let Some(id) = stack.pop() {
        if !nodes.insert(id) {
            continue;
        }
        let Some(n) = by_id.get(&id) else {
            return Err(EditorError::Failed(format!(
                "レイヤーノード {} が見つかりません",
                id.0
            )));
        };
        for &port in &n.inputs {
            if port == layer.prev {
                continue;
            }
            if let PortRef::Node { id: dep } = port
                && !nodes.contains(&dep)
            {
                stack.push(dep);
            }
        }
    }

    // 内部ノード（rep 以外）が単位外のノードや出力から共有参照されていないか検証
    for n in &g.nodes {
        if nodes.contains(&n.id) {
            continue;
        }
        for &p in &n.inputs {
            if let PortRef::Node { id } = p
                && id != layer.id
                && nodes.contains(&id)
            {
                return Err(EditorError::Invalid {
                    message: format!(
                        "レイヤー {} の内部ノード {} が他のノード {} から共有されているため操作できません",
                        layer.id.0, id.0, n.id.0
                    ),
                    issues: Vec::new(),
                });
            }
        }
    }
    for out in &g.outputs {
        if let PortRef::Node { id } = out.from
            && id != layer.id
            && nodes.contains(&id)
        {
            return Err(EditorError::Invalid {
                message: format!(
                    "レイヤー {} の内部ノード {} が出力から直接参照されているため操作できません",
                    layer.id.0, id.0
                ),
                issues: Vec::new(),
            });
        }
    }

    // `entry_ports` は「下流チェーン（`layer.prev`）を受け取るチェーン入口ポートと、マスクブランチ内の `prev` 参照」のみを集め、
    // 画素／画像／分離グループ／クリッピング基底の内容ブランチ（`inputs[1]` 側サブツリー）にある `PortRef::Input` は
    // たまたま `layer.prev` と同じ `InputId`（平坦化後の一時固定素材など）でも絶対に張り替えない。
    let mut entry_set = BTreeSet::new();
    let mut visited_layers = BTreeSet::new();
    collect_layer_entry_ports(
        parsed,
        &by_id,
        &nodes,
        layer,
        layer.prev,
        &mut visited_layers,
        &mut entry_set,
    );
    let entry_ports: Vec<(NodeId, usize)> = entry_set.into_iter().collect();

    Ok(LayerUnit {
        rep: layer.id,
        prev: layer.prev,
        nodes,
        entry_ports,
    })
}

/// 単位所有ノード集合 `nodes` に収まる部分木 `root` 内で `target_prev` を参照する入力ポートを収集する。
fn collect_subtree_entry_ports(
    by_id: &BTreeMap<NodeId, &Node>,
    nodes: &BTreeSet<NodeId>,
    root: PortRef,
    target_prev: PortRef,
    parent_slot: (NodeId, usize),
    out: &mut BTreeSet<(NodeId, usize)>,
) {
    if root == target_prev {
        out.insert(parent_slot);
        return;
    }
    let PortRef::Node { id: start } = root else {
        return;
    };
    if !nodes.contains(&start) {
        return;
    }
    let mut seen = BTreeSet::new();
    let mut stack = vec![start];
    while let Some(nid) = stack.pop() {
        if !seen.insert(nid) {
            continue;
        }
        let Some(n) = by_id.get(&nid) else {
            continue;
        };
        for (k, &p) in n.inputs.iter().enumerate() {
            if p == target_prev {
                out.insert((nid, k));
            } else if let PortRef::Node { id: dep } = p
                && nodes.contains(&dep)
            {
                stack.push(dep);
            }
        }
    }
}

/// レイヤー構造に沿って「チェーン入口とマスクブランチの `target_prev` 参照」だけを再帰的に収集する。
/// 画素・画像・分離グループ・クリッピング土台の内容ブランチ（`inputs[1]` サブツリー）は全面除外する。
fn collect_layer_entry_ports(
    parsed: &ParsedTree,
    by_id: &BTreeMap<NodeId, &Node>,
    nodes: &BTreeSet<NodeId>,
    layer: &ParsedLayer,
    target_prev: PortRef,
    visited_layers: &mut BTreeSet<NodeId>,
    out: &mut BTreeSet<(NodeId, usize)>,
) {
    if !visited_layers.insert(layer.id) {
        return;
    }
    let Some(n) = by_id.get(&layer.id) else {
        return;
    };
    if layer.standalone {
        for (k, &p) in n.inputs.iter().enumerate() {
            collect_subtree_entry_ports(by_id, nodes, p, target_prev, (layer.id, k), out);
        }
        return;
    }

    // 外側 `layer.blend` の入力 0（下地チェーン入口）と入力 2（マスクブランチ）
    if n.inputs.first() == Some(&target_prev) {
        out.insert((layer.id, 0));
    }
    if let Some(mp) = layer.mask_port {
        collect_subtree_entry_ports(by_id, nodes, mp, target_prev, (layer.id, 2), out);
    }

    if layer.clipped_base {
        // 土台 `L0_place` の内容ブランチ（`inputs[1]`）は全面除外し、クリップ子の構造のみ再帰走査する
        if let Some(ch) = parsed.chain(ChainTarget::Clip(layer.id)) {
            for &cid in &ch.items {
                if let Some(child) = parsed.layer(cid) {
                    collect_layer_entry_ports(
                        parsed,
                        by_id,
                        nodes,
                        child,
                        target_prev,
                        visited_layers,
                        out,
                    );
                }
            }
        }
        return;
    }

    match layer.kind {
        LayerKind::Pixel
        | LayerKind::Image
        | LayerKind::IsolatedGroup
        | LayerKind::Text
        | LayerKind::Shape => {
            // 内容ブランチ（`inputs[1]` サブツリー）は固定素材／フォント／図形／独立下地でありチェーン入口ではないため全面除外
        }
        LayerKind::Adjustment => {
            if let Some(&top) = n.inputs.get(1) {
                collect_subtree_entry_ports(by_id, nodes, top, target_prev, (layer.id, 1), out);
            }
        }
        LayerKind::PassThroughGroup => {
            if let Some(ch) = parsed.chain(ChainTarget::Group(layer.id)) {
                if ch.items.is_empty() {
                    if n.inputs.get(1) == Some(&target_prev) {
                        out.insert((layer.id, 1));
                    }
                } else {
                    for &cid in &ch.items {
                        if let Some(child) = parsed.layer(cid) {
                            collect_layer_entry_ports(
                                parsed,
                                by_id,
                                nodes,
                                child,
                                target_prev,
                                visited_layers,
                                out,
                            );
                        }
                    }
                }
            }
        }
    }
}

/// グラフから未到達（出力 0 から到達できない）ノードと、未参照の非 `Primary` 入力スロットを取り除く。
pub(in crate::edit) fn prune_unreachable(g: &mut Graph, output: OutputId) {
    let by_id: BTreeMap<NodeId, Vec<PortRef>> =
        g.nodes.iter().map(|n| (n.id, n.inputs.clone())).collect();
    let mut keep_nodes = BTreeSet::new();
    let mut keep_inputs = BTreeSet::new();
    let mut stack = Vec::new();
    for out in &g.outputs {
        if out.id == output || g.outputs.len() > 1 {
            match out.from {
                PortRef::Node { id } => stack.push(id),
                PortRef::Input { id } => {
                    keep_inputs.insert(id);
                }
            }
        }
    }
    while let Some(id) = stack.pop() {
        if !keep_nodes.insert(id) {
            continue;
        }
        if let Some(ins) = by_id.get(&id) {
            for &p in ins {
                match p {
                    PortRef::Node { id: dep } => stack.push(dep),
                    PortRef::Input { id: in_id } => {
                        keep_inputs.insert(in_id);
                    }
                }
            }
        }
    }
    g.nodes.retain(|n| keep_nodes.contains(&n.id));
    g.inputs = kura_engine::doc::retain_used_inputs(&g.inputs, &keep_inputs);
}
