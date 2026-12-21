//! 文書グラフからの [`LayerTree`] 解析・[`ChainTarget`] 解決・単位所有ノード抽出（M22 段 2。docs/editing.md §22.3）。

use std::collections::{BTreeMap, BTreeSet};

use kura_engine::doc::{Graph, InputId, LayerRole, Node, NodeId, OutputId, PortRef};
use kura_engine::geom::IPoint;
use kura_engine::ops::image::resize::{ResizeFilter, ResizeParams};
use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
use kura_engine::session::Snapshot;
use kura_engine::value::PixelFormat;
use kura_engine::{Plan, Shape};

use super::{ChainTarget, LayerInterpolation, LayerKind, LayerMode, LayerSummary, LayerTree};
use crate::edit::editor::EditorError;
use crate::edit::editor::view::shape_size;

/// 鎖の出口の接続先（親出力または親合流ノードの入力ポート）。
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
    /// 画素／画像／分離グループの枝出力ポートと、それを受ける `(ノード, ポート添字)`。
    pub(in crate::edit) branch_tail: Option<PortRef>,
    pub(super) branch_consumer: Option<(NodeId, usize)>,
    /// 分離グループの底にある `image.blank` ノード ID。
    pub(super) group_blank: Option<NodeId>,
    /// グループ出口（`image.resize` が付いていればその手前）のポートと接続先。
    pub(super) group_exit: Option<PortRef>,
    pub(super) group_exit_consumer: Option<ChainExit>,
    /// 調整・効果の代表操作ノード ID。
    pub(super) op_node: Option<NodeId>,
    pub(in crate::edit) op_name: Option<String>,
    /// マスク入力ポート（`layer.blend` の 2 または `mask.fill`/`mask.erase` の 1）。
    pub(in crate::edit) mask_port: Option<PortRef>,
    /// 枝末尾の有効・排他 `image.resize` ノード ID と補間種別。
    pub(in crate::edit) resize_node: Option<NodeId>,
    pub(super) interpolation: Option<LayerInterpolation>,
    /// 画素・画像レイヤー枝末尾の有効・排他 `paint.actions` ノード ID。
    pub(super) paint_node: Option<NodeId>,
    /// 枝の根にある固定素材（または追加主入力）スロット ID。
    pub(super) fixed_input: Option<InputId>,
    /// 既存 M19/M21 の非 `layer.blend` 単独操作か。
    pub(in crate::edit) standalone: bool,
}

/// 1 本の鎖の解析結果。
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
    /// 親背骨の真の根（`Input(0)`・展開済み `image.blank`・平坦化済み固定素材等）。`root_paint_node` とは厳密分離する。
    pub(in crate::edit) root_input: PortRef,
    /// 真の根 `root_input` の直後に接続された単一入力 `paint.actions`（有効・無効を問わず吸収。M23 段 4）。
    /// 背景の上に調整レイヤーや通過グループがあると `consumers >= 2` になるため排他条件は課さない。
    pub(in crate::edit) root_paint_node: Option<NodeId>,
    /// `root_paint_node` が有効（`enabled == true`）か。`root_paint_node` が `None` のときは `false`。
    pub(in crate::edit) root_paint_enabled: bool,
    pub(in crate::edit) layers: Vec<ParsedLayer>,
    pub(super) by_id: BTreeMap<NodeId, usize>,
    pub(super) chains: BTreeMap<ChainTargetKey, ParsedChain>,
}

/// `ChainTarget` を `BTreeMap` の鍵にするための順序付きキー。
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
    /// `root_paint_node` が有効ならその出力、無効化または不在なら真の根 `root_input` を返す。
    pub(in crate::edit) fn root_effective_entry(&self) -> PortRef {
        if self.root_paint_enabled {
            self.root_paint_node
                .map_or(self.root_input, |id| PortRef::Node { id })
        } else {
            self.root_input
        }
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

    /// `root` を根とする部分木の相対最大深さ（葉は 0、子を持つグループ／クリッピング基底は `1 + max(child)`）。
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

    /// `target` の鎖へ直接置かれる子の深さ（`Root` → 0、`Group(g)` / `Clip(b)` → `parent.depth + 1`）。
    pub(super) fn child_depth_of(&self, target: ChainTarget) -> Option<usize> {
        match target {
            ChainTarget::Root => Some(0),
            ChainTarget::Group(id) | ChainTarget::Clip(id) => {
                self.layer(id).map(|l| usize::from(l.depth) + 1)
            }
        }
    }

    /// レイヤーの `Root` 鎖上の最上位祖先 ID を返す（`Root` 直下なら自身）。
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
    // その直後に接続された単一入力 `paint.actions`（有効・無効を問わず背景へ吸収）を特定。
    // `ChainTarget::Root.entry` は有効・無効によらず常に `root_paint_node` 出口とし、無効化時の偽調整行化・MergeDown 破壊を防ぐ。
    let root_input = find_root_entry(&by_id, out_spec.from, g.nodes.len())?;
    let (root_paint_node, root_paint_enabled) =
        match detect_root_paint_node(&by_id, root_input, out_spec.from, g.nodes.len()) {
            Some((id, enabled)) => (Some(id), enabled),
            None => (None, false),
        };
    let root_chain_entry = root_paint_node.map_or(root_input, |id| PortRef::Node { id });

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
        root_paint_node,
        root_paint_enabled,
        layers: ctx.layers,
        by_id: ctx.layer_index,
        chains: ctx.chains,
    })
}

/// 公開用の [`LayerTree`] を `Plan`・入力形・`Snapshot` から組む（画像ビュー情報に載せる用）。
pub(crate) fn build_layer_tree(
    plan: &Plan,
    shapes: &BTreeMap<InputId, Shape>,
    snap: &Snapshot,
    output: OutputId,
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

    let layers = parsed
        .layers
        .iter()
        .map(|l| {
            // バウンディングボックス用の等倍寸法および枝出力画素形式：画素／画像／分離グループは枝出力、その他は代表ノード出力
            let dim_port = l.branch_tail.unwrap_or(PortRef::Node { id: l.id });
            let dims = port_exact_dims(plan, shapes, dim_port);
            let format = port_pixel_format(plan, shapes, dim_port).and_then(pixel_format_name);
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
                resize_node: l.resize_node,
                interpolation: l.interpolation,
                paint_node: l.paint_node,
                fixed_input: l.fixed_input,
                standalone: l.standalone,
            }
        })
        .collect();

    let root_fmt = port_pixel_format(plan, shapes, parsed.root_input);
    let root_has_alpha = root_fmt.is_some_and(PixelFormat::has_alpha);
    let root_format = root_fmt.and_then(pixel_format_name);

    Some(LayerTree {
        root_input: parsed.root_input,
        root_paint_node: parsed.root_paint_node,
        root_has_alpha,
        root_format,
        canvas,
        layers,
    })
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

fn port_exact_dims(
    plan: &Plan,
    shapes: &BTreeMap<InputId, Shape>,
    port: PortRef,
) -> Option<(u64, u64)> {
    let shape = match port {
        PortRef::Node { id } => plan.node_shape(id)?,
        PortRef::Input { id } => shapes.get(&id).copied()?,
    };
    match shape {
        Shape::Image { w, h, .. } | Shape::Frames { w, h, .. } => Some((w.max(), h.max())),
        Shape::Audio { .. } => None,
    }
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

/// 真の根 `root_input` の直後に接続された単一入力 `paint.actions` を有効・無効を問わず検出する（M23 段 4）。
/// 背景の上に調整レイヤーや通過グループがあると `consumers >= 2` になるため排他条件は課さず、
/// 無効化時も独立調整行へ分裂させないため `(id, n.enabled)` を返す。
fn detect_root_paint_node(
    by_id: &BTreeMap<NodeId, &Node>,
    root_input: PortRef,
    exit: PortRef,
    max_nodes: usize,
) -> Option<(NodeId, bool)> {
    let mut cur = exit;
    let mut seen = BTreeSet::new();
    for _ in 0..=max_nodes {
        if cur == root_input {
            return None;
        }
        let PortRef::Node { id } = cur else {
            return None;
        };
        if !seen.insert(id) {
            return None;
        }
        let n = by_id.get(&id)?;
        let prev = *n.inputs.first()?;
        if prev == root_input {
            return (n.op == "paint.actions" && n.inputs.len() == 1).then_some((id, n.enabled));
        }
        cur = prev;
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
                let top = node.inputs.get(1).copied()?;
                Some((
                    PortRef::Node { id: lp },
                    top,
                    ChainExit::NodeInput {
                        node: rep_id,
                        port: 1,
                    },
                ))
            });

            let layer_pos = self.layers.len();
            self.layers.push(parsed);
            self.layer_index.insert(rep_id, layer_pos);

            // 再帰：グループ子鎖・クリッピング子鎖を続けて解析する（深さは u8 飽和で安全上限）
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
                group_blank: None,
                group_exit: None,
                group_exit_consumer: None,
                op_node: Some(node.id),
                op_name: Some(node.op.clone()),
                mask_port,
                resize_node: None,
                interpolation: None,
                paint_node: None,
                fixed_input: None,
                standalone: true,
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
                paint_node: None,
                fixed_input: None,
                standalone: false,
            };
        }

        // 2. クリッピング基底（L0_place → atop... → node）
        if bp.composite == LayerComposite::Over
            && let Some(clip) = self.detect_clipped_base(top_port, role_hint)
        {
            let l0_place = clip.place_node;
            let l0_branch = clip.l0_branch;
            let l0_role = l0_place.meta.as_ref().and_then(|m| m.role);
            let branch_info = self.inspect_branch(
                l0_branch,
                (l0_place.id, 1),
                l0_role,
                None, // ClippedBase の L0 は Adjustment/PassThrough 不可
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
                group_blank: branch_info.group_blank,
                group_exit: branch_info.group_exit,
                group_exit_consumer: branch_info.group_exit_consumer,
                op_node: None,
                op_name: None,
                mask_port,
                resize_node: branch_info.resize_node,
                interpolation: branch_info.interpolation,
                paint_node: branch_info.paint_node,
                fixed_input: branch_info.fixed_input,
                standalone: false,
            };
        }

        // 3. 通常レイヤー（分離グループ・調整ダイヤモンド・画素・画像）
        let branch_info = self.inspect_branch(top_port, (node.id, 1), role_hint, Some(prev));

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
            group_blank: branch_info.group_blank,
            group_exit: branch_info.group_exit,
            group_exit_consumer: branch_info.group_exit_consumer,
            op_node: branch_info.op_node,
            op_name: branch_info.op_name,
            mask_port,
            resize_node: branch_info.resize_node,
            interpolation: branch_info.interpolation,
            paint_node: branch_info.paint_node,
            fixed_input: branch_info.fixed_input,
            standalone: false,
        }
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

    /// レイヤーの `inputs[1]` 枝を解析して種類・末尾 `resize`/`paint`・グループ境界・固定素材を抽出する。
    fn inspect_branch(
        &self,
        top_port: PortRef,
        consumer: (NodeId, usize),
        role_hint: Option<LayerRole>,
        parent_prev: Option<PortRef>,
    ) -> BranchInfo {
        // 調整レイヤー判定：枝が parent_prev へ繋がっている（かつ role_hint が別種でない）
        if let Some(prev) = parent_prev
            && top_port != prev
            && !matches!(
                role_hint,
                Some(LayerRole::Pixel | LayerRole::Image | LayerRole::IsolatedGroup)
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

        // 枝末尾の有効・排他 `image.resize` または `paint.actions` を確認
        let (resize_node, interpolation, after_resize, after_resize_consumer) =
            if let PortRef::Node { id } = top_port
                && let Some(n) = self.by_id.get(&id)
                && n.op == "image.resize"
                && n.enabled
                && self.is_exclusive(id)
                && let Some(&in0) = n.inputs.first()
            {
                let interp = serde_json::from_value::<ResizeParams>(n.params.clone())
                    .ok()
                    .map(|p| match p.filter {
                        ResizeFilter::Nearest => LayerInterpolation::Nearest,
                        ResizeFilter::Lanczos3 | ResizeFilter::Bilinear | ResizeFilter::Box => {
                            LayerInterpolation::Smooth
                        }
                    });
                (
                    Some(id),
                    interp,
                    in0,
                    ChainExit::NodeInput { node: id, port: 0 },
                )
            } else {
                (
                    None,
                    None,
                    top_port,
                    ChainExit::NodeInput {
                        node: consumer.0,
                        port: consumer.1,
                    },
                )
            };

        let paint_node = if let PortRef::Node { id } = top_port
            && let Some(n) = self.by_id.get(&id)
            && n.op == "paint.actions"
            && n.enabled
            && self.is_exclusive(id)
        {
            Some(id)
        } else {
            None
        };

        // 枝の入力 0 を辿って根（image.blank か Input スロット）と途中の layer.blend 有無を調べる
        let mut cur = after_resize;
        let mut saw_blend = false;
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
                    if n.op == "image.blank" {
                        blank_root = Some(id);
                        break;
                    }
                    if n.op == "layer.blend" {
                        saw_blend = true;
                    }
                    match n.inputs.first().copied() {
                        Some(p) => cur = p,
                        None => break,
                    }
                }
            }
        }

        // 分離グループ判定：明示 role_hint == IsolatedGroup かつ blank_root あり、または blank_root 上に子 layer.blend あり
        if let Some(g0) = blank_root
            && (role_hint == Some(LayerRole::IsolatedGroup) || saw_blend)
        {
            return BranchInfo {
                kind: LayerKind::IsolatedGroup,
                group_blank: Some(g0),
                group_exit: Some(after_resize),
                group_exit_consumer: Some(after_resize_consumer),
                resize_node,
                interpolation,
                ..BranchInfo::default()
            };
        }

        // 画素レイヤー判定：role_hint == Pixel（結合後の固定素材由来を含む）または blank_root あり
        if role_hint == Some(LayerRole::Pixel) || blank_root.is_some() {
            return BranchInfo {
                kind: LayerKind::Pixel,
                resize_node,
                interpolation,
                paint_node,
                fixed_input: input_root,
                ..BranchInfo::default()
            };
        }

        // 画像レイヤー（固定素材または追加主入力。M23 段 4 で非破壊描画 paint_node を保持）
        BranchInfo {
            kind: LayerKind::Image,
            resize_node,
            interpolation,
            paint_node,
            fixed_input: input_root,
            ..BranchInfo::default()
        }
    }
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
    group_blank: Option<NodeId>,
    group_exit: Option<PortRef>,
    group_exit_consumer: Option<ChainExit>,
    op_node: Option<NodeId>,
    op_name: Option<String>,
    resize_node: Option<NodeId>,
    interpolation: Option<LayerInterpolation>,
    paint_node: Option<NodeId>,
    fixed_input: Option<InputId>,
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

    // `entry_ports` は「下流鎖（`layer.prev`）を受け取る鎖入口ポートと、マスク枝内の `prev` 参照」のみを集め、
    // 画素／画像／分離グループ／クリッピング基底の内容枝（`inputs[1]` 側サブツリー）にある `PortRef::Input` は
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

/// レイヤー構造に沿って「鎖入口とマスク枝の `target_prev` 参照」だけを再帰的に収集する。
/// 画素・画像・分離グループ・クリッピング土台の内容枝（`inputs[1]` サブツリー）は全面除外する。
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

    // 外側 `layer.blend` の入力 0（下地鎖入口）と入力 2（マスク枝）
    if n.inputs.first() == Some(&target_prev) {
        out.insert((layer.id, 0));
    }
    if let Some(mp) = layer.mask_port {
        collect_subtree_entry_ports(by_id, nodes, mp, target_prev, (layer.id, 2), out);
    }

    if layer.clipped_base {
        // 土台 `L0_place` の内容枝（`inputs[1]`）は全面除外し、クリップ子の構造のみ再帰走査する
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
        LayerKind::Pixel | LayerKind::Image | LayerKind::IsolatedGroup => {
            // 内容枝（`inputs[1]` サブツリー）は固定素材／独立下地であり鎖入口ではないため全面除外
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
