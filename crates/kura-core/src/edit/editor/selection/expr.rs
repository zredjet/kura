//! 選択範囲の式木（`SelectionExpr`）・操作（`SelectionOp`）・結果 DTO。

use std::collections::BTreeSet;

use kura_engine::Digest;
use kura_engine::doc::{DecodeOptions, InputId, NodeId};
use kura_engine::geom::{FixedRect, IPoint, IRect};
use kura_engine::imaging::warp::{OutsideFill, TransformCanvas, WarpFilter};
use kura_engine::ops::image::transform::TransformParams;
use kura_engine::ops::image::warp::WarpParams;
use kura_engine::ops::mask::MaskFormat;
use kura_engine::ops::mask::color_range::ColorRangeParams;
use kura_engine::ops::mask::combine::{CombineMode, CombineParams};
use kura_engine::ops::mask::paint::MaskPaintAction;
use kura_engine::ops::mask::refine::RefineParams;
use kura_engine::ops::mask::shape::{FillRule, ShapeKind, ShapeParams};
use kura_engine::ops::mask::wand::WandParams;
use kura_engine::paint::{Connectivity, FixedPointList};
use kura_engine::session::{SubgraphNode, SubgraphPort};
use serde_json::{Value as Json, json};

use super::super::{EditorError, Problem};

/// 選択範囲専用の軽量履歴の上限（docs/editing.md §21.5）。
pub const SELECTION_HISTORY_MAX: usize = 32;

/// 式木の再帰深さ・ノード数上限（極端な連続結合でのスタック消費・肥大化を防ぐ）。
pub(super) const MAX_SELECTION_DEPTH: usize = 64;
pub(super) const MAX_SELECTION_NODES: usize = 256;

/// 新しい選択範囲を既存の選択範囲へどう組み合わせるか。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SelectionCombineMode {
    /// 新規（今の選択を置き換える）。
    #[default]
    Replace,
    /// 足す（⇧）。
    Add,
    /// 引く（⌥）。
    Subtract,
    /// 重なり（⇧⌥）。
    Intersect,
}

/// 画面状態の選択範囲を表す式木（そのまま `mask.*` サブグラフへ 1:1 展開可能）。
#[derive(Debug, Clone, PartialEq)]
pub enum SelectionExpr {
    Shape(ShapeParams),
    Wand(WandParams),
    ColorRange(ColorRangeParams),
    /// PSD ユーザーマスク（`-2`）等の元ファイル主入力マスク（M22 段 3）。
    PrimaryMask {
        decode: DecodeOptions,
    },
    /// ML 生成マスク等の固定素材マスク（`InputRole::Fixed { hash }`、`Gray8`/`Gray16`、M26 段 3）。
    FixedMask {
        /// 固定素材（`blobs`）の BLAKE3 ハッシュ。
        hash: Digest,
    },
    Paint {
        base: Option<Box<SelectionExpr>>,
        actions: Vec<MaskPaintAction>,
    },
    Combine {
        mode: CombineMode,
        a: Box<SelectionExpr>,
        b: Box<SelectionExpr>,
    },
    Refine {
        base: Box<SelectionExpr>,
        morph: i32,
        feather: f64,
        invert: bool,
    },
    /// 選択範囲マスク自体の自由変形（常に `canvas: Keep, outside: Mask` で `Gray8` 維持。M24 段 4）。
    Transform {
        base: Box<SelectionExpr>,
        params: TransformParams,
    },
    /// 選択範囲マスク自体の制御格子ワープ（常に `canvas: Keep, outside: Mask` で `Gray8` 維持。M24 段 4）。
    Warp {
        base: Box<SelectionExpr>,
        params: WarpParams,
    },
}

/// `expand_into` / `expand_with_trailing_refine` 用の単一スロット解決要求（二重可変借用を避ける）。
pub(super) enum MaskSlotRequest<'a> {
    Primary(&'a DecodeOptions),
    Fixed(Digest),
}

impl SelectionExpr {
    /// 出力 0 の画素値を読むか（`Wand`・`ColorRange` を含むとき真。図形・ブラシ・元ファイルマスク・固定マスクのみなら偽で寸法変化以外では再計算不要）。
    pub fn reads_image_pixels(&self) -> bool {
        match self {
            Self::Shape(_) | Self::PrimaryMask { .. } | Self::FixedMask { .. } => false,
            Self::Wand(_) | Self::ColorRange(_) => true,
            Self::Paint { base, .. } => base.as_deref().is_some_and(Self::reads_image_pixels),
            Self::Combine { a, b, .. } => a.reads_image_pixels() || b.reads_image_pixels(),
            Self::Refine { base, .. } | Self::Transform { base, .. } | Self::Warp { base, .. } => {
                base.reads_image_pixels()
            }
        }
    }

    /// 式木が参照しているすべての `FixedMask` ハッシュを `out` へ集める（`BlobPin` 寿命同期用。M26 段 3）。
    pub(in crate::edit::editor) fn collect_fixed_hashes(&self, out: &mut BTreeSet<[u8; 32]>) {
        match self {
            Self::FixedMask { hash } => {
                out.insert(hash.0);
            }
            Self::Shape(_) | Self::Wand(_) | Self::ColorRange(_) | Self::PrimaryMask { .. } => {}
            Self::Paint { base, .. } => {
                if let Some(b) = base.as_deref() {
                    b.collect_fixed_hashes(out);
                }
            }
            Self::Combine { a, b, .. } => {
                a.collect_fixed_hashes(out);
                b.collect_fixed_hashes(out);
            }
            Self::Refine { base, .. } | Self::Transform { base, .. } | Self::Warp { base, .. } => {
                base.collect_fixed_hashes(out);
            }
        }
    }

    /// 展開時のノード数と再帰深さを見積もる（上限チェック用）。
    fn metrics(&self) -> (usize, usize) {
        match self {
            Self::Shape(_)
            | Self::Wand(_)
            | Self::ColorRange(_)
            | Self::PrimaryMask { .. }
            | Self::FixedMask { .. } => (1, 1),
            Self::Paint { base, .. } => match base {
                Some(b) => {
                    let (n, d) = b.metrics();
                    (n.saturating_add(1), d.saturating_add(1))
                }
                None => (2, 2),
            },
            Self::Combine { a, b, .. } => {
                let (na, da) = a.metrics();
                let (nb, db) = b.metrics();
                (
                    na.saturating_add(nb).saturating_add(1),
                    da.max(db).saturating_add(1),
                )
            }
            Self::Refine { base, .. } | Self::Transform { base, .. } | Self::Warp { base, .. } => {
                let (n, d) = base.metrics();
                (n.saturating_add(1), d.saturating_add(1))
            }
        }
    }

    pub(in crate::edit::editor) fn check_limits(&self) -> Result<(), EditorError> {
        let (nodes, depth) = self.metrics();
        if depth > MAX_SELECTION_DEPTH || nodes > MAX_SELECTION_NODES {
            return Err(EditorError::Invalid {
                message: "選択範囲の重ね合わせが複雑すぎます（一度確定するか解除してください）"
                    .into(),
                issues: Vec::new(),
            });
        }
        Ok(())
    }

    /// 末尾の `Refine` 設定を返す（末尾が `Refine` でなければ既定の恒等値）。
    pub fn top_refine(&self) -> SelectionRefineSummary {
        match self {
            Self::Refine {
                morph,
                feather,
                invert,
                ..
            } => SelectionRefineSummary {
                morph: *morph,
                feather: *feather,
                invert: *invert,
            },
            _ => SelectionRefineSummary::default(),
        }
    }

    /// 単一の無ぼかし整数矩形（`morph == 0`, `feather == 0`, `!invert`）なら、等倍 `[0, full_w) × [0, full_h)` へ
    /// クリップした整数矩形を返す（空なら `Some(None)`、単一整数矩形でなければ `None`）。
    pub(super) fn single_integer_rect(&self, full_w: u64, full_h: u64) -> Option<Option<IRect>> {
        match self {
            Self::Refine {
                base,
                morph: 0,
                feather,
                invert: false,
            } if *feather <= 0.0 => base.single_integer_rect(full_w, full_h),
            Self::Shape(p) if p.kind == ShapeKind::Rect => {
                if p.rect.x % 256 != 0
                    || p.rect.y % 256 != 0
                    || p.rect.w % 256 != 0
                    || p.rect.h % 256 != 0
                {
                    return None;
                }
                let rx0 = p.rect.x / 256;
                let ry0 = p.rect.y / 256;
                let rw = i64::try_from(p.rect.w / 256).ok()?;
                let rh = i64::try_from(p.rect.h / 256).ok()?;
                let rx1 = rx0.saturating_add(rw);
                let ry1 = ry0.saturating_add(rh);
                let fw = i64::try_from(full_w).ok()?;
                let fh = i64::try_from(full_h).ok()?;
                let x0 = rx0.max(0).min(fw);
                let y0 = ry0.max(0).min(fh);
                let x1 = rx1.max(0).min(fw);
                let y1 = ry1.max(0).min(fh);
                if x1 <= x0 || y1 <= y0 {
                    return Some(None);
                }
                let w = u32::try_from(x1 - x0).ok()?;
                let h = u32::try_from(y1 - y0).ok()?;
                Some(Some(IRect::new(x0, y0, w, h)))
            }
            _ => None,
        }
    }

    /// `SubgraphNode` 列へ展開し、末尾ノードの添字を返す。
    pub(super) fn expand_into<F>(
        &self,
        base_port: SubgraphPort,
        nodes: &mut Vec<SubgraphNode>,
        resolve_slot: &mut F,
    ) -> Result<usize, EditorError>
    where
        F: FnMut(MaskSlotRequest<'_>) -> Result<InputId, EditorError>,
    {
        let idx = match self {
            Self::Shape(p) => {
                let mut sp = p.clone();
                sp.format = MaskFormat::Gray8;
                let params = serde_json::to_value(sp).map_err(|e| {
                    EditorError::Failed(format!("mask.shape の引数を直列化できません: {e}"))
                })?;
                let i = nodes.len();
                nodes.push(SubgraphNode {
                    op: "mask.shape".into(),
                    v: 1,
                    params,
                    inputs: vec![base_port],
                    seed: None,
                    enabled: true,
                });
                i
            }
            Self::Wand(p) => {
                let mut wp = p.clone();
                wp.format = MaskFormat::Gray8;
                let params = serde_json::to_value(wp).map_err(|e| {
                    EditorError::Failed(format!("mask.wand の引数を直列化できません: {e}"))
                })?;
                let i = nodes.len();
                nodes.push(SubgraphNode {
                    op: "mask.wand".into(),
                    v: 1,
                    params,
                    inputs: vec![base_port],
                    seed: None,
                    enabled: true,
                });
                i
            }
            Self::ColorRange(p) => {
                let mut cp = p.clone();
                cp.format = MaskFormat::Gray8;
                let params = serde_json::to_value(cp).map_err(|e| {
                    EditorError::Failed(format!("mask.color_range の引数を直列化できません: {e}"))
                })?;
                let i = nodes.len();
                nodes.push(SubgraphNode {
                    op: "mask.color_range".into(),
                    v: 1,
                    params,
                    inputs: vec![base_port],
                    seed: None,
                    enabled: true,
                });
                i
            }
            Self::PrimaryMask { decode } => {
                let in_id = resolve_slot(MaskSlotRequest::Primary(decode))?;
                let params = serde_json::to_value(RefineParams {
                    morph: 0,
                    feather: 0.0,
                    invert: false,
                })
                .map_err(|e| {
                    EditorError::Failed(format!("mask.refine の引数を直列化できません: {e}"))
                })?;
                let i = nodes.len();
                nodes.push(SubgraphNode {
                    op: "mask.refine".into(),
                    v: 1,
                    params,
                    inputs: vec![SubgraphPort::Input { id: in_id }],
                    seed: None,
                    enabled: true,
                });
                i
            }
            Self::FixedMask { hash } => {
                let in_id = resolve_slot(MaskSlotRequest::Fixed(*hash))?;
                let params = serde_json::to_value(RefineParams {
                    morph: 0,
                    feather: 0.0,
                    invert: false,
                })
                .map_err(|e| {
                    EditorError::Failed(format!("mask.refine の引数を直列化できません: {e}"))
                })?;
                let i = nodes.len();
                nodes.push(SubgraphNode {
                    op: "mask.refine".into(),
                    v: 1,
                    params,
                    inputs: vec![SubgraphPort::Input { id: in_id }],
                    seed: None,
                    enabled: true,
                });
                i
            }
            Self::Paint { base, actions } => {
                let in_port = match base.as_deref() {
                    Some(Self::PrimaryMask { decode }) => SubgraphPort::Input {
                        id: resolve_slot(MaskSlotRequest::Primary(decode))?,
                    },
                    Some(Self::FixedMask { hash }) => SubgraphPort::Input {
                        id: resolve_slot(MaskSlotRequest::Fixed(*hash))?,
                    },
                    Some(b) => SubgraphPort::New {
                        index: b.expand_into(base_port, nodes, resolve_slot)?,
                    },
                    None => {
                        let empty = ShapeParams {
                            kind: ShapeKind::Empty,
                            format: MaskFormat::Gray8,
                            ..ShapeParams::default()
                        };
                        let params = serde_json::to_value(empty).map_err(|e| {
                            EditorError::Failed(format!("空マスクの引数を直列化できません: {e}"))
                        })?;
                        let i = nodes.len();
                        nodes.push(SubgraphNode {
                            op: "mask.shape".into(),
                            v: 1,
                            params,
                            inputs: vec![base_port],
                            seed: None,
                            enabled: true,
                        });
                        SubgraphPort::New { index: i }
                    }
                };
                let params = json!({
                    "actions": serde_json::to_value(actions).map_err(|e| {
                        EditorError::Failed(format!("mask.paint の引数を直列化できません: {e}"))
                    })?
                });
                let i = nodes.len();
                nodes.push(SubgraphNode {
                    op: "mask.paint".into(),
                    v: 1,
                    params,
                    inputs: vec![in_port],
                    seed: None,
                    enabled: true,
                });
                i
            }
            Self::Combine { mode, a, b } => {
                let ia = a.expand_into(base_port, nodes, resolve_slot)?;
                let ib = b.expand_into(base_port, nodes, resolve_slot)?;
                let params = serde_json::to_value(CombineParams { mode: *mode }).map_err(|e| {
                    EditorError::Failed(format!("mask.combine の引数を直列化できません: {e}"))
                })?;
                let i = nodes.len();
                nodes.push(SubgraphNode {
                    op: "mask.combine".into(),
                    v: 1,
                    params,
                    inputs: vec![
                        SubgraphPort::New { index: ia },
                        SubgraphPort::New { index: ib },
                    ],
                    seed: None,
                    enabled: true,
                });
                i
            }
            Self::Refine {
                base,
                morph,
                feather,
                invert,
            } => {
                let in_port = match base.as_ref() {
                    Self::PrimaryMask { decode } => SubgraphPort::Input {
                        id: resolve_slot(MaskSlotRequest::Primary(decode))?,
                    },
                    Self::FixedMask { hash } => SubgraphPort::Input {
                        id: resolve_slot(MaskSlotRequest::Fixed(*hash))?,
                    },
                    other => SubgraphPort::New {
                        index: other.expand_into(base_port, nodes, resolve_slot)?,
                    },
                };
                let params = serde_json::to_value(RefineParams {
                    morph: *morph,
                    feather: *feather,
                    invert: *invert,
                })
                .map_err(|e| {
                    EditorError::Failed(format!("mask.refine の引数を直列化できません: {e}"))
                })?;
                let i = nodes.len();
                nodes.push(SubgraphNode {
                    op: "mask.refine".into(),
                    v: 1,
                    params,
                    inputs: vec![in_port],
                    seed: None,
                    enabled: true,
                });
                i
            }
            Self::Transform { base, params } => {
                let in_port = match base.as_ref() {
                    Self::PrimaryMask { decode } => SubgraphPort::Input {
                        id: resolve_slot(MaskSlotRequest::Primary(decode))?,
                    },
                    Self::FixedMask { hash } => SubgraphPort::Input {
                        id: resolve_slot(MaskSlotRequest::Fixed(*hash))?,
                    },
                    other => SubgraphPort::New {
                        index: other.expand_into(base_port, nodes, resolve_slot)?,
                    },
                };
                let mut tp = params.clone();
                tp.canvas = TransformCanvas::Keep;
                tp.outside = OutsideFill::Mask;
                tp.preview_bounds = None;
                let params_json = serde_json::to_value(tp).map_err(|e| {
                    EditorError::Failed(format!("image.transform の引数を直列化できません: {e}"))
                })?;
                let i = nodes.len();
                nodes.push(SubgraphNode {
                    op: "image.transform".into(),
                    v: 1,
                    params: params_json,
                    inputs: vec![in_port],
                    seed: None,
                    enabled: true,
                });
                i
            }
            Self::Warp { base, params } => {
                let in_port = match base.as_ref() {
                    Self::PrimaryMask { decode } => SubgraphPort::Input {
                        id: resolve_slot(MaskSlotRequest::Primary(decode))?,
                    },
                    Self::FixedMask { hash } => SubgraphPort::Input {
                        id: resolve_slot(MaskSlotRequest::Fixed(*hash))?,
                    },
                    other => SubgraphPort::New {
                        index: other.expand_into(base_port, nodes, resolve_slot)?,
                    },
                };
                let mut wp = params.clone();
                wp.canvas = TransformCanvas::Keep;
                wp.outside = OutsideFill::Mask;
                wp.preview_bounds = None;
                wp.preview_level = 0;
                let params_json = serde_json::to_value(wp).map_err(|e| {
                    EditorError::Failed(format!("image.warp の引数を直列化できません: {e}"))
                })?;
                let i = nodes.len();
                nodes.push(SubgraphNode {
                    op: "image.warp".into(),
                    v: 1,
                    params: params_json,
                    inputs: vec![in_port],
                    seed: None,
                    enabled: true,
                });
                i
            }
        };
        Ok(idx)
    }

    /// 末尾に必ず `mask.refine` を 1 個だけ置く形で展開する（既に末尾が `Refine` なら二重にせず統合。`flip_invert` が真なら
    /// 末尾 `mask.refine` の `invert` を反転する）。
    pub(super) fn expand_with_trailing_refine<F>(
        &self,
        base_port: SubgraphPort,
        flip_invert: bool,
        nodes: &mut Vec<SubgraphNode>,
        resolve_slot: &mut F,
    ) -> Result<usize, EditorError>
    where
        F: FnMut(MaskSlotRequest<'_>) -> Result<InputId, EditorError>,
    {
        let (in_port, rp) = match self {
            Self::PrimaryMask { decode } => (
                SubgraphPort::Input {
                    id: resolve_slot(MaskSlotRequest::Primary(decode))?,
                },
                RefineParams {
                    morph: 0,
                    feather: 0.0,
                    invert: flip_invert,
                },
            ),
            Self::FixedMask { hash } => (
                SubgraphPort::Input {
                    id: resolve_slot(MaskSlotRequest::Fixed(*hash))?,
                },
                RefineParams {
                    morph: 0,
                    feather: 0.0,
                    invert: flip_invert,
                },
            ),
            Self::Refine {
                base,
                morph,
                feather,
                invert,
            } => {
                let in_port = match base.as_ref() {
                    Self::PrimaryMask { decode } => SubgraphPort::Input {
                        id: resolve_slot(MaskSlotRequest::Primary(decode))?,
                    },
                    Self::FixedMask { hash } => SubgraphPort::Input {
                        id: resolve_slot(MaskSlotRequest::Fixed(*hash))?,
                    },
                    other => SubgraphPort::New {
                        index: other.expand_into(base_port, nodes, resolve_slot)?,
                    },
                };
                (
                    in_port,
                    RefineParams {
                        morph: *morph,
                        feather: *feather,
                        invert: if flip_invert { !*invert } else { *invert },
                    },
                )
            }
            other => {
                let ib = other.expand_into(base_port, nodes, resolve_slot)?;
                (
                    SubgraphPort::New { index: ib },
                    RefineParams {
                        morph: 0,
                        feather: 0.0,
                        invert: flip_invert,
                    },
                )
            }
        };
        let params = serde_json::to_value(rp).map_err(|e| {
            EditorError::Failed(format!("mask.refine の引数を直列化できません: {e}"))
        })?;
        let i = nodes.len();
        nodes.push(SubgraphNode {
            op: "mask.refine".into(),
            v: 1,
            params,
            inputs: vec![in_port],
            seed: None,
            enabled: true,
        });
        Ok(i)
    }
}

/// 選択範囲への操作 1 つ（`edit_selection_op` の入力。`EditSession` は一切汚さない）。
#[derive(Debug, Clone, PartialEq)]
pub enum SelectionOp {
    Shape {
        kind: ShapeKind,
        rect: FixedRect,
        path: Vec<FixedPointList>,
        fill_rule: FillRule,
        antialias: bool,
        combine: SelectionCombineMode,
        preview: bool,
    },
    Wand {
        at: IPoint,
        tolerance: u8,
        connectivity: Connectivity,
        contiguous: bool,
        combine: SelectionCombineMode,
        preview: bool,
    },
    ColorRange {
        color: [u8; 3],
        tolerance: u8,
        softness: u8,
        combine: SelectionCombineMode,
        preview: bool,
    },
    Paint {
        actions: Vec<Json>,
    },
    Refine {
        morph: i32,
        feather: f64,
        invert: bool,
        preview: bool,
    },
    /// 選択範囲マスク自体の自由変形（`canvas: Keep, outside: Mask` で `Gray8` 維持。M24 段 4）。
    Transform {
        corners: [[f64; 2]; 4],
        filter: WarpFilter,
        preview: bool,
    },
    /// 選択範囲マスク自体の制御格子ワープ（`canvas: Keep, outside: Mask` で `Gray8` 維持。M24 段 4）。
    Warp {
        cols: u8,
        rows: u8,
        points: Vec<[f64; 2]>,
        filter: WarpFilter,
        preview: bool,
    },
    CommitPreview,
    CancelPreview,
    SelectAll,
    Invert,
    Clear,
    Undo,
    Redo,
    /// 確定済みのマスク付き操作（`layer.blend` / `mask.fill` / `mask.erase`）のマスクブランチを選択範囲へ戻す（段 6）。
    LoadFromNode {
        node: NodeId,
        combine: SelectionCombineMode,
    },
    /// 現在の選択範囲を新しいビューポートのレベルで評価し直す（拡大・縮小時のタイルのレベルの切り替え）。
    View,
}

impl SelectionOp {
    /// 後続の新しい選択要求に取って代わられてよい仮評価／再描画か（C3）。
    /// 確定操作（`preview: false`・`Paint`・`CommitPreview`・`CancelPreview`・`SelectAll`・`Invert`・`Clear`・`Undo`・`Redo`・`LoadFromNode`）
    /// は古いプレビューを止めつつ自身は完走し、確定状態の消失を防ぐ。
    pub(super) fn is_supersedeable(&self) -> bool {
        matches!(
            self,
            Self::View
                | Self::Shape { preview: true, .. }
                | Self::Wand { preview: true, .. }
                | Self::ColorRange { preview: true, .. }
                | Self::Refine { preview: true, .. }
                | Self::Transform { preview: true, .. }
                | Self::Warp { preview: true, .. }
        )
    }
}

/// 選択範囲末尾の `mask.refine` 設定（`［整える ▾］` 初期値用）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SelectionRefineSummary {
    pub morph: i32,
    pub feather: f64,
    pub invert: bool,
}

/// フロントへ返す選択範囲の要約（マスク本体は `/edit/{session}/selection/{gen}/{level}/{tx}/{ty}` で配る）。
#[derive(Debug, Clone, PartialEq)]
pub struct SelectionSummary {
    pub active: bool,
    pub provisional: bool,
    pub generation: u64,
    pub level: u8,
    pub full: (u64, u64),
    pub canvas: (u64, u64),
    pub tile: u32,
    pub bounds: Option<IRect>,
    pub tiles: Vec<[u32; 2]>,
    pub empty: bool,
    pub refine: SelectionRefineSummary,
    pub can_undo: bool,
    pub can_redo: bool,
    pub unified_can_undo: bool,
    pub unified_can_redo: bool,
}

/// `edit_selection_op` の応答。
#[derive(Debug, Clone, PartialEq)]
pub enum SelectionOpOutcome {
    Shown(Box<SelectionSummary>),
    Superseded,
    Failed(Problem),
}

/// 確定済みマスクブランチプレビューの結果（段 6 サムネイル・オーバーレイ表示用。`/edit/{session}/mask/{key}/{level}/{tx}/{ty}`）。
#[derive(Debug, Clone, PartialEq)]
pub struct MaskViewInfo {
    pub key: String,
    pub rev: u64,
    pub node: NodeId,
    pub level: u8,
    pub full: (u64, u64),
    pub canvas: (u64, u64),
    pub tile: u32,
    pub tiles: Vec<[u32; 2]>,
    pub empty: bool,
    pub ms: f64,
}

/// `edit_mask_view` の応答。
#[derive(Debug, Clone, PartialEq)]
pub enum MaskViewOutcome {
    Shown(Box<MaskViewInfo>),
    Superseded,
    Failed(Problem),
}
