//! PSD・1 コマ Aseprite のレイヤー構造を Kura のメインチェーン・ブランチ DAG（§22.3 標準形）へ展開する
//! （M22 段 3。docs/editing.md §22.4・§17 E74）。
//!
//! - 各画像レイヤーは元ファイル自身を [`DecodeOptions::layer`] で指す [`InputRole::Primary`] スロットとして
//!   展開し、コピー増や固定素材ブロブ複製を作らない。
//! - 空矩形の画素レイヤーは `image.blank`（`Tile::Zero`・ヒープ 0 B）の `Pixel` レイヤーとして展開し、
//!   名前・階層・可視・マスク・クリッピング構造を保ったままそのまま描画可能にする。
//! - クリッピング（`clipping == 1`）は §22.3 の座標不変条件（疎なキャンバス `B0` ＋ `L0_place` ＋ `atop` 子チェーン）へ
//!   正規化し、先頭孤立や通過グループ直後の不正クリッピングは通常 `over` へ安全フォールバックする。
//! - アクティブな PSD ユーザーマスク（`-2`）は `Primary(Mask)` → 恒等 `mask.refine(0, 0, false)`（O(1) 共有）
//!   経由で `layer.blend.inputs[2]` へ接続し、M21 マスクタブの拡張・ぼかし・反転・ブラシ修正とシームレスに連動させる。

use std::path::Path;

use kura_engine::Limits;
use kura_engine::codec::aseprite::{self, AsepriteTreeNode};
use kura_engine::codec::psd::{self, PsdMaskInfo, PsdTreeNode};
use kura_engine::digest::canonical_json;
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, LayerChannel,
    LayerDecode, LayerRole, MAX_DOC_BYTES, Node, NodeId, NodeMeta, OutputId, OutputSpec, PortRef,
    RULES, SCHEMA,
};
use kura_engine::geom::IPoint;
use kura_engine::ops::image::blank::BlankParams;
use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
use kura_engine::ops::mask::refine::RefineParams;
use kura_engine::value::PixelFormat;

use super::MAX_LAYER_DEPTH;
use crate::edit::editor::EditorError;

/// レイヤー展開読み込み時に検出した未対応要素の警告 1 件（M22 段 3。docs/editing.md §22.4）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerImportWarning {
    /// 未対応要素の種別コード（`textLayer`・`smartObject`・`vectorMask`・`layerEffects`・
    /// `adjustmentOrFillLayer`・`blendMode`・`otherAttribute`）。
    pub kind: String,
    /// 対象レイヤー名（文書全体に関わる場合は `None`）。
    pub layer_name: Option<String>,
    /// 利用者向けの日本語説明。
    pub message: String,
}

/// エディタ初回展開の結果（§22.3 標準形の文書グラフ＋未対応要素警告一覧）。
pub struct UnfoldedLayers {
    /// §22.3 標準形へ展開した編集グラフ（メインチェーン＋レイヤー／グループ／マスクブランチ）。
    pub graph: Graph,
    /// PSD 読み込み時にスキップ・代替された未対応要素の警告一覧。
    pub warnings: Vec<LayerImportWarning>,
}

/// PSD・Aseprite 共通の中間レイヤー木要素。
enum ImportItem {
    Layer {
        index: u32,
        name: String,
        offset: IPoint,
        empty: bool,
        blend_mode: LayerBlendMode,
        opacity: u8,
        visible: bool,
        locked: bool,
        clipping: bool,
        mask: Option<PsdMaskInfo>,
    },
    Group {
        index: u32,
        name: String,
        pass_through: bool,
        blend_mode: LayerBlendMode,
        opacity: u8,
        visible: bool,
        locked: bool,
        clipping: bool,
        mask: Option<PsdMaskInfo>,
        children: Vec<ImportItem>,
    },
}

impl ImportItem {
    fn is_clipping(&self) -> bool {
        match self {
            Self::Layer { clipping, .. } | Self::Group { clipping, .. } => *clipping,
        }
    }

    fn is_pass_through(&self) -> bool {
        matches!(
            self,
            Self::Group {
                pass_through: true,
                ..
            }
        )
    }

    fn can_be_clip_base(&self) -> bool {
        !self.is_pass_through()
    }
}

fn convert_psd_nodes(nodes: Vec<PsdTreeNode>) -> Vec<ImportItem> {
    nodes
        .into_iter()
        .map(|n| match n {
            PsdTreeNode::Layer(l) => ImportItem::Layer {
                index: l.index,
                name: l.name,
                offset: IPoint {
                    x: i64::from(l.offset.0),
                    y: i64::from(l.offset.1),
                },
                empty: l.width == 0 || l.height == 0,
                blend_mode: l.blend_mode,
                opacity: l.opacity,
                visible: l.visible,
                locked: l.locked,
                clipping: l.clipping,
                mask: l.mask,
            },
            PsdTreeNode::Group(g) => ImportItem::Group {
                index: g.index,
                name: g.name,
                pass_through: g.pass_through,
                blend_mode: g.blend_mode,
                opacity: g.opacity,
                visible: g.visible,
                locked: g.locked,
                clipping: g.clipping,
                mask: g.mask,
                children: convert_psd_nodes(g.children),
            },
        })
        .collect()
}

fn convert_aseprite_nodes(nodes: Vec<AsepriteTreeNode>) -> Vec<ImportItem> {
    nodes
        .into_iter()
        .map(|n| match n {
            AsepriteTreeNode::Layer(l) => ImportItem::Layer {
                index: l.index,
                name: l.name,
                offset: IPoint {
                    x: i64::from(l.offset.0),
                    y: i64::from(l.offset.1),
                },
                empty: false,
                blend_mode: l.blend_mode,
                opacity: l.opacity,
                visible: l.visible,
                locked: l.locked,
                clipping: false,
                mask: None,
            },
            AsepriteTreeNode::Group(g) => ImportItem::Group {
                index: g.index,
                name: g.name,
                pass_through: g.pass_through,
                blend_mode: g.blend_mode,
                opacity: g.opacity,
                visible: g.visible,
                locked: g.locked,
                clipping: false,
                mask: None,
                children: convert_aseprite_nodes(g.children),
            },
        })
        .collect()
}

/// ファイルがレイヤー展開対象の PSD または 1 コマ Aseprite なら、§22.3 標準形の文書グラフへ展開する。
/// レイヤーなしの PSD・2 コマ以上のアニメ Aseprite・その他形式は `Ok(None)`（従来の平坦開きへフォールバック）。
pub fn unfold_initial_layers(
    path: &Path,
    format: &str,
    limits: &Limits,
) -> Result<Option<UnfoldedLayers>, EditorError> {
    match format {
        "psd" => {
            let Some(doc) = psd::inspect_layers_path(path, limits)
                .map_err(|e| EditorError::from_engine("PSD のレイヤーを読めません", e))?
            else {
                return Ok(None);
            };
            let blank_fmt = match (doc.grayscale, doc.depth == 16) {
                (true, false) => PixelFormat::GrayA8,
                (true, true) => PixelFormat::GrayA16,
                (false, false) => PixelFormat::Rgba8,
                (false, true) => PixelFormat::Rgba16,
            };
            let warnings = doc
                .warnings
                .into_iter()
                .map(|w| LayerImportWarning {
                    kind: w.kind.code().to_string(),
                    layer_name: w.layer_name,
                    message: w.message,
                })
                .collect();
            let items = convert_psd_nodes(doc.nodes);
            let graph = build_layer_graph(doc.width, doc.height, blank_fmt, &items, limits)?;
            Ok(Some(UnfoldedLayers { graph, warnings }))
        }
        "aseprite" => {
            let Some(doc) = aseprite::inspect_layers_path(path, limits)
                .map_err(|e| EditorError::from_engine("Aseprite のレイヤーを読めません", e))?
            else {
                return Ok(None);
            };
            let items = convert_aseprite_nodes(doc.nodes);
            let graph =
                build_layer_graph(doc.width, doc.height, PixelFormat::Rgba8, &items, limits)?;
            Ok(Some(UnfoldedLayers {
                graph,
                warnings: Vec::new(),
            }))
        }
        _ => Ok(None),
    }
}

struct GraphBuilder {
    width: u32,
    height: u32,
    blank_fmt: PixelFormat,
    inputs: Vec<InputSlot>,
    nodes: Vec<Node>,
    next_node_id: u32,
    max_nodes: u64,
}

impl GraphBuilder {
    fn new(width: u32, height: u32, blank_fmt: PixelFormat, max_nodes: u64) -> Self {
        Self {
            width,
            height,
            blank_fmt,
            inputs: Vec::new(),
            nodes: Vec::new(),
            next_node_id: 1,
            max_nodes,
        }
    }

    fn add_primary(&mut self, decode: DecodeOptions) -> Result<InputId, EditorError> {
        let id = u16::try_from(self.inputs.len())
            .map(InputId)
            .map_err(|_| EditorError::TooLarge("入力スロット数が上限を超えています".into()))?;
        self.inputs.push(InputSlot {
            id,
            role: InputRole::Primary,
            decode,
        });
        Ok(id)
    }

    fn push_node(
        &mut self,
        op: &str,
        v: u16,
        inputs: Vec<PortRef>,
        params: serde_json::Value,
        enabled: bool,
        meta: Option<NodeMeta>,
    ) -> Result<NodeId, EditorError> {
        if (self.nodes.len() as u64) >= self.max_nodes {
            return Err(EditorError::TooLarge(format!(
                "レイヤー展開後のノード数が上限（{}）を超えています",
                self.max_nodes
            )));
        }
        let id = NodeId(self.next_node_id);
        self.next_node_id = self
            .next_node_id
            .checked_add(1)
            .ok_or_else(|| EditorError::TooLarge("ノード ID の上限を超えています".into()))?;
        let meta = NodeMeta::normalize(meta, id).map_err(|i| {
            EditorError::Failed(format!("ノードメタデータが不正です: {}", i.message))
        })?;
        self.nodes.push(Node {
            id,
            op: op.to_string(),
            v,
            params,
            inputs,
            seed: u64::from(id.0),
            enabled,
            meta,
        });
        Ok(id)
    }

    fn push_blank(&mut self) -> Result<NodeId, EditorError> {
        let params = serde_json::to_value(BlankParams {
            width: self.width,
            height: self.height,
            format: self.blank_fmt,
            color: [0, 0, 0, 0],
        })
        .map_err(|e| EditorError::Failed(format!("image.blank の引数を作れません: {e}")))?;
        self.push_node("image.blank", 1, Vec::new(), params, true, None)
    }

    fn push_blend(
        &mut self,
        base: PortRef,
        top: PortRef,
        mask: Option<PortRef>,
        blend: BlendParams,
        enabled: bool,
        meta: Option<NodeMeta>,
    ) -> Result<NodeId, EditorError> {
        let params = serde_json::to_value(blend)
            .map_err(|e| EditorError::Failed(format!("layer.blend の引数を作れません: {e}")))?;
        let mut ins = Vec::with_capacity(if mask.is_some() { 3 } else { 2 });
        ins.push(base);
        ins.push(top);
        if let Some(m) = mask {
            ins.push(m);
        }
        self.push_node("layer.blend", 2, ins, params, enabled, meta)
    }

    fn build_mask_port(
        &mut self,
        index: u32,
        mask: Option<PsdMaskInfo>,
    ) -> Result<Option<PortRef>, EditorError> {
        let Some(m) = mask else {
            return Ok(None);
        };
        if m.disabled {
            return Ok(None);
        }
        let slot = self.add_primary(DecodeOptions {
            layer: Some(LayerDecode {
                index,
                channel: LayerChannel::Mask,
            }),
        })?;
        // 恒等 mask.refine(0, 0, false) は実行時 O(1) 共有かつ右パネルのマスクタブ編集・ブラシ修正と連動する
        let params = serde_json::to_value(RefineParams::default())
            .map_err(|e| EditorError::Failed(format!("mask.refine の引数を作れません: {e}")))?;
        let refine_id = self.push_node(
            "mask.refine",
            1,
            vec![PortRef::Input { id: slot }],
            params,
            true,
            None,
        )?;
        Ok(Some(PortRef::Node { id: refine_id }))
    }

    fn build_branch(
        &mut self,
        item: &ImportItem,
        depth: u8,
    ) -> Result<(PortRef, LayerRole, IPoint), EditorError> {
        match item {
            ImportItem::Layer {
                index,
                offset,
                empty,
                ..
            } => {
                if *empty {
                    let blank_id = self.push_blank()?;
                    Ok((
                        PortRef::Node { id: blank_id },
                        LayerRole::Pixel,
                        IPoint { x: 0, y: 0 },
                    ))
                } else {
                    let slot = self.add_primary(DecodeOptions {
                        layer: Some(LayerDecode {
                            index: *index,
                            channel: LayerChannel::Color,
                        }),
                    })?;
                    Ok((PortRef::Input { id: slot }, LayerRole::Image, *offset))
                }
            }
            ImportItem::Group {
                pass_through: false,
                children,
                ..
            } => {
                if depth >= MAX_LAYER_DEPTH {
                    return Err(EditorError::TooLarge(format!(
                        "グループの入れ子が深すぎます（上限 {MAX_LAYER_DEPTH} 段）"
                    )));
                }
                let g_blank = self.push_blank()?;
                let g_tail = self.emit_chain(
                    PortRef::Node { id: g_blank },
                    children,
                    LayerComposite::Over,
                    depth.saturating_add(1),
                )?;
                Ok((g_tail, LayerRole::IsolatedGroup, IPoint { x: 0, y: 0 }))
            }
            ImportItem::Group {
                pass_through: true, ..
            } => Err(EditorError::Failed(
                "通過グループは独立ブランチとして展開できません".into(),
            )),
        }
    }

    fn emit_chain(
        &mut self,
        mut cur: PortRef,
        items: &[ImportItem],
        composite: LayerComposite,
        depth: u8,
    ) -> Result<PortRef, EditorError> {
        let mut i = 0usize;
        while i < items.len() {
            let item = &items[i];
            // クリッピング基底になりうる要素に連続する `clipping == true` 子（非通過）が付いているか
            let mut clip_end = i + 1;
            if composite == LayerComposite::Over && item.can_be_clip_base() {
                while clip_end < items.len()
                    && items[clip_end].is_clipping()
                    && !items[clip_end].is_pass_through()
                {
                    clip_end += 1;
                }
            }
            if clip_end > i + 1 {
                // §22.3 クリッピング標準形：疎な B0 ＋ L0_place(offset) ＋ atop 子チェーン → 外側 ClippedBase
                if depth >= MAX_LAYER_DEPTH {
                    return Err(EditorError::TooLarge(format!(
                        "クリッピングの入れ子が深すぎます（上限 {MAX_LAYER_DEPTH} 段）"
                    )));
                }
                let (l0_branch, l0_role, l0_offset) =
                    self.build_branch(item, depth.saturating_add(1))?;
                let b0 = self.push_blank()?;
                let l0_place = self.push_blend(
                    PortRef::Node { id: b0 },
                    l0_branch,
                    None,
                    BlendParams {
                        mode: LayerBlendMode::Normal,
                        opacity: 1.0,
                        offset: l0_offset,
                        composite: LayerComposite::Over,
                    },
                    true,
                    Some(NodeMeta {
                        name: None,
                        locked: false,
                        role: Some(l0_role),
                    }),
                )?;
                let clip_tail = self.emit_chain(
                    PortRef::Node { id: l0_place },
                    &items[i + 1..clip_end],
                    LayerComposite::Atop,
                    depth.saturating_add(1),
                )?;
                let (idx, name, mode, opacity, visible, locked, mask) = match item {
                    ImportItem::Layer {
                        index,
                        name,
                        blend_mode,
                        opacity,
                        visible,
                        locked,
                        mask,
                        ..
                    }
                    | ImportItem::Group {
                        index,
                        name,
                        blend_mode,
                        opacity,
                        visible,
                        locked,
                        mask,
                        ..
                    } => (
                        *index,
                        name,
                        *blend_mode,
                        *opacity,
                        *visible,
                        *locked,
                        *mask,
                    ),
                };
                let mask_port = self.build_mask_port(idx, mask)?;
                let rep = self.push_blend(
                    cur,
                    clip_tail,
                    mask_port,
                    BlendParams {
                        mode,
                        opacity: f64::from(opacity) / 255.0,
                        offset: IPoint { x: 0, y: 0 },
                        composite: LayerComposite::Over,
                    },
                    visible,
                    Some(NodeMeta {
                        name: (!name.is_empty()).then(|| name.clone()),
                        locked,
                        role: Some(LayerRole::ClippedBase),
                    }),
                )?;
                cur = PortRef::Node { id: rep };
                i = clip_end;
                continue;
            }

            // 単独要素（通常レイヤー・分離グループ・通過グループ）
            match item {
                ImportItem::Group {
                    index,
                    name,
                    pass_through: true,
                    opacity,
                    visible,
                    locked,
                    mask,
                    children,
                    ..
                } => {
                    if depth >= MAX_LAYER_DEPTH {
                        return Err(EditorError::TooLarge(format!(
                            "グループの入れ子が深すぎます（上限 {MAX_LAYER_DEPTH} 段）"
                        )));
                    }
                    let g_tail = self.emit_chain(
                        cur,
                        children,
                        LayerComposite::Over,
                        depth.saturating_add(1),
                    )?;
                    let mask_port = self.build_mask_port(*index, *mask)?;
                    let rep = self.push_blend(
                        cur,
                        g_tail,
                        mask_port,
                        BlendParams {
                            mode: LayerBlendMode::Normal,
                            opacity: f64::from(*opacity) / 255.0,
                            offset: IPoint { x: 0, y: 0 },
                            composite: LayerComposite::Mix,
                        },
                        *visible,
                        Some(NodeMeta {
                            name: (!name.is_empty()).then(|| name.clone()),
                            locked: *locked,
                            role: Some(LayerRole::PassThroughGroup),
                        }),
                    )?;
                    cur = PortRef::Node { id: rep };
                }
                ImportItem::Layer {
                    index,
                    name,
                    blend_mode,
                    opacity,
                    visible,
                    locked,
                    mask,
                    ..
                }
                | ImportItem::Group {
                    index,
                    name,
                    pass_through: false,
                    blend_mode,
                    opacity,
                    visible,
                    locked,
                    mask,
                    ..
                } => {
                    let (branch, role, offset) = self.build_branch(item, depth)?;
                    let mask_port = self.build_mask_port(*index, *mask)?;
                    let rep = self.push_blend(
                        cur,
                        branch,
                        mask_port,
                        BlendParams {
                            mode: *blend_mode,
                            opacity: f64::from(*opacity) / 255.0,
                            offset,
                            composite,
                        },
                        *visible,
                        Some(NodeMeta {
                            name: (!name.is_empty()).then(|| name.clone()),
                            locked: *locked,
                            role: Some(role),
                        }),
                    )?;
                    cur = PortRef::Node { id: rep };
                }
            }
            i += 1;
        }
        Ok(cur)
    }
}

fn build_layer_graph(
    width: u32,
    height: u32,
    blank_fmt: PixelFormat,
    items: &[ImportItem],
    limits: &Limits,
) -> Result<Graph, EditorError> {
    let mut b = GraphBuilder::new(width, height, blank_fmt, limits.max_nodes);
    let canvas_blank = b.push_blank()?;
    let tail = b.emit_chain(
        PortRef::Node { id: canvas_blank },
        items,
        LayerComposite::Over,
        0,
    )?;
    if b.inputs.is_empty() {
        b.add_primary(DecodeOptions::default())?;
    }
    let mut graph = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: b.inputs,
        nodes: b.nodes,
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: tail,
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: b.next_node_id,
        working_color_space: None,
    };
    graph
        .sort_dfs()
        .map_err(|e| EditorError::from_engine("展開したレイヤー文書を整列できません", e))?;
    let val = serde_json::to_value(&graph)
        .map_err(|e| EditorError::Failed(format!("展開したレイヤー文書を直列化できません: {e}")))?;
    let json_bytes = canonical_json(&val)
        .map_err(|e| EditorError::from_engine("展開したレイヤー文書を直列化できません", e))?;
    if json_bytes.len() > MAX_DOC_BYTES {
        return Err(EditorError::TooLarge(
            "展開したレイヤー文書が大きすぎます".into(),
        ));
    }
    Ok(graph)
}
