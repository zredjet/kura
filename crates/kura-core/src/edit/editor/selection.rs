//! 画像エディタの選択範囲（画面状態 `SelectionState`）・`kura://` マスク配信・適用コマンド（M21 段 4。docs/editing.md §21.5）。
//!
//! - 選択範囲は `EditSession`（文書の `rev`・`dirty`・下書き・保存対象）から完全に分離した画面状態として保持する（ADR-249 (8)）。
//! - 式木 [`SelectionExpr`] はそのまま `mask.*` ノード群へ 1:1 展開でき、出力 0 の等倍座標系で持つ。
//!   出力 0 の寸法が変わったとき（または 1 枚画像でなくなったとき）は自動でクリアする。
//! - 公開済みマスク（[`PublishedSelection`] および段 6 向け確定マスク [`PublishedMask`]）は `Editor::published` の短い錠だけに置き、
//!   `kura://` 配信（`/edit/{session}/selection/...`・`/edit/{session}/mask/...`）が重い描画の錠を待たないようにする。
//! - 選択操作と文書操作は統合 `⌘Z` / `⇧⌘Z` タイムライン（[`TimelineEntry`]）で一元管理し、選択の足し引き・適用直後の 1 回復元・
//!   選択維持中の文書編集取り消しを破綻なく連動させる。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Instant;

use kura_engine::doc::{
    DecodeOptions, Graph, InputId, InputRole, InputSlot, LayerChannel, LayerRole, MAX_USER_NODE_ID,
    Node, NodeId, NodeMeta, OutputId, PortRef, check_backbone_insert_exclusive,
};
use kura_engine::geom::{FixedRect, IPoint, IRect};
use kura_engine::imaging::pixels::down16;
use kura_engine::imaging::warp::{OutsideFill, TransformCanvas, WarpFilter};
use kura_engine::mapping::{SpaceMap, TimeMap};
use kura_engine::ops::image::transform::TransformParams;
use kura_engine::ops::image::warp::WarpParams;
use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
use kura_engine::ops::mask::MaskFormat;
use kura_engine::ops::mask::color_range::ColorRangeParams;
use kura_engine::ops::mask::combine::{CombineMode, CombineParams};
use kura_engine::ops::mask::fill::MaskFillBlend;
use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode, MaskPaintParams};
use kura_engine::ops::mask::refine::RefineParams;
use kura_engine::ops::mask::shape::{FillRule, ShapeKind, ShapeParams};
use kura_engine::ops::mask::wand::WandParams;
use kura_engine::paint::{Connectivity, FixedPointList};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{Fingerprint, FingerprintedInput};
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::{Area, PartialValue, VIEW_TILE};
use kura_engine::session::{
    CommitMode, Committed, Edit, NodeParamUpdate, Rev, Snapshot, SubgraphNode, SubgraphPort,
    SubgraphSplice,
};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use kura_engine::{Digest, Dim, Engine, EngineError, Monitor, NoMonitor, Shape, ValueKind};
use serde_json::{Value as Json, json};

use super::audio::handles::HandleMode;
use super::histogram::{SeamLastGuard, admit_err, compile_port_plan, plan_inputs};
use super::layers::{ChainTarget, LayerKind, PaintTarget};
use super::view::{ImageViewport, shape_size, view_level};
use super::{
    Editor, EditorEnv, EditorError, Problem, ProblemCode, State, commit_checked,
    commit_doc_checked, editor_of, ensure_plan, preview_checked, settle,
};
use crate::library::hex;

/// 選択範囲専用の軽量履歴の上限（docs/editing.md §21.5）。
pub const SELECTION_HISTORY_MAX: usize = 32;

/// 確定済みマスク枝プレビューの公開 LRU 件数・バイト上限（段 6 サムネイル・覆い表示用。C2）。
pub(super) const PUBLISHED_MASK_LRU: usize = 16;
pub(super) const PUBLISHED_MASK_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// 式木の再帰深さ・ノード数上限（極端な連続結合でのスタック消費・肥大化を防ぐ）。
const MAX_SELECTION_DEPTH: usize = 64;
const MAX_SELECTION_NODES: usize = 256;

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
enum MaskSlotRequest<'a> {
    Primary(&'a DecodeOptions),
    Fixed(Digest),
}

impl SelectionExpr {
    /// 出力 0 の画素値を読むか（`Wand`・`ColorRange` を含むとき真。図形・筆・元ファイルマスク・固定マスクのみなら偽で寸法変化以外では再計算不要）。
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
    pub(super) fn collect_fixed_hashes(&self, out: &mut BTreeSet<[u8; 32]>) {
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

    pub(super) fn check_limits(&self) -> Result<(), EditorError> {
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
    fn single_integer_rect(&self, full_w: u64, full_h: u64) -> Option<Option<IRect>> {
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
    fn expand_into<F>(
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
    fn expand_with_trailing_refine<F>(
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
    /// 確定済みのマスク付き操作（`layer.blend` / `mask.fill` / `mask.erase`）のマスク枝を選択範囲へ戻す（段 6）。
    LoadFromNode {
        node: NodeId,
        combine: SelectionCombineMode,
    },
    /// 現在の選択範囲を新しいビューポート段で評価し直す（拡大・縮小時のタイル段切替）。
    View,
}

impl SelectionOp {
    /// 後続の新しい選択要求に取って代わられてよい仮評価／再描画か（C3）。
    /// 確定操作（`preview: false`・`Paint`・`CommitPreview`・`CancelPreview`・`SelectAll`・`Invert`・`Clear`・`Undo`・`Redo`・`LoadFromNode`）
    /// は古いプレビューを止めつつ自身は完走し、確定状態の消失を防ぐ。
    fn is_supersedeable(&self) -> bool {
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

/// 確定済みマスク枝プレビューの結果（段 6 サムネイル・覆い表示用。`/edit/{session}/mask/{key}/{level}/{tx}/{ty}`）。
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

/// `Editor::published` に置く公開済み選択範囲マスク（ロック非競合の配信用）。
#[derive(Clone)]
pub(super) struct PublishedSelection {
    pub(super) generation: u64,
    pub(super) level: u8,
    pub(super) value: PartialValue,
}

/// `Editor::published` に置く公開済み確定マスク枝プレビュー（段 6 用）。
#[derive(Clone)]
pub(super) struct PublishedMask {
    pub(super) key: String,
    pub(super) node: NodeId,
    pub(super) level: u8,
    pub(super) bytes: u64,
    pub(super) value: PartialValue,
}

/// 統合 `⌘Z` / `⇧⌘Z` タイムラインの 1 手。
#[derive(Debug, Clone)]
enum TimelineEntry {
    /// 選択範囲だけの変化（文書は不変）。`canvas` は当時の出力 0 寸法。
    Selection {
        before: Option<SelectionExpr>,
        after: Option<SelectionExpr>,
        canvas: (u64, u64),
    },
    /// 通常の文書編集（選択範囲は不変）。
    Doc { before_rev: Rev, after_rev: Rev },
    /// 選択範囲の適用（`before_rev` → `after_rev` の文書変更と同時に選択を解除）。
    /// Undo で文書を戻すと同時に `saved`（寸法 `canvas`）を復元し、Redo で文書を進めて再び選択を解除する。
    Apply {
        before_rev: Rev,
        after_rev: Rev,
        saved: Option<SelectionExpr>,
        canvas: (u64, u64),
    },
}

/// 評価済み選択マスクのメタデータキャッシュ（`State` 内。実画素は `PublishedSelection` が持つ）。
#[derive(Debug, Clone)]
struct EvalMeta {
    generation: u64,
    rev: Rev,
    level: u8,
    full: (u64, u64),
    canvas: (u64, u64),
    bounds: Option<IRect>,
    tiles: Vec<[u32; 2]>,
    empty: bool,
}

/// `editor::State` 内に持つセッション外の選択状態。
#[derive(Debug, Default)]
pub(super) struct SelectionState {
    current: Option<SelectionExpr>,
    provisional: Option<SelectionExpr>,
    /// 選択範囲が紐づく出力 0 の等倍寸法（寸法変化の自動クリア判定用）。
    canvas: Option<(u64, u64)>,
    /// 選択範囲専用の軽量履歴（最大 `SELECTION_HISTORY_MAX = 32` 手）。
    undo_stack: VecDeque<Option<SelectionExpr>>,
    redo_stack: Vec<Option<SelectionExpr>>,
    /// 統合 `⌘Z` / `⇧⌘Z` タイムライン。
    timeline_undo: VecDeque<TimelineEntry>,
    timeline_redo: Vec<TimelineEntry>,
    /// 公開マスクの単調増加世代番号（1 から開始）。
    next_gen: u64,
    /// 選択範囲の変更を 1 回ごとに数える単調増加番号（Clear・Undo・Redo・Preview 変化も含め ML 推論の競合判定に使う。M26 段 3）。
    change_seq: u64,
    /// 直近の評価結果メタデータ（`effective_expr` が `None` なら `None`）。
    eval: Option<EvalMeta>,
}

impl SelectionState {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn effective_expr(&self) -> Option<&SelectionExpr> {
        self.provisional.as_ref().or(self.current.as_ref())
    }

    /// 選択範囲の現在変更世代（ML 非同期推論中の選択変化を検出するために比較する。M26 段 3）。
    pub(super) fn change_seq(&self) -> u64 {
        self.change_seq
    }

    /// 選択状態に変更が入ったことを記録する。
    pub(super) fn bump_change_seq(&mut self) {
        self.change_seq = self.change_seq.saturating_add(1);
    }

    /// 現在・仮・選択履歴・統合タイムラインのいずれかが参照する全 `FixedMask` ハッシュを集める（`BlobPin` 保護用。M26 段 3）。
    pub(super) fn referenced_fixed_hashes(&self) -> BTreeSet<[u8; 32]> {
        let mut out = BTreeSet::new();
        if let Some(e) = self.current.as_ref() {
            e.collect_fixed_hashes(&mut out);
        }
        if let Some(e) = self.provisional.as_ref() {
            e.collect_fixed_hashes(&mut out);
        }
        for e in self.undo_stack.iter().flatten() {
            e.collect_fixed_hashes(&mut out);
        }
        for e in self.redo_stack.iter().flatten() {
            e.collect_fixed_hashes(&mut out);
        }
        for entry in self.timeline_undo.iter().chain(self.timeline_redo.iter()) {
            match entry {
                TimelineEntry::Selection { before, after, .. } => {
                    if let Some(e) = before.as_ref() {
                        e.collect_fixed_hashes(&mut out);
                    }
                    if let Some(e) = after.as_ref() {
                        e.collect_fixed_hashes(&mut out);
                    }
                }
                TimelineEntry::Apply { saved, .. } => {
                    if let Some(e) = saved.as_ref() {
                        e.collect_fixed_hashes(&mut out);
                    }
                }
                TimelineEntry::Doc { .. } => {}
            }
        }
        out
    }

    fn alloc_gen(&mut self) -> u64 {
        self.next_gen = self.next_gen.saturating_add(1).max(1);
        self.next_gen
    }

    fn push_selection_undo(&mut self, prev: Option<SelectionExpr>) {
        if self.undo_stack.len() >= SELECTION_HISTORY_MAX {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(prev);
        self.redo_stack.clear();
    }

    fn push_timeline(&mut self, entry: TimelineEntry) {
        self.timeline_undo.push_back(entry);
        self.timeline_redo.clear();
        // 純粋な Selection エントリの保持数を SELECTION_HISTORY_MAX 以内に保つ（古い Selection から落とす）
        let mut sel_count = self
            .timeline_undo
            .iter()
            .filter(|e| matches!(e, TimelineEntry::Selection { .. }))
            .count();
        while sel_count > SELECTION_HISTORY_MAX {
            if let Some(pos) = self
                .timeline_undo
                .iter()
                .position(|e| matches!(e, TimelineEntry::Selection { .. }))
            {
                self.timeline_undo.remove(pos);
                sel_count -= 1;
            } else {
                break;
            }
        }
    }

    fn unified_can_undo(&self, session_can_undo: bool) -> bool {
        self.timeline_undo.iter().any(|e| match e {
            TimelineEntry::Selection { .. } => true,
            TimelineEntry::Doc { .. } | TimelineEntry::Apply { .. } => session_can_undo,
        }) || session_can_undo
    }

    fn unified_can_redo(&self, session_can_redo: bool) -> bool {
        self.timeline_redo.iter().any(|e| match e {
            TimelineEntry::Selection { .. } => true,
            TimelineEntry::Doc { .. } | TimelineEntry::Apply { .. } => session_can_redo,
        }) || session_can_redo
    }

    pub(super) fn summary(
        &self,
        st_full: (u64, u64),
        can_doc_undo: bool,
        can_doc_redo: bool,
    ) -> SelectionSummary {
        let active = self.effective_expr().is_some();
        let provisional = self.provisional.is_some();
        let refine = self
            .effective_expr()
            .map(SelectionExpr::top_refine)
            .unwrap_or_default();
        let (generation, level, full, canvas, bounds, tiles, empty) = match (&self.eval, active) {
            (Some(ev), true) => (
                ev.generation,
                ev.level,
                ev.full,
                ev.canvas,
                ev.bounds,
                ev.tiles.clone(),
                ev.empty,
            ),
            _ => (0, 0, st_full, st_full, None, Vec::new(), true),
        };
        SelectionSummary {
            active,
            provisional,
            generation,
            level,
            full,
            canvas,
            tile: VIEW_TILE,
            bounds,
            tiles,
            empty,
            refine,
            can_undo: !self.undo_stack.is_empty(),
            can_redo: !self.redo_stack.is_empty(),
            unified_can_undo: self.unified_can_undo(can_doc_undo),
            unified_can_redo: self.unified_can_redo(can_doc_redo),
        }
    }
}

/// 現在選択中・公開中のマスクをクリアし、`NodeCache` 外部登録と `lease.extra` も解放する。
fn clear_active_and_published(editor: &Editor, st: &mut State) {
    if st.selection.current.is_some() || st.selection.provisional.is_some() {
        st.selection.bump_change_seq();
    }
    st.selection.current = None;
    st.selection.provisional = None;
    st.selection.canvas = None;
    st.selection.eval = None;
    editor.clear_published_selection(st);
}

/// 出力 0 の寸法変化または非 1 枚画像化に伴い選択範囲と選択専用履歴を自動クリアする。
fn auto_clear_for_size_change(editor: &Editor, st: &mut State) {
    clear_active_and_published(editor, st);
    st.selection.undo_stack.clear();
    st.selection.redo_stack.clear();
    // 旧寸法の純粋選択エントリが誤って新寸法へ復元されないよう掃除する（Apply エントリは旧版への Undo で寸法も戻るため残す）
    st.selection
        .timeline_undo
        .retain(|e| !matches!(e, TimelineEntry::Selection { .. }));
    st.selection
        .timeline_redo
        .retain(|e| !matches!(e, TimelineEntry::Selection { .. }));
}

/// 現在の出力 0 の 1 枚画像としての等倍実寸の確定状態（M2：`Dim::AtMost` の未描画 `rev` を区別する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageSizeStatus {
    /// 音声・フレーム列・出力欠損など 1 枚画像ではない。
    NotSingleImage,
    /// `Dim::Exact`、または `resolved_sizes` / 現行段 0 `st.view` で実寸が確定している。
    Exact((u64, u64)),
    /// `Dim::AtMost`（`image.trim_alpha` 等）で現在 `rev` の段 0 実寸がまだ未確定（値は上限寸法）。
    UnresolvedAtMost((u64, u64)),
}

fn image_size_status(st: &State) -> ImageSizeStatus {
    let Some(shape) = st
        .plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
    else {
        return ImageSizeStatus::NotSingleImage;
    };
    match shape {
        Shape::Image {
            w: Dim::Exact(w),
            h: Dim::Exact(h),
            ..
        } => ImageSizeStatus::Exact((w, h)),
        Shape::Image { .. } => {
            if let Some(sz) = st.resolved_size(st.session.rev()) {
                return ImageSizeStatus::Exact(sz);
            }
            if st.view_rev == Some(st.session.rev())
                && let Some(view) = st.view.as_ref()
                && view.level() == 0
                && let Some(r) = view.value().frame_rect(0)
            {
                return ImageSizeStatus::Exact((u64::from(r.w), u64::from(r.h)));
            }
            ImageSizeStatus::UnresolvedAtMost(shape_size(&shape))
        }
        Shape::Frames { .. } | Shape::Audio { .. } | Shape::Font { .. } => {
            ImageSizeStatus::NotSingleImage
        }
    }
}

/// 現在の出力 0 が 1 枚の画像であれば等倍の寸法 `(w, h)` を返す（音声・フレーム列は `None`）。
fn current_image_size(st: &State) -> Option<(u64, u64)> {
    match image_size_status(st) {
        ImageSizeStatus::NotSingleImage => None,
        ImageSizeStatus::Exact(sz) | ImageSizeStatus::UnresolvedAtMost(sz) => Some(sz),
    }
}

/// 出力 0 が 1 枚の画像であることを要求し、等倍寸法 `(w, h)` と出力形を返す。
pub(super) fn require_single_image(st: &State) -> Result<((u64, u64), Shape), EditorError> {
    if st.plan_rev != st.session.rev() {
        return Err(EditorError::Invalid {
            message: "今の文書の計画を作れません".into(),
            issues: Vec::new(),
        });
    }
    let shape = st
        .plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
        .ok_or_else(|| EditorError::Invalid {
            message: "文書に出力がありません".into(),
            issues: Vec::new(),
        })?;
    if !matches!(shape, Shape::Image { .. }) {
        return Err(EditorError::Invalid {
            message: "選択範囲は 1 枚の画像にだけ使えます".into(),
            issues: Vec::new(),
        });
    }
    let size = current_image_size(st).ok_or_else(|| EditorError::Invalid {
        message: "選択範囲は 1 枚の画像にだけ使えます".into(),
        issues: Vec::new(),
    })?;
    Ok((size, shape))
}

/// 選択範囲の式木に新しい葉を `combine` モードで組み合わせる。
fn combine_expr(
    cur: Option<SelectionExpr>,
    leaf: SelectionExpr,
    combine: SelectionCombineMode,
) -> Option<SelectionExpr> {
    match combine {
        SelectionCombineMode::Replace => Some(leaf),
        SelectionCombineMode::Add => match cur {
            Some(a) => Some(SelectionExpr::Combine {
                mode: CombineMode::Add,
                a: Box::new(a),
                b: Box::new(leaf),
            }),
            None => Some(leaf),
        },
        SelectionCombineMode::Subtract => cur.map(|a| SelectionExpr::Combine {
            mode: CombineMode::Subtract,
            a: Box::new(a),
            b: Box::new(leaf),
        }),
        SelectionCombineMode::Intersect => cur.map(|a| SelectionExpr::Combine {
            mode: CombineMode::Intersect,
            a: Box::new(a),
            b: Box::new(leaf),
        }),
    }
}

/// 幾何専用選択のダミー参照入力（全タイル `Tile::Zero`・ヒープ 0 B・寸法だけで指紋が決まる）。
fn dummy_ref_input(w: u64, h: u64) -> Result<(FingerprintedInput, Shape), EditorError> {
    let w32 = u32::try_from(w).map_err(|_| EditorError::TooLarge("画像が大きすぎます".into()))?;
    let h32 = u32::try_from(h).map_err(|_| EditorError::TooLarge("画像が大きすぎます".into()))?;
    let px = Raster::zeroed(w32, h32, PixelFormat::Gray8, None)
        .map_err(|e| EditorError::from_engine("選択範囲の基準を作れません", e))?;
    let value = Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }));
    let shape = Shape::Image {
        w: Dim::Exact(w),
        h: Dim::Exact(h),
        fmt: PixelFormat::Gray8,
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"kura-selection-dummy-ref-v1");
    hasher.update(&w.to_le_bytes());
    hasher.update(&h.to_le_bytes());
    let digest = Digest(*hasher.finalize().as_bytes());
    let fp = Fingerprint(digest);
    Ok((
        FingerprintedInput {
            value,
            source: digest,
            fingerprint: fp,
        },
        shape,
    ))
}

/// 選択式木を評価するために組み立てたグラフ・入力・形。
struct SelectionEvalGraph {
    graph: Graph,
    inputs: BTreeMap<InputId, FingerprintedInput>,
    shapes: BTreeMap<InputId, Shape>,
}

/// グラフ `g` の `inputs` に指定 `(Primary, decode)` があればその `InputId` を返し、無ければ新しいスロットを追加する。
fn ensure_primary_slot_in_graph(
    g: &mut Graph,
    decode: &DecodeOptions,
) -> Result<InputId, EditorError> {
    if let Some(slot) = g
        .inputs
        .iter()
        .find(|s| s.role == InputRole::Primary && &s.decode == decode)
    {
        return Ok(slot.id);
    }
    let next_raw = g
        .inputs
        .iter()
        .map(|s| s.id.0)
        .max()
        .map_or(0, |m| m.saturating_add(1));
    if g.inputs.iter().any(|s| s.id.0 == next_raw) {
        return Err(EditorError::TooLarge(
            "入力スロット数が上限を超えています".into(),
        ));
    }
    let id = InputId(next_raw);
    g.inputs.push(InputSlot {
        id,
        role: InputRole::Primary,
        decode: decode.clone(),
    });
    Ok(id)
}

/// グラフ `g` 内に `InputRole::Fixed { hash }`（既定の `DecodeOptions`）スロットがあれば再利用し、なければ末尾に 1 つ足す（M26 段 3）。
pub(super) fn ensure_fixed_slot_in_graph(
    g: &mut Graph,
    hash: Digest,
) -> Result<InputId, EditorError> {
    let default_decode = DecodeOptions::default();
    if let Some(slot) = g
        .inputs
        .iter()
        .find(|s| s.role == InputRole::Fixed { hash } && s.decode == default_decode)
    {
        return Ok(slot.id);
    }
    let next_raw = g
        .inputs
        .iter()
        .map(|s| s.id.0)
        .max()
        .map_or(0, |m| m.saturating_add(1));
    if g.inputs.iter().any(|s| s.id.0 == next_raw) {
        return Err(EditorError::TooLarge(
            "入力スロット数が上限を超えています".into(),
        ));
    }
    let id = InputId(next_raw);
    g.inputs.push(InputSlot {
        id,
        role: InputRole::Fixed { hash },
        decode: default_decode,
    });
    Ok(id)
}

/// `fixed_pool` から `InputRole::Fixed { hash }`（既定 `DecodeOptions`）の読み込み済み値を取り出し、
/// 評価用グラフ・入力・形へ登録する。
fn resolve_fixed_for_eval(
    st: &State,
    g: &mut Graph,
    inputs: &mut BTreeMap<InputId, FingerprintedInput>,
    shapes: &mut BTreeMap<InputId, Shape>,
    hash: Digest,
) -> Result<InputId, EditorError> {
    let opt_digest = crate::edit::anchors::options_digest(&DecodeOptions::default())?;
    let loaded = st
        .fixed_pool
        .get(&(hash, opt_digest))
        .ok_or_else(|| EditorError::Invalid {
            message: "固定マスク素材がセッションへ読み込まれていません".into(),
            issues: Vec::new(),
        })?;
    let slot_id = ensure_fixed_slot_in_graph(g, hash)?;
    inputs
        .entry(slot_id)
        .or_insert_with(|| loaded.input.clone());
    shapes.entry(slot_id).or_insert(loaded.shape);
    Ok(slot_id)
}

/// 選択式木 `expr` を評価するためのグラフ・入力・形を組む。
/// - 画素を読まない式（図形・筆・元ファイルマスク・固定マスクのみ）：0 B ダミー入力の極小グラフ（必要なら `primary_pool`/`fixed_pool` から追加）。
/// - 画素を読む式（`Wand`・`ColorRange` を含む）：現在の文書グラフの末尾へ式木を継ぎ足す（主入力・固定素材・作業色空間を継承）。
fn build_selection_eval_graph(
    st: &State,
    expr: &SelectionExpr,
    full: (u64, u64),
) -> Result<SelectionEvalGraph, EditorError> {
    expr.check_limits()?;
    if !expr.reads_image_pixels() {
        let (dummy, shape) = dummy_ref_input(full.0, full.1)?;
        let mut g = Graph::new_single();
        let mut inputs = BTreeMap::from([(InputId(0), dummy)]);
        let mut shapes = BTreeMap::from([(InputId(0), shape)]);
        let mut sub_nodes = Vec::new();
        let mut fixed_hashes: Vec<Digest> = Vec::new();
        let mut primary_decodes: Vec<DecodeOptions> = Vec::new();
        // 先に式木から必要な Primary / Fixed スロットを確定してから展開する
        let root_idx = expr.expand_into(
            SubgraphPort::Input { id: InputId(0) },
            &mut sub_nodes,
            &mut |req| match req {
                MaskSlotRequest::Primary(decode) => {
                    let opt_digest = crate::edit::anchors::options_digest(decode)?;
                    if !st.primary_pool.contains_key(&opt_digest) {
                        return Err(EditorError::Invalid {
                            message: "元のマスク入力が読み込まれていません".into(),
                            issues: Vec::new(),
                        });
                    }
                    let slot_id = ensure_primary_slot_in_graph(&mut g, decode)?;
                    primary_decodes.push(decode.clone());
                    Ok(slot_id)
                }
                MaskSlotRequest::Fixed(hash) => {
                    let opt_digest =
                        crate::edit::anchors::options_digest(&DecodeOptions::default())?;
                    if !st.fixed_pool.contains_key(&(hash, opt_digest)) {
                        return Err(EditorError::Invalid {
                            message: "固定マスク素材がセッションへ読み込まれていません".into(),
                            issues: Vec::new(),
                        });
                    }
                    let slot_id = ensure_fixed_slot_in_graph(&mut g, hash)?;
                    fixed_hashes.push(hash);
                    Ok(slot_id)
                }
            },
        )?;
        for decode in primary_decodes {
            let opt_digest = crate::edit::anchors::options_digest(&decode)?;
            if let Some(loaded) = st.primary_pool.get(&opt_digest)
                && let Some(slot) = g
                    .inputs
                    .iter()
                    .find(|s| s.role == InputRole::Primary && s.decode == decode)
            {
                inputs
                    .entry(slot.id)
                    .or_insert_with(|| loaded.input.clone());
                shapes.entry(slot.id).or_insert(loaded.shape);
            }
        }
        for hash in fixed_hashes {
            let _ = resolve_fixed_for_eval(st, &mut g, &mut inputs, &mut shapes, hash)?;
        }
        let base_id = g.next_id;
        let added = sub_nodes.len() as u32;
        for (i, sn) in sub_nodes.into_iter().enumerate() {
            let id = NodeId(base_id + i as u32);
            let node_inputs = sn
                .inputs
                .into_iter()
                .map(|p| match p {
                    SubgraphPort::Input { id } => PortRef::Input { id },
                    SubgraphPort::Node { id } => PortRef::Node { id },
                    SubgraphPort::New { index } => PortRef::Node {
                        id: NodeId(base_id + index as u32),
                    },
                })
                .collect();
            g.nodes.push(Node {
                id,
                op: sn.op,
                v: sn.v,
                params: sn.params,
                inputs: node_inputs,
                seed: sn.seed.unwrap_or(u64::from(id.0)),
                enabled: sn.enabled,
                meta: None,
            });
        }
        g.next_id = base_id.saturating_add(added);
        if let Some(out) = g.outputs.iter_mut().find(|o| o.id == OutputId(0)) {
            out.from = PortRef::Node {
                id: NodeId(base_id + root_idx as u32),
            };
            out.quantize = None;
        }
        return Ok(SelectionEvalGraph {
            graph: g,
            inputs,
            shapes,
        });
    }

    let snap = st.session.current();
    let mut g = snap.to_graph();
    let mut shapes = st.shapes_for(snap);
    let mut inputs = st.inputs.clone();
    let base_port = g
        .outputs
        .iter()
        .find(|o| o.id == st.output)
        .map(|o| o.from)
        .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?;
    let sub_base = port_to_subgraph(base_port);
    let mut sub_nodes = Vec::new();
    let mut primary_decodes: Vec<DecodeOptions> = Vec::new();
    let mut fixed_hashes: Vec<Digest> = Vec::new();
    let root_idx = expr.expand_into(sub_base, &mut sub_nodes, &mut |req| match req {
        MaskSlotRequest::Primary(decode) => {
            let opt_digest = crate::edit::anchors::options_digest(decode)?;
            if !st.primary_pool.contains_key(&opt_digest) {
                return Err(EditorError::Invalid {
                    message: "元のマスク入力が読み込まれていません".into(),
                    issues: Vec::new(),
                });
            }
            let slot_id = ensure_primary_slot_in_graph(&mut g, decode)?;
            primary_decodes.push(decode.clone());
            Ok(slot_id)
        }
        MaskSlotRequest::Fixed(hash) => {
            let opt_digest = crate::edit::anchors::options_digest(&DecodeOptions::default())?;
            if !st.fixed_pool.contains_key(&(hash, opt_digest)) {
                return Err(EditorError::Invalid {
                    message: "固定マスク素材がセッションへ読み込まれていません".into(),
                    issues: Vec::new(),
                });
            }
            let slot_id = ensure_fixed_slot_in_graph(&mut g, hash)?;
            fixed_hashes.push(hash);
            Ok(slot_id)
        }
    })?;
    for decode in primary_decodes {
        let opt_digest = crate::edit::anchors::options_digest(&decode)?;
        if let Some(loaded) = st.primary_pool.get(&opt_digest)
            && let Some(slot) = g
                .inputs
                .iter()
                .find(|s| s.role == InputRole::Primary && s.decode == decode)
        {
            inputs
                .entry(slot.id)
                .or_insert_with(|| loaded.input.clone());
            shapes.entry(slot.id).or_insert(loaded.shape);
        }
    }
    for hash in fixed_hashes {
        let _ = resolve_fixed_for_eval(st, &mut g, &mut inputs, &mut shapes, hash)?;
    }
    let base_id = g.next_id;
    let added = sub_nodes.len() as u32;
    for (i, sn) in sub_nodes.into_iter().enumerate() {
        let id = NodeId(base_id + i as u32);
        let node_inputs = sn
            .inputs
            .into_iter()
            .map(|p| match p {
                SubgraphPort::Input { id } => PortRef::Input { id },
                SubgraphPort::Node { id } => PortRef::Node { id },
                SubgraphPort::New { index } => PortRef::Node {
                    id: NodeId(base_id + index as u32),
                },
            })
            .collect();
        g.nodes.push(Node {
            id,
            op: sn.op,
            v: sn.v,
            params: sn.params,
            inputs: node_inputs,
            seed: sn.seed.unwrap_or(u64::from(id.0)),
            enabled: sn.enabled,
            meta: None,
        });
    }
    g.next_id = base_id.saturating_add(added);
    g.outputs.retain(|o| o.id == st.output);
    if let Some(out) = g.outputs.iter_mut().find(|o| o.id == st.output) {
        out.from = PortRef::Node {
            id: NodeId(base_id + root_idx as u32),
        };
        out.quantize = None;
    }
    Ok(SelectionEvalGraph {
        graph: g,
        inputs,
        shapes,
    })
}

/// マスク値 `pv`（`Gray8` または `Gray16`）を走査し、非空タイル一覧（`Tile::Zero` と全ゼロを除外）と等倍座標系の外接矩形を求める。
/// `gray8_delivery` が真のとき、`Gray16` 画素は `down16(v) > 0` で非空判定する（`serve_mask` の 404 条件と一致）。
pub(super) fn scan_mask_tiles(
    pv: &PartialValue,
    full: (u64, u64),
    level: u8,
    gray8_delivery: bool,
) -> (Vec<[u32; 2]>, Option<IRect>) {
    let (Some(rect), Some(valid)) = (pv.frame_rect(0), pv.valid(0)) else {
        return (Vec::new(), None);
    };
    let fmt = pv.format().unwrap_or(PixelFormat::Gray8);
    let is_g16 = fmt == PixelFormat::Gray16;
    let mut tiles = Vec::new();
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut any = false;

    for ty in 0..valid.tiles_y() {
        for tx in 0..valid.tiles_x() {
            if !valid.contains(tx, ty) || pv.is_zero_tile(0, tx, ty) {
                continue;
            }
            let Ok(bytes) = pv.tile(0, tx, ty) else {
                continue;
            };
            let ox = tx.saturating_mul(VIEW_TILE);
            let oy = ty.saturating_mul(VIEW_TILE);
            if ox >= rect.w || oy >= rect.h {
                continue;
            }
            let tw = VIEW_TILE.min(rect.w - ox);
            let th = VIEW_TILE.min(rect.h - oy);
            let mut tile_any = false;
            if is_g16 {
                for ly in 0..th {
                    let row = (ly as usize) * (tw as usize) * 2;
                    for lx in 0..tw {
                        let off = row + (lx as usize) * 2;
                        if off + 1 >= bytes.len() {
                            break;
                        }
                        let v16 = u16::from_le_bytes([bytes[off], bytes[off + 1]]);
                        let nonzero = if gray8_delivery {
                            down16(u32::from(v16)) > 0
                        } else {
                            v16 > 0
                        };
                        if nonzero {
                            tile_any = true;
                            let x = ox + lx;
                            let y = oy + ly;
                            min_x = min_x.min(x);
                            min_y = min_y.min(y);
                            max_x = max_x.max(x);
                            max_y = max_y.max(y);
                        }
                    }
                }
            } else {
                for ly in 0..th {
                    let row = (ly as usize) * (tw as usize);
                    for lx in 0..tw {
                        let off = row + (lx as usize);
                        if off >= bytes.len() {
                            break;
                        }
                        if bytes[off] > 0 {
                            tile_any = true;
                            let x = ox + lx;
                            let y = oy + ly;
                            min_x = min_x.min(x);
                            min_y = min_y.min(y);
                            max_x = max_x.max(x);
                            max_y = max_y.max(y);
                        }
                    }
                }
            }
            if tile_any {
                any = true;
                tiles.push([tx, ty]);
            }
        }
    }

    if !any {
        return (tiles, None);
    }
    let shift = u32::from(level.min(16));
    let x0 = (u64::from(min_x) << shift).min(full.0);
    let y0 = (u64::from(min_y) << shift).min(full.1);
    let x1 = (u64::from(max_x + 1) << shift).min(full.0);
    let y1 = (u64::from(max_y + 1) << shift).min(full.1);
    let bounds = if x1 > x0 && y1 > y0 {
        match (
            i64::try_from(x0),
            i64::try_from(y0),
            u32::try_from(x1 - x0),
            u32::try_from(y1 - y0),
        ) {
            (Ok(x), Ok(y), Ok(w), Ok(h)) => Some(IRect::new(x, y, w, h)),
            _ => None,
        }
    } else {
        None
    };
    (tiles, bounds)
}

/// 選択式木の評価結果。
struct EvaluatedSelection {
    value: PartialValue,
    level: u8,
    canvas: (u64, u64),
    bounds: Option<IRect>,
    tiles: Vec<[u32; 2]>,
}

/// 選択式木 `expr` を指定段 `want_level` で評価する。
/// 予算確保（`admit_preview`）は必ずプレビュープールの外で行い、`SeamLastGuard` で通常表示の継ぎ目を保護する。
fn evaluate_selection_expr(
    editor: &Editor,
    st: &mut State,
    expr: &SelectionExpr,
    full: (u64, u64),
    want_level: u8,
    mon: &dyn Monitor,
) -> Result<EvaluatedSelection, EditorError> {
    let eval = build_selection_eval_graph(st, expr, full)?;
    let out_id = if expr.reads_image_pixels() {
        st.output
    } else {
        OutputId(0)
    };
    let plan = editor
        .runtime
        .preview(|e| e.compile(&eval.graph, &eval.shapes))
        .map_err(|e| {
            EditorError::from_engine("選択範囲の計画を作れません", EngineError::Invalid(e))
        })?;
    let lp = editor
        .runtime
        .preview(|e| e.plan_level(&plan, want_level))
        .map_err(|e| EditorError::from_engine("選択範囲の段の計画を作れません", e))?;
    let level = lp.plan.level();
    let lp_inputs = plan_inputs(&lp.plan, &eval.inputs);
    let spec = EstimateSpec::new(0).all_inputs(&lp.plan, Source::Held);
    if let Err(e) = editor.runtime.admit_preview(
        &lp.plan,
        spec.clone(),
        &lp_inputs,
        &mut st.cache,
        &mut st.lease,
    ) {
        return Err(admit_err(editor, &lp.plan, spec, st, e));
    }
    let req = AreaRequest {
        output: out_id,
        area: Area::All,
    };
    let seams = lp.plan.seam_node_ids();
    let rendered = {
        let guard = SeamLastGuard::new(&mut st.cache, &seams);
        editor
            .runtime
            .preview(|e| e.render_area(&lp.plan, &lp_inputs, guard.cache, &req, None, mon))
    };
    settle(st);
    let ar = rendered.map_err(|e| EditorError::from_engine("選択範囲を描けません", e))?;
    let canvas = shape_size(&ar.value.shape());
    let (tiles, bounds) = scan_mask_tiles(&ar.value, full, level, true);
    Ok(EvaluatedSelection {
        value: ar.value,
        level,
        canvas,
        bounds,
        tiles,
    })
}

/// 選択式木を評価して `st.selection.eval` と `Editor::published` を更新する。
fn evaluate_and_publish(
    editor: &Editor,
    st: &mut State,
    vp: &ImageViewport,
    mon: &dyn Monitor,
) -> Result<(), EditorError> {
    let Some(expr) = st.selection.effective_expr().cloned() else {
        st.selection.eval = None;
        editor.clear_published_selection(st);
        return Ok(());
    };
    let (full, full_shape) = require_single_image(st)?;
    let want = view_level(&full_shape, vp.scale, vp.interacting, st.pixel_art);
    let eval = evaluate_selection_expr(editor, st, &expr, full, want, mon)?;
    let generation = st.selection.alloc_gen();
    let empty = eval.tiles.is_empty();
    editor.publish_selection(
        st,
        PublishedSelection {
            generation,
            level: eval.level,
            value: eval.value,
        },
    );
    st.selection.canvas = Some(full);
    st.selection.eval = Some(EvalMeta {
        generation,
        rev: st.session.rev(),
        level: eval.level,
        full,
        canvas: eval.canvas,
        bounds: eval.bounds,
        tiles: eval.tiles,
        empty,
    });
    Ok(())
}

/// 選択式木を評価して公開する。失敗時は古い世代の公開マスクが残って新しい式と食い違わないようクリアする（M3）。
pub(super) fn evaluate_and_publish_or_clear(
    editor: &Editor,
    st: &mut State,
    vp: &ImageViewport,
    mon: &dyn Monitor,
) -> Result<(), EditorError> {
    if let Err(e) = evaluate_and_publish(editor, st, vp, mon) {
        st.selection.eval = None;
        editor.clear_published_selection(st);
        return Err(e);
    }
    Ok(())
}

/// `MaskPaintAction` の JSON 配列を検証・復号する。
fn parse_mask_paint_actions(raw: Vec<Json>) -> Result<Vec<MaskPaintAction>, EditorError> {
    if raw.is_empty() {
        return Err(EditorError::Invalid {
            message: "筆の動作がありません".into(),
            issues: Vec::new(),
        });
    }
    let mut actions = Vec::with_capacity(raw.len());
    for v in raw {
        let a: MaskPaintAction = serde_json::from_value(v).map_err(|e| EditorError::Invalid {
            message: format!("マスク筆の引数が正しくありません：{e}"),
            issues: Vec::new(),
        })?;
        a.check().map_err(|msg| EditorError::Invalid {
            message: msg,
            issues: Vec::new(),
        })?;
        actions.push(a);
    }
    Ok(actions)
}

/// 選択範囲の操作（`edit_selection_op` の本体）。
/// `EditSession`（文書履歴・`dirty`・下書き）を一切変えず、`View`・`preview: true` の仮評価だけを独立 `selection_latest` で間引く。
/// 確定操作は古いプレビューを止めつつ自身は `editor.cancel` で完走し、後続の `View` やプレビューで確定状態が失われないようにする（C3）。
pub fn selection_op(
    env: &EditorEnv<'_>,
    session: &str,
    op: SelectionOp,
    vp: &ImageViewport,
) -> Result<SelectionOpOutcome, EditorError> {
    let editor = editor_of(env, session)?;
    let supersedeable = op.is_supersedeable();
    let ticket = editor.selection_latest.issue(editor.cancel.clone());
    editor.selection_latest.supersede(ticket.generation());
    let (res, evicted_pins) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        let res = selection_op_locked(&editor, st, op, vp, supersedeable, &ticket);
        let evicted = super::sync_ml_pins(st);
        (res, evicted)
    };
    super::drop_ml_pins_outside_lock(&editor.library, evicted_pins);
    res
}

fn selection_op_locked(
    editor: &Editor,
    st: &mut State,
    op: SelectionOp,
    vp: &ImageViewport,
    supersedeable: bool,
    ticket: &kura_engine::monitor::Ticket,
) -> Result<SelectionOpOutcome, EditorError> {
    if editor.cancel.canceled() {
        return Err(EditorError::Canceled);
    }
    if supersedeable && ticket.canceled() {
        return Ok(SelectionOpOutcome::Superseded);
    }
    let mon: &dyn Monitor = if supersedeable {
        ticket
    } else {
        editor.cancel.as_ref()
    };
    let (full, full_shape) = match require_single_image(st) {
        Ok(ok) => ok,
        Err(e) => return Ok(SelectionOpOutcome::Failed(e.problem())),
    };
    let want = view_level(&full_shape, vp.scale, vp.interacting, st.pixel_art);

    // 確定済みの寸法が前回の選択範囲と異なっていれば先に自動クリア（Dim::AtMost の未確定 rev では保留）
    if matches!(image_size_status(st), ImageSizeStatus::Exact(exact_full) if st.selection.canvas.is_some_and(|prev| prev != exact_full))
    {
        auto_clear_for_size_change(editor, st);
    }

    // 1 つの網羅的 match で制御系と式木生成系を処理する（unreachable!() なし・M3）
    let (candidate, is_preview): (Option<SelectionExpr>, bool) = match op {
        SelectionOp::View => {
            if let Err(e) = evaluate_and_publish(editor, st, vp, mon) {
                return selection_err_to_outcome(editor, e);
            }
            return Ok(SelectionOpOutcome::Shown(Box::new(st.selection.summary(
                full,
                st.session.can_undo(),
                st.session.can_redo(),
            ))));
        }
        SelectionOp::CommitPreview => {
            if let Some(prov) = st.selection.provisional.take() {
                st.selection.bump_change_seq();
                let prev = st.selection.current.clone();
                if prev.as_ref() != Some(&prov) {
                    st.session.seal();
                    st.selection.push_selection_undo(prev.clone());
                    st.selection.push_timeline(TimelineEntry::Selection {
                        before: prev,
                        after: Some(prov.clone()),
                        canvas: full,
                    });
                    st.selection.current = Some(prov);
                }
                // 直前に同じ段で評価済みなら再評価せずそのまま確定できる
                if st
                    .selection
                    .eval
                    .as_ref()
                    .is_none_or(|ev| ev.level != want || ev.full != full)
                    && let Err(e) = evaluate_and_publish_or_clear(editor, st, vp, mon)
                {
                    return selection_err_to_outcome(editor, e);
                }
            }
            return Ok(SelectionOpOutcome::Shown(Box::new(st.selection.summary(
                full,
                st.session.can_undo(),
                st.session.can_redo(),
            ))));
        }
        SelectionOp::CancelPreview => {
            if st.selection.provisional.take().is_some() {
                st.selection.bump_change_seq();
                if let Err(e) = evaluate_and_publish_or_clear(editor, st, vp, mon) {
                    return selection_err_to_outcome(editor, e);
                }
            }
            return Ok(SelectionOpOutcome::Shown(Box::new(st.selection.summary(
                full,
                st.session.can_undo(),
                st.session.can_redo(),
            ))));
        }
        SelectionOp::Undo => {
            let had_prov = st.selection.provisional.take().is_some();
            if let Some(prev) = st.selection.undo_stack.pop_back() {
                st.selection.bump_change_seq();
                st.session.seal();
                let cur = st.selection.current.replace_with_opt(prev.clone());
                st.selection.redo_stack.push(cur.clone());
                // 統合タイムライン末尾も純粋選択なら同期して移動する
                if matches!(
                    st.selection.timeline_undo.back(),
                    Some(TimelineEntry::Selection { .. })
                ) && let Some(e) = st.selection.timeline_undo.pop_back()
                {
                    st.selection.timeline_redo.push(e);
                }
                if let Err(e) = evaluate_and_publish_or_clear(editor, st, vp, mon) {
                    return selection_err_to_outcome(editor, e);
                }
            } else if had_prov {
                st.selection.bump_change_seq();
                if let Err(e) = evaluate_and_publish_or_clear(editor, st, vp, mon) {
                    return selection_err_to_outcome(editor, e);
                }
            }
            return Ok(SelectionOpOutcome::Shown(Box::new(st.selection.summary(
                full,
                st.session.can_undo(),
                st.session.can_redo(),
            ))));
        }
        SelectionOp::Redo => {
            let had_prov = st.selection.provisional.take().is_some();
            if let Some(next) = st.selection.redo_stack.pop() {
                st.selection.bump_change_seq();
                st.session.seal();
                let cur = st.selection.current.replace_with_opt(next.clone());
                if st.selection.undo_stack.len() >= SELECTION_HISTORY_MAX {
                    st.selection.undo_stack.pop_front();
                }
                st.selection.undo_stack.push_back(cur);
                if matches!(
                    st.selection.timeline_redo.last(),
                    Some(TimelineEntry::Selection { .. })
                ) && let Some(e) = st.selection.timeline_redo.pop()
                {
                    st.selection.timeline_undo.push_back(e);
                }
                if let Err(e) = evaluate_and_publish_or_clear(editor, st, vp, mon) {
                    return selection_err_to_outcome(editor, e);
                }
            } else if had_prov {
                st.selection.bump_change_seq();
                if let Err(e) = evaluate_and_publish_or_clear(editor, st, vp, mon) {
                    return selection_err_to_outcome(editor, e);
                }
            }
            return Ok(SelectionOpOutcome::Shown(Box::new(st.selection.summary(
                full,
                st.session.can_undo(),
                st.session.can_redo(),
            ))));
        }
        SelectionOp::Shape {
            kind,
            rect,
            path,
            fill_rule,
            antialias,
            combine,
            preview,
        } => {
            let leaf = SelectionExpr::Shape(ShapeParams {
                kind,
                rect,
                path,
                fill_rule,
                antialias,
                format: MaskFormat::Gray8,
            });
            (
                combine_expr(st.selection.current.clone(), leaf, combine),
                preview,
            )
        }
        SelectionOp::Wand {
            at,
            tolerance,
            connectivity,
            contiguous,
            combine,
            preview,
        } => {
            let leaf = SelectionExpr::Wand(WandParams {
                at,
                tolerance,
                connectivity,
                contiguous,
                format: MaskFormat::Gray8,
            });
            (
                combine_expr(st.selection.current.clone(), leaf, combine),
                preview,
            )
        }
        SelectionOp::ColorRange {
            color,
            tolerance,
            softness,
            combine,
            preview,
        } => {
            let leaf = SelectionExpr::ColorRange(ColorRangeParams {
                color,
                tolerance,
                softness,
                format: MaskFormat::Gray8,
            });
            (
                combine_expr(st.selection.current.clone(), leaf, combine),
                preview,
            )
        }
        SelectionOp::Paint { actions: raw } => {
            let actions = match parse_mask_paint_actions(raw) {
                Ok(a) => a,
                Err(e) => return Ok(SelectionOpOutcome::Failed(e.problem())),
            };
            let next = match st.selection.current.clone() {
                Some(SelectionExpr::Paint {
                    base,
                    actions: mut existing,
                }) => {
                    existing.extend(actions);
                    Some(SelectionExpr::Paint {
                        base,
                        actions: existing,
                    })
                }
                Some(other) => Some(SelectionExpr::Paint {
                    base: Some(Box::new(other)),
                    actions,
                }),
                None => {
                    // 空選択への減算ストロークのみなら空のまま（無意味なノードを積まない）
                    if actions.iter().all(|a| a.mode == MaskPaintMode::Subtract) {
                        None
                    } else {
                        Some(SelectionExpr::Paint {
                            base: None,
                            actions,
                        })
                    }
                }
            };
            (next, false)
        }
        SelectionOp::Refine {
            morph,
            feather,
            invert,
            preview,
        } => {
            if !(-100..=100).contains(&morph)
                || !feather.is_finite()
                || !(0.0..=250.0).contains(&feather)
            {
                return Ok(SelectionOpOutcome::Failed(Problem {
                    code: ProblemCode::Invalid,
                    message: "選択範囲の整え引数が範囲の外です".into(),
                    issues: Vec::new(),
                }));
            }
            let Some(cur) = st.selection.current.clone() else {
                return Ok(SelectionOpOutcome::Failed(Problem {
                    code: ProblemCode::Invalid,
                    message: "整える選択範囲がありません".into(),
                    issues: Vec::new(),
                }));
            };
            let base = match cur {
                SelectionExpr::Refine { base, .. } => *base,
                other => other,
            };
            let next = if morph == 0 && feather <= 0.0 && !invert {
                Some(base)
            } else {
                Some(SelectionExpr::Refine {
                    base: Box::new(base),
                    morph,
                    feather,
                    invert,
                })
            };
            (next, preview)
        }
        SelectionOp::Transform {
            corners,
            filter,
            preview,
        } => {
            let Some(cur) = st.selection.current.clone() else {
                return Ok(SelectionOpOutcome::Failed(Problem {
                    code: ProblemCode::Invalid,
                    message: "変形する選択範囲がありません".into(),
                    issues: Vec::new(),
                }));
            };
            let params = TransformParams {
                corners,
                canvas: TransformCanvas::Keep,
                outside: OutsideFill::Mask,
                filter,
                preview_bounds: None,
            };
            let next = if kura_engine::ops::image::transform::is_identity(&params) {
                Some(cur)
            } else {
                Some(SelectionExpr::Transform {
                    base: Box::new(cur),
                    params,
                })
            };
            (next, preview)
        }
        SelectionOp::Warp {
            cols,
            rows,
            points,
            filter,
            preview,
        } => {
            let Some(cur) = st.selection.current.clone() else {
                return Ok(SelectionOpOutcome::Failed(Problem {
                    code: ProblemCode::Invalid,
                    message: "変形する選択範囲がありません".into(),
                    issues: Vec::new(),
                }));
            };
            let params = WarpParams {
                cols,
                rows,
                points,
                canvas: TransformCanvas::Keep,
                outside: OutsideFill::Mask,
                filter,
                preview_bounds: None,
                preview_level: 0,
            };
            let next = if kura_engine::ops::image::warp::is_identity(&params) {
                Some(cur)
            } else {
                Some(SelectionExpr::Warp {
                    base: Box::new(cur),
                    params,
                })
            };
            (next, preview)
        }
        SelectionOp::SelectAll => {
            let (Some(fw), Some(fh)) = (full.0.checked_mul(256), full.1.checked_mul(256)) else {
                return Ok(SelectionOpOutcome::Failed(Problem {
                    code: ProblemCode::TooLarge,
                    message: "画像が大きすぎます".into(),
                    issues: Vec::new(),
                }));
            };
            let leaf = SelectionExpr::Shape(ShapeParams {
                kind: ShapeKind::Rect,
                rect: FixedRect {
                    x: 0,
                    y: 0,
                    w: fw,
                    h: fh,
                },
                path: Vec::new(),
                fill_rule: FillRule::Nonzero,
                antialias: false,
                format: MaskFormat::Gray8,
            });
            (Some(leaf), false)
        }
        SelectionOp::Invert => {
            let next = match st.selection.current.clone() {
                None => {
                    let (Some(fw), Some(fh)) = (full.0.checked_mul(256), full.1.checked_mul(256))
                    else {
                        return Ok(SelectionOpOutcome::Failed(Problem {
                            code: ProblemCode::TooLarge,
                            message: "画像が大きすぎます".into(),
                            issues: Vec::new(),
                        }));
                    };
                    Some(SelectionExpr::Shape(ShapeParams {
                        kind: ShapeKind::Rect,
                        rect: FixedRect {
                            x: 0,
                            y: 0,
                            w: fw,
                            h: fh,
                        },
                        path: Vec::new(),
                        fill_rule: FillRule::Nonzero,
                        antialias: false,
                        format: MaskFormat::Gray8,
                    }))
                }
                Some(SelectionExpr::Refine {
                    base,
                    morph,
                    feather,
                    invert,
                }) => {
                    let flipped = !invert;
                    if morph == 0 && feather <= 0.0 && !flipped {
                        Some(*base)
                    } else {
                        Some(SelectionExpr::Refine {
                            base,
                            morph,
                            feather,
                            invert: flipped,
                        })
                    }
                }
                Some(other) => Some(SelectionExpr::Refine {
                    base: Box::new(other),
                    morph: 0,
                    feather: 0.0,
                    invert: true,
                }),
            };
            (next, false)
        }
        SelectionOp::Clear => (None, false),
        SelectionOp::LoadFromNode { node, combine } => {
            let loaded = match extract_selection_from_node(st, node) {
                Ok(e) => e,
                Err(e) => return Ok(SelectionOpOutcome::Failed(e.problem())),
            };
            (
                combine_expr(st.selection.current.clone(), loaded, combine),
                false,
            )
        }
    };

    // 候補を先に評価（コンパイル・検証・描画）。失敗・中断時は状態を一切変更しない
    let eval_res = match &candidate {
        Some(expr) => match evaluate_selection_expr(editor, st, expr, full, want, mon) {
            Ok(v) => Some(v),
            Err(e) => return selection_err_to_outcome(editor, e),
        },
        None => None,
    };

    if is_preview {
        if st.selection.provisional != candidate {
            st.selection.bump_change_seq();
        }
        st.selection.provisional = candidate;
    } else {
        let had_prov = st.selection.provisional.take().is_some();
        let prev = st.selection.current.clone();
        if prev != candidate {
            st.selection.bump_change_seq();
            st.session.seal();
            st.selection.push_selection_undo(prev.clone());
            st.selection.push_timeline(TimelineEntry::Selection {
                before: prev,
                after: candidate.clone(),
                canvas: full,
            });
            st.selection.current = candidate;
        } else if had_prov {
            st.selection.bump_change_seq();
        }
    }

    match eval_res {
        Some(eval) => {
            let generation = st.selection.alloc_gen();
            let empty = eval.tiles.is_empty();
            editor.publish_selection(
                st,
                PublishedSelection {
                    generation,
                    level: eval.level,
                    value: eval.value,
                },
            );
            st.selection.canvas = Some(full);
            st.selection.eval = Some(EvalMeta {
                generation,
                rev: st.session.rev(),
                level: eval.level,
                full,
                canvas: eval.canvas,
                bounds: eval.bounds,
                tiles: eval.tiles,
                empty,
            });
        }
        None => {
            st.selection.eval = None;
            st.selection.canvas = None;
            editor.clear_published_selection(st);
        }
    }

    Ok(SelectionOpOutcome::Shown(Box::new(st.selection.summary(
        full,
        st.session.can_undo(),
        st.session.can_redo(),
    ))))
}

/// 固定素材マスク `hash`（`fixed_pool` に読込済み）を現在の画面選択範囲へ `combine` モードで合成し、
/// 選択履歴・統合タイムライン・公開タイルを更新する（M26 段 3 `edit_ml_select` 専用）。
pub(super) fn apply_fixed_mask_selection(
    editor: &Editor,
    st: &mut State,
    hash: Digest,
    combine: SelectionCombineMode,
    vp: &ImageViewport,
    mon: &dyn Monitor,
) -> Result<SelectionSummary, EditorError> {
    let (full, full_shape) = require_single_image(st)?;
    let want = view_level(&full_shape, vp.scale, vp.interacting, st.pixel_art);
    if matches!(image_size_status(st), ImageSizeStatus::Exact(exact_full) if st.selection.canvas.is_some_and(|prev| prev != exact_full))
    {
        auto_clear_for_size_change(editor, st);
    }
    let leaf = SelectionExpr::FixedMask { hash };
    let candidate = combine_expr(st.selection.current.clone(), leaf, combine);
    let eval_res = match &candidate {
        Some(expr) => Some(evaluate_selection_expr(editor, st, expr, full, want, mon)?),
        None => None,
    };

    let had_prov = st.selection.provisional.take().is_some();
    let prev = st.selection.current.clone();
    if prev != candidate {
        st.selection.bump_change_seq();
        st.session.seal();
        st.selection.push_selection_undo(prev.clone());
        st.selection.push_timeline(TimelineEntry::Selection {
            before: prev,
            after: candidate.clone(),
            canvas: full,
        });
        st.selection.current = candidate;
    } else if had_prov {
        st.selection.bump_change_seq();
    }

    match eval_res {
        Some(eval) => {
            let generation = st.selection.alloc_gen();
            let empty = eval.tiles.is_empty();
            editor.publish_selection(
                st,
                PublishedSelection {
                    generation,
                    level: eval.level,
                    value: eval.value,
                },
            );
            st.selection.canvas = Some(full);
            st.selection.eval = Some(EvalMeta {
                generation,
                rev: st.session.rev(),
                level: eval.level,
                full,
                canvas: eval.canvas,
                bounds: eval.bounds,
                tiles: eval.tiles,
                empty,
            });
        }
        None => {
            st.selection.eval = None;
            st.selection.canvas = None;
            editor.clear_published_selection(st);
        }
    }

    Ok(st
        .selection
        .summary(full, st.session.can_undo(), st.session.can_redo()))
}

fn selection_err_to_outcome(
    editor: &Editor,
    e: EditorError,
) -> Result<SelectionOpOutcome, EditorError> {
    if matches!(e, EditorError::Canceled) {
        if editor.cancel.canceled() {
            Err(EditorError::Canceled)
        } else {
            Ok(SelectionOpOutcome::Superseded)
        }
    } else {
        Ok(SelectionOpOutcome::Failed(e.problem()))
    }
}

/// 補助トレイト：`Option<T>` を別の `Option<T>` で差し替えて前の値を返す。
trait ReplaceOpt<T> {
    fn replace_with_opt(&mut self, next: Option<T>) -> Option<T>;
}

impl<T> ReplaceOpt<T> for Option<T> {
    fn replace_with_opt(&mut self, next: Option<T>) -> Option<T> {
        std::mem::replace(self, next)
    }
}

// ===== 確定済みマスク枝の読み戻し（段 6：`［選択範囲に戻す］`）＆プレビュー配信 =====

/// 合流ノード（`layer.blend` / `mask.fill` / `mask.erase`）のマスク入力ポート添字と参照を返す。
fn node_mask_port(node: &Node) -> Option<(usize, PortRef)> {
    match node.op.as_str() {
        "layer.blend" => node.inputs.get(2).copied().map(|p| (2, p)),
        "mask.fill" | "mask.erase" => node.inputs.get(1).copied().map(|p| (1, p)),
        _ => None,
    }
}

/// 指定ノードが出力 0 の背骨上（またはレイヤー階層内）にあり、下流（および祖先分離グループ）に座標系・種類を変える
/// 有効操作がないこと（出力 0 座標系と一致すること）を検証する。
pub(super) fn ensure_downstream_identity(
    plan: &kura_engine::render::Plan,
    output: OutputId,
    node_id: NodeId,
    no_chain_msg: &str,
    non_identity_msg: &str,
) -> Result<(), EditorError> {
    ensure_downstream_identity_slice(plan, output, node_id, false, no_chain_msg, non_identity_msg)
}

/// 指定ノード自身を含めて出力 0 までの下流に座標系・種類を変える有効操作がないことを検証する（挿入位置チェック用）。
pub(super) fn ensure_downstream_identity_including(
    plan: &kura_engine::render::Plan,
    output: OutputId,
    node_id: NodeId,
    no_chain_msg: &str,
    non_identity_msg: &str,
) -> Result<(), EditorError> {
    ensure_downstream_identity_slice(plan, output, node_id, true, no_chain_msg, non_identity_msg)
}

fn ensure_downstream_identity_slice(
    plan: &kura_engine::render::Plan,
    output: OutputId,
    node_id: NodeId,
    include_self: bool,
    no_chain_msg: &str,
    non_identity_msg: &str,
) -> Result<(), EditorError> {
    let links = plan
        .spine_space_chain(output)
        .ok_or_else(|| EditorError::Invalid {
            message: no_chain_msg.into(),
            issues: Vec::new(),
        })?;
    let pos = links
        .iter()
        .position(|l| l.node == node_id)
        .ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} は出力につながっていません", node_id.0),
            issues: Vec::new(),
        })?;
    let start = if include_self { pos } else { pos + 1 };
    for link in &links[start..] {
        if !link.enabled {
            continue;
        }
        if link.space != SpaceMap::Identity
            || link.input.kind() != link.output.kind()
            || link.op == "image.trim_alpha"
        {
            return Err(EditorError::Invalid {
                message: non_identity_msg.into(),
                issues: Vec::new(),
            });
        }
    }
    Ok(())
}

/// グループ・クリッピング階層内のノードも含め、マスク／描画が出力 0 座標系と一致することを検証する（M22 段 2）。
pub(super) fn ensure_downstream_identity_for_layer(
    plan: &kura_engine::render::Plan,
    graph: &Graph,
    output: OutputId,
    node_id: NodeId,
    no_chain_msg: &str,
    non_identity_msg: &str,
) -> Result<(), EditorError> {
    let links = plan
        .spine_space_chain(output)
        .ok_or_else(|| EditorError::Invalid {
            message: no_chain_msg.into(),
            issues: Vec::new(),
        })?;
    if links.iter().any(|l| l.node == node_id) {
        return ensure_downstream_identity(plan, output, node_id, no_chain_msg, non_identity_msg);
    }
    // 背骨外（グループ子／クリップ子）の場合：レイヤー階層を遡って祖先分離グループの幾何変換を検証し、
    // 最上位 Root 祖先から出力 0 までの下流恒等性を確かめる。
    // 重要：`IsolatedGroup` `G` が `ClippedBase` となっている場合、`ChainTarget::Clip(G)` のクリップ子は
    // `G` の外側（親の座標系）で合成されるため、`cur_chain == ChainTarget::Group(pid)` のときだけ `pl` の
    // `offset`/`resize_node` を検査する。
    let parsed =
        super::layers::tree::parse_graph(graph, output).ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} は出力につながっていません", node_id.0),
            issues: Vec::new(),
        })?;
    let layer = parsed.layer(node_id).ok_or_else(|| EditorError::Invalid {
        message: format!("ノード {} は出力につながっていません", node_id.0),
        issues: Vec::new(),
    })?;
    let mut cur_chain = layer.chain;
    let mut cur_parent = layer.parent;
    let mut hops = 0usize;
    while let Some(pid) = cur_parent {
        hops += 1;
        if hops > parsed.layers.len() + 1 {
            break;
        }
        let Some(pl) = parsed.layer(pid) else {
            break;
        };
        if pl.kind == super::layers::LayerKind::IsolatedGroup
            && matches!(cur_chain, super::layers::ChainTarget::Group(gid) if gid == pid)
            && (pl.body_offset().is_ok_and(|o| o != IPoint { x: 0, y: 0 })
                || pl.has_branch_transform())
        {
            return Err(EditorError::Invalid {
                message: non_identity_msg.into(),
                issues: Vec::new(),
            });
        }
        cur_chain = pl.chain;
        cur_parent = pl.parent;
    }
    let root_ancestor = parsed.root_ancestor(node_id).unwrap_or(node_id);
    ensure_downstream_identity(plan, output, root_ancestor, no_chain_msg, non_identity_msg)
}

/// 指定した確定済みマスク付き操作ノードから、そのマスク枝を [`SelectionExpr`] へ逆変換する。
/// 下流に `SpaceMap::Identity` でない操作（`crop`/`resize`/`rotate` 等）がある場合は座標系が合わないため拒否する。
fn extract_selection_from_node(st: &State, node_id: NodeId) -> Result<SelectionExpr, EditorError> {
    let g = st.session.current().to_graph();
    ensure_downstream_identity_for_layer(
        &st.plan,
        &g,
        st.output,
        node_id,
        "この文書から選択範囲を読み戻せません",
        "後ろに大きさや向きを変える操作があるため、選択範囲に戻せません",
    )?;
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let target = by_id
        .get(&node_id)
        .copied()
        .ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} が見つかりません", node_id.0),
            issues: Vec::new(),
        })?;
    let base_port = *target.inputs.first().ok_or_else(|| EditorError::Invalid {
        message: format!("ノード {} にベース入力がありません", node_id.0),
        issues: Vec::new(),
    })?;
    let (_, mask_port) = node_mask_port(target).ok_or_else(|| EditorError::Invalid {
        message: format!("ノード {} にはマスクがありません", node_id.0),
        issues: Vec::new(),
    })?;
    let shapes = st.shapes_for(st.session.current());
    let mut visited = 0usize;
    let expr = parse_mask_expr(
        &g.inputs,
        &shapes,
        &by_id,
        base_port,
        mask_port,
        0,
        &mut visited,
    )?;
    // 適用時に常設した恒等 `mask.refine(0, 0, false)` が末尾にあれば素の形へ戻す
    let normalized = match expr {
        SelectionExpr::Refine {
            base,
            morph: 0,
            feather,
            invert: false,
        } if feather <= 0.0 => *base,
        other => other,
    };
    Ok(normalized)
}

fn parse_mask_expr(
    graph_inputs: &[InputSlot],
    shapes: &BTreeMap<InputId, Shape>,
    by_id: &BTreeMap<NodeId, &Node>,
    base_port: PortRef,
    port: PortRef,
    depth: usize,
    visited: &mut usize,
) -> Result<SelectionExpr, EditorError> {
    if depth >= MAX_SELECTION_DEPTH || *visited >= MAX_SELECTION_NODES {
        return Err(EditorError::Invalid {
            message: "マスク枝が複雑すぎるため選択範囲に戻せません".into(),
            issues: Vec::new(),
        });
    }
    let id = match port {
        PortRef::Node { id } => id,
        PortRef::Input { id } => {
            if let Some(slot) = graph_inputs.iter().find(|s| s.id == id) {
                if slot.role == InputRole::Primary
                    && slot
                        .decode
                        .layer
                        .is_some_and(|l| l.channel == LayerChannel::Mask)
                {
                    return Ok(SelectionExpr::PrimaryMask {
                        decode: slot.decode.clone(),
                    });
                }
                if let InputRole::Fixed { hash } = slot.role
                    && slot.decode == DecodeOptions::default()
                    && matches!(
                        shapes.get(&id),
                        Some(Shape::Image {
                            fmt: PixelFormat::Gray8 | PixelFormat::Gray16,
                            ..
                        })
                    )
                {
                    return Ok(SelectionExpr::FixedMask { hash });
                }
            }
            return Err(EditorError::Invalid {
                message: "固定素材などの外部マスクは選択範囲に戻せません".into(),
                issues: Vec::new(),
            });
        }
    };
    let n = by_id
        .get(&id)
        .copied()
        .ok_or_else(|| EditorError::Invalid {
            message: format!("マスクノード {} が見つかりません", id.0),
            issues: Vec::new(),
        })?;
    *visited += 1;
    if !n.enabled {
        // 無効化された中間の `mask.refine`/`mask.paint`/`mask.combine`/`image.transform`/`image.warp` は入力 0 を透過する
        if matches!(
            n.op.as_str(),
            "mask.refine" | "mask.paint" | "mask.combine" | "image.transform" | "image.warp"
        ) && let Some(&in0) = n.inputs.first()
        {
            return parse_mask_expr(
                graph_inputs,
                shapes,
                by_id,
                base_port,
                in0,
                depth + 1,
                visited,
            );
        }
        return Err(EditorError::Invalid {
            message: format!("無効化されたマスク起点（{}）は選択範囲に戻せません", n.op),
            issues: Vec::new(),
        });
    }
    match n.op.as_str() {
        "mask.shape" => {
            if n.inputs.first().copied() != Some(base_port) {
                return Err(EditorError::Invalid {
                    message: "別の基準ポートを参照するマスクは選択範囲に戻せません".into(),
                    issues: Vec::new(),
                });
            }
            let mut p: ShapeParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("mask.shape の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            p.format = MaskFormat::Gray8;
            Ok(SelectionExpr::Shape(p))
        }
        "mask.wand" => {
            if n.inputs.first().copied() != Some(base_port) {
                return Err(EditorError::Invalid {
                    message: "別の基準ポートを参照する自動選択マスクは選択範囲に戻せません".into(),
                    issues: Vec::new(),
                });
            }
            let mut p: WandParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("mask.wand の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            p.format = MaskFormat::Gray8;
            Ok(SelectionExpr::Wand(p))
        }
        "mask.color_range" => {
            if n.inputs.first().copied() != Some(base_port) {
                return Err(EditorError::Invalid {
                    message: "別の基準ポートを参照する色域マスクは選択範囲に戻せません".into(),
                    issues: Vec::new(),
                });
            }
            let mut p: ColorRangeParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("mask.color_range の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            p.format = MaskFormat::Gray8;
            Ok(SelectionExpr::ColorRange(p))
        }
        "mask.paint" => {
            let in0 = *n.inputs.first().ok_or_else(|| EditorError::Invalid {
                message: "mask.paint の入力がありません".into(),
                issues: Vec::new(),
            })?;
            let p: MaskPaintParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("mask.paint の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            let actions: Vec<MaskPaintAction> = p.actions.iter().cloned().collect();
            let base = if is_empty_mask_shape(by_id, base_port, in0) {
                None
            } else {
                Some(Box::new(parse_mask_expr(
                    graph_inputs,
                    shapes,
                    by_id,
                    base_port,
                    in0,
                    depth + 1,
                    visited,
                )?))
            };
            Ok(SelectionExpr::Paint { base, actions })
        }
        "mask.combine" => {
            let (Some(&a_port), Some(&b_port)) = (n.inputs.first(), n.inputs.get(1)) else {
                return Err(EditorError::Invalid {
                    message: "mask.combine の入力が足りません".into(),
                    issues: Vec::new(),
                });
            };
            let p: CombineParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("mask.combine の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            let a = parse_mask_expr(
                graph_inputs,
                shapes,
                by_id,
                base_port,
                a_port,
                depth + 1,
                visited,
            )?;
            let b = parse_mask_expr(
                graph_inputs,
                shapes,
                by_id,
                base_port,
                b_port,
                depth + 1,
                visited,
            )?;
            Ok(SelectionExpr::Combine {
                mode: p.mode,
                a: Box::new(a),
                b: Box::new(b),
            })
        }
        "mask.refine" => {
            let in0 = *n.inputs.first().ok_or_else(|| EditorError::Invalid {
                message: "mask.refine の入力がありません".into(),
                issues: Vec::new(),
            })?;
            let p: RefineParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("mask.refine の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            let base = parse_mask_expr(
                graph_inputs,
                shapes,
                by_id,
                base_port,
                in0,
                depth + 1,
                visited,
            )?;
            Ok(SelectionExpr::Refine {
                base: Box::new(base),
                morph: p.morph,
                feather: p.feather,
                invert: p.invert,
            })
        }
        "image.transform" => {
            let in0 = *n.inputs.first().ok_or_else(|| EditorError::Invalid {
                message: "image.transform の入力がありません".into(),
                issues: Vec::new(),
            })?;
            let mut p: TransformParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("image.transform の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            if p.canvas != TransformCanvas::Keep || p.outside != OutsideFill::Mask {
                return Err(EditorError::Invalid {
                    message: "canvas = keep・outside = mask 以外の image.transform を含むマスクは選択範囲に戻せません".into(),
                    issues: Vec::new(),
                });
            }
            p.preview_bounds = None;
            let base = parse_mask_expr(
                graph_inputs,
                shapes,
                by_id,
                base_port,
                in0,
                depth + 1,
                visited,
            )?;
            Ok(SelectionExpr::Transform {
                base: Box::new(base),
                params: p,
            })
        }
        "image.warp" => {
            let in0 = *n.inputs.first().ok_or_else(|| EditorError::Invalid {
                message: "image.warp の入力がありません".into(),
                issues: Vec::new(),
            })?;
            let mut p: WarpParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("image.warp の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            if p.canvas != TransformCanvas::Keep || p.outside != OutsideFill::Mask {
                return Err(EditorError::Invalid {
                    message: "canvas = keep・outside = mask 以外の image.warp を含むマスクは選択範囲に戻せません".into(),
                    issues: Vec::new(),
                });
            }
            p.preview_bounds = None;
            p.preview_level = 0;
            let base = parse_mask_expr(
                graph_inputs,
                shapes,
                by_id,
                base_port,
                in0,
                depth + 1,
                visited,
            )?;
            Ok(SelectionExpr::Warp {
                base: Box::new(base),
                params: p,
            })
        }
        other => Err(EditorError::Invalid {
            message: format!("操作 {other} を含むマスクは選択範囲に戻せません"),
            issues: Vec::new(),
        }),
    }
}

fn is_empty_mask_shape(by_id: &BTreeMap<NodeId, &Node>, base_port: PortRef, port: PortRef) -> bool {
    let PortRef::Node { id } = port else {
        return false;
    };
    let Some(n) = by_id.get(&id).copied() else {
        return false;
    };
    if !n.enabled || n.op != "mask.shape" || n.inputs.first().copied() != Some(base_port) {
        return false;
    }
    serde_json::from_value::<ShapeParams>(n.params.clone())
        .is_ok_and(|p| p.kind == ShapeKind::Empty)
}

/// 確定済みマスク付き操作（`layer.blend` / `mask.fill` / `mask.erase`）のマスク枝を評価して公開する（`edit_mask_view` の本体）。
/// 段 6 の右パネル `24×18px` サムネイルおよび `［筆で直す］` 覆い表示のタイルを `/edit/{session}/mask/{key}/{level}/{tx}/{ty}` で配る。
pub fn mask_view(
    env: &EditorEnv<'_>,
    session: &str,
    node: NodeId,
    vp: &ImageViewport,
) -> Result<MaskViewOutcome, EditorError> {
    let editor = editor_of(env, session)?;
    let ticket = editor.mask_latest.issue(editor.cancel.clone());
    // 複数サムネイルの並列要求を潰さないよう、mask_view では最新世代で他を間引かず cancel のみ監視する
    let mut guard = editor.lock_state();
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    if ticket.canceled() {
        return Err(EditorError::Canceled);
    }
    if st.plan_rev != st.session.rev() {
        return Ok(MaskViewOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: "今の文書の計画を作れません".into(),
            issues: Vec::new(),
        }));
    }
    let started = Instant::now();
    let snap = st.session.current().clone();
    let Some(mask_port) = snap
        .nodes()
        .find(|n| n.id == node)
        .and_then(|n| match n.op {
            "layer.blend" => n.inputs.get(2).copied(),
            "mask.fill" | "mask.erase" => n.inputs.get(1).copied(),
            _ => None,
        })
    else {
        return Ok(MaskViewOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: format!("ノード {} にはマスクがありません", node.0),
            issues: Vec::new(),
        }));
    };

    let mask_plan = match compile_port_plan(&editor, st, &snap, mask_port) {
        Ok(p) => p,
        Err(e) => {
            return Ok(MaskViewOutcome::Failed(
                EditorError::from_engine("マスクの計画を作れません", e).problem(),
            ));
        }
    };
    let Some(mask_full_shape) = mask_plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
    else {
        return Ok(MaskViewOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: "マスクの出力がありません".into(),
            issues: Vec::new(),
        }));
    };
    if !matches!(mask_full_shape, Shape::Image { .. }) {
        return Ok(MaskViewOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: "マスクは 1 枚の画像である必要があります".into(),
            issues: Vec::new(),
        }));
    }
    let want = view_level(&mask_full_shape, vp.scale, vp.interacting, st.pixel_art);
    let lp = match editor.runtime.preview(|e| e.plan_level(&mask_plan, want)) {
        Ok(lp) => lp,
        Err(e) => {
            return Ok(MaskViewOutcome::Failed(
                EditorError::from_engine("マスクの段の計画を作れません", e).problem(),
            ));
        }
    };
    let level = lp.plan.level();
    let lp_inputs = plan_inputs(&lp.plan, &st.inputs);
    let fps = match editor
        .runtime
        .preview(|e| e.fingerprints(&lp.plan, &lp_inputs))
    {
        Ok(fps) => fps,
        Err(e) => {
            return Ok(MaskViewOutcome::Failed(
                EditorError::from_engine("マスクの指紋を求められません", e).problem(),
            ));
        }
    };
    let Some(out_fp) = fps
        .outputs
        .iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, fp)| *fp)
    else {
        return Ok(MaskViewOutcome::Failed(Problem {
            code: ProblemCode::Failed,
            message: "マスクの出力指紋がありません".into(),
            issues: Vec::new(),
        }));
    };
    let key = hex(&out_fp.0.0[..8]);
    let full = shape_size(&mask_full_shape);

    // 同じ (key, level) が既に公開キャッシュにあれば再描画せず即返す
    if let Some(cached) = editor.published_mask_value(&key, level) {
        let canvas = shape_size(&cached.shape());
        let (tiles, _) = scan_mask_tiles(&cached, full, level, true);
        return Ok(MaskViewOutcome::Shown(Box::new(MaskViewInfo {
            key,
            rev: st.session.rev().0,
            node,
            level,
            full,
            canvas,
            tile: VIEW_TILE,
            empty: tiles.is_empty(),
            tiles,
            ms: started.elapsed().as_secs_f64() * 1000.0,
        })));
    }

    let spec = EstimateSpec::new(0).all_inputs(&lp.plan, Source::Held);
    if let Err(e) = editor.runtime.admit_preview(
        &lp.plan,
        spec.clone(),
        &lp_inputs,
        &mut st.cache,
        &mut st.lease,
    ) {
        let problem = editor.admit_problem(&lp.plan, spec, st, e);
        settle(st);
        return Ok(MaskViewOutcome::Failed(problem));
    }
    let req = AreaRequest {
        output: st.output,
        area: Area::All,
    };
    let seams = lp.plan.seam_node_ids();
    let rendered = {
        let guard = SeamLastGuard::new(&mut st.cache, &seams);
        editor
            .runtime
            .preview(|e| e.render_area(&lp.plan, &lp_inputs, guard.cache, &req, None, &ticket))
    };
    settle(st);
    match rendered {
        Ok(ar) => {
            let canvas = shape_size(&ar.value.shape());
            let (tiles, _) = scan_mask_tiles(&ar.value, full, level, true);
            let bytes = ar.value.resident_bytes();
            editor.publish_mask(
                st,
                PublishedMask {
                    key: key.clone(),
                    node,
                    level,
                    bytes,
                    value: ar.value,
                },
            );
            Ok(MaskViewOutcome::Shown(Box::new(MaskViewInfo {
                key,
                rev: st.session.rev().0,
                node,
                level,
                full,
                canvas,
                tile: VIEW_TILE,
                empty: tiles.is_empty(),
                tiles,
                ms: started.elapsed().as_secs_f64() * 1000.0,
            })))
        }
        Err(e) if matches!(e.root(), EngineError::Canceled) => Err(EditorError::Canceled),
        Err(e) => Ok(MaskViewOutcome::Failed(
            EditorError::from_engine("マスクを描けません", e).problem(),
        )),
    }
}

// ===== 選択範囲への適用 Step（すべて InsertSubgraph / AddNode 1 手＝1 Undo 手） =====

pub(super) fn port_to_subgraph(p: PortRef) -> SubgraphPort {
    match p {
        PortRef::Input { id } => SubgraphPort::Input { id },
        PortRef::Node { id } => SubgraphPort::Node { id },
    }
}

/// [`expand_expr_into_graph`] が返す展開済みマスク枝情報（末尾 `mask.refine` ID・生成ノード集合・基準ポート参照一覧）。
pub(super) type ExpandedMaskGraph = (NodeId, BTreeSet<NodeId>, Vec<(NodeId, usize)>);

/// 選択範囲の式木 `expr` を、末尾に恒等または反転 `mask.refine` を 1 個付けたノード群として `g` へ展開する（M22 段 2）。
pub(super) fn expand_expr_into_graph(
    expr: &SelectionExpr,
    g: &mut Graph,
    base_port: PortRef,
    flip_invert: bool,
) -> Result<ExpandedMaskGraph, EditorError> {
    // 既存の任意の `InputId`・ユーザー `NodeId` と絶対に衝突しない番兵を仮の基準ポートに使い、
    // `PrimaryMask` の `InputId` が `base_port` と一致して誤置換・`entry_ports` 混入するのを防ぐ（M22 段 3 R2-M2）。
    const BASE_SENTINEL: SubgraphPort = SubgraphPort::Node {
        id: NodeId(u32::MAX),
    };
    let mut sub_nodes = Vec::new();
    let root_idx =
        expr.expand_with_trailing_refine(BASE_SENTINEL, flip_invert, &mut sub_nodes, &mut |req| {
            match req {
                MaskSlotRequest::Primary(decode) => ensure_primary_slot_in_graph(g, decode),
                MaskSlotRequest::Fixed(hash) => ensure_fixed_slot_in_graph(g, hash),
            }
        })?;
    let base_id = g.next_id;
    let added = u32::try_from(sub_nodes.len())
        .map_err(|_| EditorError::TooLarge("マスクノードが多すぎます".into()))?;
    if base_id.saturating_add(added) >= MAX_USER_NODE_ID {
        return Err(EditorError::TooLarge("ノードの ID を使い切りました".into()));
    }
    let mut created_ids = BTreeSet::new();
    let mut entry_ports = Vec::new();
    for (i, sn) in sub_nodes.into_iter().enumerate() {
        let id = NodeId(base_id + i as u32);
        let mut inputs = Vec::with_capacity(sn.inputs.len());
        for (pidx, sp) in sn.inputs.into_iter().enumerate() {
            match sp {
                SubgraphPort::New { index } => {
                    inputs.push(PortRef::Node {
                        id: NodeId(base_id + index as u32),
                    });
                }
                other if other == BASE_SENTINEL => {
                    inputs.push(base_port);
                    entry_ports.push((id, pidx));
                }
                SubgraphPort::Input { id: in_id } => {
                    // PSD `-2` ユーザーマスク等の独立した Primary(Mask) 入力は鎖入口 `entry_ports` に含めない
                    inputs.push(PortRef::Input { id: in_id });
                }
                SubgraphPort::Node { id: nid } => {
                    inputs.push(PortRef::Node { id: nid });
                }
            }
        }
        g.nodes.push(Node {
            id,
            op: sn.op,
            v: sn.v,
            params: sn.params,
            inputs,
            seed: sn.seed.unwrap_or(u64::from(id.0)),
            enabled: sn.enabled,
            meta: None,
        });
        created_ids.insert(id);
    }
    g.next_id = base_id + added;
    Ok((NodeId(base_id + root_idx as u32), created_ids, entry_ports))
}

/// 選択範囲適用用：式木が参照する `PrimaryMask` スロットを `head` から解決し、欠けていれば一時一覧へ記録する。
struct ApplyPrimarySlots {
    slots: Vec<InputSlot>,
    added_any: bool,
}

impl ApplyPrimarySlots {
    fn from_head(st: &State) -> Self {
        Self {
            slots: st.session.head().inputs().to_vec(),
            added_any: false,
        }
    }

    fn resolve(&mut self, st: &State, decode: &DecodeOptions) -> Result<InputId, EditorError> {
        let opt_digest = crate::edit::anchors::options_digest(decode)?;
        if !st.primary_pool.contains_key(&opt_digest) {
            return Err(EditorError::Invalid {
                message: "元のマスク入力が読み込まれていません".into(),
                issues: Vec::new(),
            });
        }
        if let Some(slot) = self
            .slots
            .iter()
            .find(|s| s.role == InputRole::Primary && &s.decode == decode)
        {
            return Ok(slot.id);
        }
        let next_raw = self
            .slots
            .iter()
            .map(|s| s.id.0)
            .max()
            .map_or(0, |m| m.saturating_add(1));
        if self.slots.iter().any(|s| s.id.0 == next_raw) {
            return Err(EditorError::TooLarge(
                "入力スロット数が上限を超えています".into(),
            ));
        }
        let id = InputId(next_raw);
        self.slots.push(InputSlot {
            id,
            role: InputRole::Primary,
            decode: decode.clone(),
        });
        self.added_any = true;
        Ok(id)
    }

    fn resolve_fixed(&mut self, st: &State, hash: Digest) -> Result<InputId, EditorError> {
        let default_decode = DecodeOptions::default();
        let opt_digest = crate::edit::anchors::options_digest(&default_decode)?;
        if !st.fixed_pool.contains_key(&(hash, opt_digest)) {
            return Err(EditorError::Invalid {
                message: "固定マスク素材がセッションへ読み込まれていません".into(),
                issues: Vec::new(),
            });
        }
        if let Some(slot) = self
            .slots
            .iter()
            .find(|s| s.role == InputRole::Fixed { hash } && s.decode == default_decode)
        {
            return Ok(slot.id);
        }
        let next_raw = self
            .slots
            .iter()
            .map(|s| s.id.0)
            .max()
            .map_or(0, |m| m.saturating_add(1));
        if self.slots.iter().any(|s| s.id.0 == next_raw) {
            return Err(EditorError::TooLarge(
                "入力スロット数が上限を超えています".into(),
            ));
        }
        let id = InputId(next_raw);
        self.slots.push(InputSlot {
            id,
            role: InputRole::Fixed { hash },
            decode: default_decode,
        });
        self.added_any = true;
        Ok(id)
    }
}

/// 選択範囲サブグラフをコミットする。新規 `Primary` スロット追加が不要なら `Edit::InsertSubgraph`、
/// 削除済み元レイヤーの `-2` マスク再接続等でスロット追加が要る場合は `Edit::Replace` で 1 手 Undo として確定する。
fn commit_selection_subgraph(
    editor: &Editor,
    st: &mut State,
    primary_slots: ApplyPrimarySlots,
    nodes: Vec<SubgraphNode>,
    splice: SubgraphSplice,
    err_prefix: &str,
) -> Result<(kura_engine::session::Committed, Vec<NodeId>), EditorError> {
    if !primary_slots.added_any {
        let committed = editor
            .runtime
            .preview(|e| {
                commit_checked(
                    e,
                    st,
                    Edit::InsertSubgraph {
                        nodes,
                        splice: Some(splice),
                    },
                    CommitMode::Step,
                )
            })
            .map_err(|e| EditorError::from_engine(err_prefix, e))?;
        let created = committed.created.into_iter().collect();
        return Ok((committed, created));
    }
    let mut g = st.session.head().to_graph();
    g.inputs = primary_slots.slots;
    let base_id = g.next_id;
    let added = u32::try_from(nodes.len())
        .map_err(|_| EditorError::TooLarge("マスクノードが多すぎます".into()))?;
    if base_id.saturating_add(added) >= MAX_USER_NODE_ID {
        return Err(EditorError::TooLarge("ノードの ID を使い切りました".into()));
    }
    let mut new_nodes = Vec::with_capacity(nodes.len());
    for (i, sn) in nodes.into_iter().enumerate() {
        let id = NodeId(base_id + i as u32);
        let ins = sn
            .inputs
            .into_iter()
            .map(|p| match p {
                SubgraphPort::Input { id } => PortRef::Input { id },
                SubgraphPort::Node { id } => PortRef::Node { id },
                SubgraphPort::New { index } => PortRef::Node {
                    id: NodeId(base_id + index as u32),
                },
            })
            .collect();
        new_nodes.push(Node {
            id,
            op: sn.op,
            v: sn.v,
            params: sn.params,
            inputs: ins,
            seed: sn.seed.unwrap_or(u64::from(id.0)),
            enabled: sn.enabled,
            meta: None,
        });
    }
    let tail_id = match splice {
        SubgraphSplice::Output { output, new_index } => {
            let tail_id = NodeId(base_id + new_index as u32);
            if let Some(o) = g.outputs.iter_mut().find(|o| o.id == output) {
                o.from = PortRef::Node { id: tail_id };
            }
            tail_id
        }
        SubgraphSplice::ReplaceConsumers { port, new_index } => {
            let tail_id = NodeId(base_id + new_index as u32);
            let new_port = PortRef::Node { id: tail_id };
            for existing in &mut g.nodes {
                for p in &mut existing.inputs {
                    if *p == port {
                        *p = new_port;
                    }
                }
            }
            for o in &mut g.outputs {
                if o.from == port {
                    o.from = new_port;
                }
            }
            tail_id
        }
        SubgraphSplice::NodeInput {
            node,
            input_index,
            new_index,
        } => {
            let tail_id = NodeId(base_id + new_index as u32);
            let new_port = PortRef::Node { id: tail_id };
            if let Some(n) = g.nodes.iter_mut().find(|n| n.id == node) {
                if input_index < n.inputs.len() {
                    n.inputs[input_index] = new_port;
                } else if input_index == n.inputs.len() {
                    n.inputs.push(new_port);
                }
            }
            tail_id
        }
    };
    g.nodes.extend(new_nodes);
    g.next_id = base_id + added;
    g.sort_dfs()
        .map_err(|e| EditorError::from_engine(err_prefix, e))?;
    let committed = editor
        .runtime
        .preview(|e| commit_checked(e, st, Edit::Replace { graph: g }, CommitMode::Step))
        .map_err(|e| EditorError::from_engine(err_prefix, e))?;
    // `Edit::InsertSubgraph` 分岐と対称に、つなぎ先末尾の代表ノード 1 件のみを返す（R2-M3）
    Ok((committed, vec![tail_id]))
}

/// 現在の `head` 文書の背骨（出力 0 から入力 0 をたどる主鎖）と挿入先 `(base_port, splice_is_tail, base_shape, backbone_len)` を解決する。
/// `at` が背骨途中のとき、下流（`&links[at..]`）に座標系を変える有効操作がないことも確認する。
fn resolve_insertion_boundary(
    editor: &Editor,
    st: &State,
    at: Option<usize>,
) -> Result<(PortRef, bool, Shape, usize), EditorError> {
    let head = st.session.head();
    let head_shapes = st.shapes_for(head);
    let head_plan = if st.plan_rev == st.session.head_rev() {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(head, &head_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };
    let links = head_plan
        .spine_space_chain(st.output)
        .ok_or_else(|| EditorError::Invalid {
            message: "この文書へ選択範囲を当てられません".into(),
            issues: Vec::new(),
        })?;
    let idx = at.unwrap_or(links.len());
    if idx > links.len() {
        return Err(EditorError::Invalid {
            message: format!(
                "挿入位置 {idx} が範囲の外です（背骨の長さは {}）",
                links.len()
            ),
            issues: Vec::new(),
        });
    }
    let is_tail = idx == links.len();
    let base_port = if !is_tail {
        for link in &links[idx..] {
            if !link.enabled {
                continue;
            }
            if link.space != SpaceMap::Identity
                || link.input.kind() != link.output.kind()
                || link.op == "image.trim_alpha"
            {
                return Err(EditorError::Invalid {
                    message: "挿入位置の後ろに大きさや向きを変える操作があるため、選択範囲を当てられません（末尾へ追加してください）".into(),
                    issues: Vec::new(),
                });
            }
        }
        // M1：段 3 の BackboneUnit 規則と同じく、base_port の全消費先が直後単位の entry_ports と
        // 完全一致すること（非単位共有分岐点・孤立ノード・別出力を無断で張り替えないこと）を検証する
        check_backbone_insert_exclusive(&head.to_graph(), idx)
            .map_err(|e| EditorError::from_engine("この位置へ選択範囲を途中挿入できません", e))?
    } else if idx == 0 {
        // 先頭リンクの入力 0、または空文書なら出力 0 の参照ポート
        if let Some(first) = links.first() {
            head_plan
                .node_inputs(first.node)
                .and_then(|ins| ins.first().copied())
                .ok_or_else(|| EditorError::Failed("先頭ノードの入力 0 がありません".into()))?
        } else {
            head.outputs()
                .iter()
                .find(|o| o.id == st.output)
                .map(|o| o.from)
                .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?
        }
    } else {
        PortRef::Node {
            id: links[idx - 1].node,
        }
    };
    let base_shape = super::histogram::port_shape(&head_plan, &head_shapes, base_port)
        .ok_or_else(|| EditorError::Failed("挿入位置の形がありません".into()))?;
    if !matches!(base_shape, Shape::Image { .. }) {
        return Err(EditorError::Invalid {
            message: "選択範囲は 1 枚の画像にだけ使えます".into(),
            issues: Vec::new(),
        });
    }
    Ok((base_port, is_tail, base_shape, links.len()))
}

/// マスク付き調整・効果として適用可能な操作かを検証する（`docs/editing.md` §21.5）。
/// - 調整（`adjust.*`）または効果（`filter.*`）で、必須入力 1 つ（`ValueKind::Image` 受理）
/// - `op.infer` の結果が `SpaceMap::Identity`・`TimeMap::Identity` かつ同じ `(w, h)` の `Shape::Image`
pub(super) fn check_masked_adjust_op(
    engine: &Engine,
    op: &str,
    v: u16,
    params: &Json,
    base_shape: Shape,
) -> Result<(), EditorError> {
    if !(op.starts_with("adjust.") || op.starts_with("filter.")) {
        return Err(EditorError::Invalid {
            message: format!("操作 {op} は選択範囲のマスク付き調整・効果に対応していません"),
            issues: Vec::new(),
        });
    }
    let resolved =
        engine
            .registry()
            .resolve(op, v, params)
            .map_err(|issue| EditorError::Invalid {
                message: format!("操作 {op} v{v} を使えません：{}", issue.message),
                issues: vec![issue],
            })?;
    let imp = match resolved {
        kura_engine::op::Resolved::Direct(imp, _) | kura_engine::op::Resolved::Migrated(imp, _) => {
            imp
        }
    };
    let sig = imp.signature();
    let required: Vec<_> = sig.inputs.iter().filter(|p| !p.optional).collect();
    if required.len() != 1 || !required[0].accepts.contains(&ValueKind::Image) {
        return Err(EditorError::Invalid {
            message: format!("操作 {op} は 1 入力の画像操作ではありません"),
            issues: Vec::new(),
        });
    }
    let mut probe = Graph::new_single();
    probe
        .push_linear(op, v, params.clone(), 0)
        .map_err(|e| EditorError::from_engine("操作の形を確かめられません", e))?;
    let plan = engine
        .compile(&probe, &BTreeMap::from([(InputId(0), base_shape)]))
        .map_err(|issues| EditorError::Invalid {
            message: format!("操作 {op} の形を推論できません"),
            issues: issues.0,
        })?;
    let out_shape = plan.node_shape(NodeId(1));
    let maps = plan.node_maps(NodeId(1));
    let same_dims = match (base_shape, out_shape) {
        (Shape::Image { w: bw, h: bh, .. }, Some(Shape::Image { w: ow, h: oh, .. })) => {
            bw == ow && bh == oh
        }
        _ => false,
    };
    if maps != Some((SpaceMap::Identity, TimeMap::Identity)) || !same_dims {
        return Err(EditorError::Invalid {
            message: format!(
                "操作 {op} は画像の大きさや座標を変えるため、マスク付き調整にできません"
            ),
            issues: Vec::new(),
        });
    }
    Ok(())
}

/// 選択範囲をクリアし、適用直前の選択範囲を統合 `⌘Z` タイムラインへ記録する共通後処理。
pub(super) fn finish_selection_apply(
    editor: &Editor,
    st: &mut State,
    before_rev: Rev,
    committed: Committed,
    saved: SelectionExpr,
    full: (u64, u64),
) {
    st.session.seal();
    clear_active_and_published(editor, st);
    st.selection.undo_stack.clear();
    st.selection.redo_stack.clear();
    if !committed.noop {
        st.selection.push_timeline(TimelineEntry::Apply {
            before_rev,
            after_rev: committed.rev,
            saved: Some(saved),
            canvas: full,
        });
    }
}

/// `Step::ApplySelectionAdjust`：マスク付き調整・効果ダイヤモンドを `Edit::InsertSubgraph` 1 手で挿入する。
pub(super) fn apply_selection_adjust(
    editor: &Editor,
    st: &mut State,
    op: String,
    v: u16,
    params: Json,
    at: Option<usize>,
) -> Result<Vec<NodeId>, EditorError> {
    let (full, _) = require_single_image(st)?;
    let expr = st
        .selection
        .effective_expr()
        .cloned()
        .ok_or_else(|| EditorError::Invalid {
            message: "選択範囲がありません".into(),
            issues: Vec::new(),
        })?;
    expr.check_limits()?;
    let (base_port, is_tail, base_shape, _) = resolve_insertion_boundary(editor, st, at)?;
    editor
        .runtime
        .preview(|e| check_masked_adjust_op(e, &op, v, &params, base_shape))?;

    let sub_base = port_to_subgraph(base_port);
    let mut nodes = Vec::new();
    let mut pslots = ApplyPrimarySlots::from_head(st);
    let refine_idx =
        expr.expand_with_trailing_refine(sub_base, false, &mut nodes, &mut |req| match req {
            MaskSlotRequest::Primary(d) => pslots.resolve(st, d),
            MaskSlotRequest::Fixed(h) => pslots.resolve_fixed(st, h),
        })?;
    let op_idx = nodes.len();
    nodes.push(SubgraphNode {
        op,
        v,
        params,
        inputs: vec![sub_base],
        seed: None,
        enabled: true,
    });
    let blend_params = serde_json::to_value(kura_engine::ops::layer::blend::BlendParams {
        mode: kura_engine::ops::layer::blend::LayerBlendMode::Normal,
        composite: kura_engine::ops::layer::blend::LayerComposite::Over,
        opacity: 1.0,
        offset: IPoint { x: 0, y: 0 },
    })
    .map_err(|e| EditorError::Failed(format!("layer.blend の引数を直列化できません: {e}")))?;
    let blend_idx = nodes.len();
    nodes.push(SubgraphNode {
        op: "layer.blend".into(),
        v: 2,
        params: blend_params,
        inputs: vec![
            sub_base,
            SubgraphPort::New { index: op_idx },
            SubgraphPort::New { index: refine_idx },
        ],
        seed: None,
        enabled: true,
    });
    let splice = if is_tail {
        SubgraphSplice::Output {
            output: st.output,
            new_index: blend_idx,
        }
    } else {
        SubgraphSplice::ReplaceConsumers {
            port: base_port,
            new_index: blend_idx,
        }
    };
    let before_rev = st.session.head_rev();
    let (committed, created) = commit_selection_subgraph(
        editor,
        st,
        pslots,
        nodes,
        splice,
        "選択範囲へ調整を当てられません",
    )?;
    finish_selection_apply(editor, st, before_rev, committed, expr, full);
    Ok(created)
}

/// `Step::ApplySelectionFill`：選択範囲を塗る（末尾 `mask.refine` ＋ `mask.fill` を `InsertSubgraph` 1 手で挿入）。
pub(super) fn apply_selection_fill(
    editor: &Editor,
    st: &mut State,
    color: [u8; 4],
    opacity: f64,
    blend: MaskFillBlend,
    at: Option<usize>,
) -> Result<Vec<NodeId>, EditorError> {
    let (full, _) = require_single_image(st)?;
    let expr = st
        .selection
        .effective_expr()
        .cloned()
        .ok_or_else(|| EditorError::Invalid {
            message: "選択範囲がありません".into(),
            issues: Vec::new(),
        })?;
    expr.check_limits()?;
    let (base_port, is_tail, _, _) = resolve_insertion_boundary(editor, st, at)?;
    let sub_base = port_to_subgraph(base_port);
    let mut nodes = Vec::new();
    let mut pslots = ApplyPrimarySlots::from_head(st);
    let refine_idx =
        expr.expand_with_trailing_refine(sub_base, false, &mut nodes, &mut |req| match req {
            MaskSlotRequest::Primary(d) => pslots.resolve(st, d),
            MaskSlotRequest::Fixed(h) => pslots.resolve_fixed(st, h),
        })?;
    let fill_params = serde_json::to_value(kura_engine::ops::mask::fill::FillParams {
        color,
        opacity,
        blend,
    })
    .map_err(|e| EditorError::Failed(format!("mask.fill の引数を直列化できません: {e}")))?;
    let fill_idx = nodes.len();
    nodes.push(SubgraphNode {
        op: "mask.fill".into(),
        v: 1,
        params: fill_params,
        inputs: vec![sub_base, SubgraphPort::New { index: refine_idx }],
        seed: None,
        enabled: true,
    });
    let splice = if is_tail {
        SubgraphSplice::Output {
            output: st.output,
            new_index: fill_idx,
        }
    } else {
        SubgraphSplice::ReplaceConsumers {
            port: base_port,
            new_index: fill_idx,
        }
    };
    let before_rev = st.session.head_rev();
    let (committed, created) =
        commit_selection_subgraph(editor, st, pslots, nodes, splice, "選択範囲を塗れません")?;
    finish_selection_apply(editor, st, before_rev, committed, expr, full);
    Ok(created)
}

/// `Step::ApplySelectionErase`：選択範囲を消す（末尾 `mask.refine` ＋ `mask.erase` を `InsertSubgraph` 1 手で挿入）。
pub(super) fn apply_selection_erase(
    editor: &Editor,
    st: &mut State,
    opacity: f64,
    at: Option<usize>,
) -> Result<Vec<NodeId>, EditorError> {
    let (full, _) = require_single_image(st)?;
    let expr = st
        .selection
        .effective_expr()
        .cloned()
        .ok_or_else(|| EditorError::Invalid {
            message: "選択範囲がありません".into(),
            issues: Vec::new(),
        })?;
    expr.check_limits()?;
    let (base_port, is_tail, _, _) = resolve_insertion_boundary(editor, st, at)?;
    let sub_base = port_to_subgraph(base_port);
    let mut nodes = Vec::new();
    let mut pslots = ApplyPrimarySlots::from_head(st);
    let refine_idx =
        expr.expand_with_trailing_refine(sub_base, false, &mut nodes, &mut |req| match req {
            MaskSlotRequest::Primary(d) => pslots.resolve(st, d),
            MaskSlotRequest::Fixed(h) => pslots.resolve_fixed(st, h),
        })?;
    let erase_params = serde_json::to_value(kura_engine::ops::mask::erase::EraseParams { opacity })
        .map_err(|e| EditorError::Failed(format!("mask.erase の引数を直列化できません: {e}")))?;
    let erase_idx = nodes.len();
    nodes.push(SubgraphNode {
        op: "mask.erase".into(),
        v: 1,
        params: erase_params,
        inputs: vec![sub_base, SubgraphPort::New { index: refine_idx }],
        seed: None,
        enabled: true,
    });
    let splice = if is_tail {
        SubgraphSplice::Output {
            output: st.output,
            new_index: erase_idx,
        }
    } else {
        SubgraphSplice::ReplaceConsumers {
            port: base_port,
            new_index: erase_idx,
        }
    };
    let before_rev = st.session.head_rev();
    let (committed, created) =
        commit_selection_subgraph(editor, st, pslots, nodes, splice, "選択範囲を消せません")?;
    finish_selection_apply(editor, st, before_rev, committed, expr, full);
    Ok(created)
}

/// `Step::ApplySelectionCrop`：選択範囲で切り抜く。
/// - 単一の無ぼかし整数矩形（`morph == 0`, `feather == 0`, `!invert`）：`image.crop` 1 ノード（不透明形式を維持）。
/// - それ以外：等倍（段 0）で正確な外接矩形 `bounds` を確定し、反転 `mask.refine` → `mask.erase` → `image.crop` を
///   `InsertSubgraph` 1 手で挿入する（空なら拒否）。
pub(super) fn apply_selection_crop(
    editor: &Editor,
    st: &mut State,
    mon: &dyn Monitor,
) -> Result<Vec<NodeId>, EditorError> {
    let (full, _) = require_single_image(st)?;
    let expr = st
        .selection
        .effective_expr()
        .cloned()
        .ok_or_else(|| EditorError::Invalid {
            message: "選択範囲がありません".into(),
            issues: Vec::new(),
        })?;
    expr.check_limits()?;
    let (base_port, _, _, links_len) = resolve_insertion_boundary(editor, st, None)?;
    let before_rev = st.session.head_rev();

    // 高速・不透明維持経路：単一無ぼかし整数矩形
    if let Some(maybe_rect) = expr.single_integer_rect(full.0, full.1) {
        let Some(bounds) = maybe_rect else {
            return Err(EditorError::Invalid {
                message: "選択範囲が空のため切り抜けません".into(),
                issues: Vec::new(),
            });
        };
        let crop_edit = Edit::AddNode {
            at: links_len,
            op: "image.crop".into(),
            v: 1,
            params: json!({
                "rect": { "x": bounds.x, "y": bounds.y, "w": bounds.w, "h": bounds.h }
            }),
            seed: None,
            extra_inputs: Vec::new(),
        };
        let committed = editor
            .runtime
            .preview(|e| commit_checked(e, st, crop_edit, CommitMode::Step))
            .map_err(|e| EditorError::from_engine("選択範囲で切り抜けません", e))?;
        finish_selection_apply(editor, st, before_rev, committed, expr, full);
        return Ok(committed.created.into_iter().collect());
    }

    // 一般経路：段 0（等倍）で正確な外接矩形を算出してから反転 mask.erase + image.crop を 1 手挿入
    let eval = evaluate_selection_expr(editor, st, &expr, full, 0, mon)?;
    let Some(bounds) = eval.bounds else {
        return Err(EditorError::Invalid {
            message: "選択範囲が空のため切り抜けません".into(),
            issues: Vec::new(),
        });
    };
    let sub_base = port_to_subgraph(base_port);
    let mut nodes = Vec::new();
    let mut pslots = ApplyPrimarySlots::from_head(st);
    // 選択範囲の「外側」を消すため末尾 mask.refine の invert を反転する
    let refine_inv_idx =
        expr.expand_with_trailing_refine(sub_base, true, &mut nodes, &mut |req| match req {
            MaskSlotRequest::Primary(d) => pslots.resolve(st, d),
            MaskSlotRequest::Fixed(h) => pslots.resolve_fixed(st, h),
        })?;
    let erase_idx = nodes.len();
    nodes.push(SubgraphNode {
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 1.0 }),
        inputs: vec![
            sub_base,
            SubgraphPort::New {
                index: refine_inv_idx,
            },
        ],
        seed: None,
        enabled: true,
    });
    let crop_idx = nodes.len();
    nodes.push(SubgraphNode {
        op: "image.crop".into(),
        v: 1,
        params: json!({
            "rect": { "x": bounds.x, "y": bounds.y, "w": bounds.w, "h": bounds.h }
        }),
        inputs: vec![SubgraphPort::New { index: erase_idx }],
        seed: None,
        enabled: true,
    });
    let (committed, created) = commit_selection_subgraph(
        editor,
        st,
        pslots,
        nodes,
        SubgraphSplice::Output {
            output: st.output,
            new_index: crop_idx,
        },
        "選択範囲で切り抜けません",
    )?;
    finish_selection_apply(editor, st, before_rev, committed, expr, full);
    Ok(created)
}

// ===== 確定済みマスクへの筆加筆（段 6：`［筆で直す］`）＆マスク取り外し（段 6：`［マスクを外す］`） =====

/// グラフ内でノード `id` を参照している箇所（ノード入力＋出力）の総数を数える。
fn consumer_count(snap: &Snapshot, id: NodeId) -> usize {
    let target = PortRef::Node { id };
    let node_refs = snap
        .nodes()
        .map(|n| n.inputs.iter().filter(|&&p| p == target).count())
        .sum::<usize>();
    let out_refs = snap.outputs().iter().filter(|o| o.from == target).count();
    node_refs + out_refs
}

/// `Step::PaintNodeMask`：確定済みマスク付き操作（`layer.blend` / `mask.fill` / `mask.erase`）のマスク枝へ筆ストロークを 1 手で加筆する。
pub(super) fn paint_node_mask(
    editor: &Editor,
    st: &mut State,
    node: NodeId,
    raw_actions: Vec<Json>,
) -> Result<Vec<NodeId>, EditorError> {
    let validated = parse_mask_paint_actions(raw_actions)?;
    let actions_json: Vec<Json> = validated
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| EditorError::Failed(format!("マスク筆の引数を直列化できません: {e}")))?;

    let head = st.session.head().clone();
    let head_shapes = st.shapes_for(&head);
    let head_plan = if st.plan_rev == st.session.head_rev() {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(&head, &head_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };
    let g = head.to_graph();
    ensure_downstream_identity_for_layer(
        &head_plan,
        &g,
        st.output,
        node,
        "この文書のマスクを筆で編集できません",
        "後ろに大きさや向きを変える操作があるため、この操作のマスクはキャンバス上で筆編集できません",
    )?;
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let target = by_id
        .get(&node)
        .copied()
        .ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} が見つかりません", node.0),
            issues: Vec::new(),
        })?;
    if target.meta.as_ref().is_some_and(|m| m.locked) {
        return Err(EditorError::Invalid {
            message: "ロックされたレイヤーのマスクは筆で編集できません".into(),
            issues: Vec::new(),
        });
    }
    let (mask_port_idx, mask_port) =
        node_mask_port(target).ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} にはマスクがありません", node.0),
            issues: Vec::new(),
        })?;

    let edit = match mask_port {
        PortRef::Node { id: mask_id } => {
            let mask_node = by_id.get(&mask_id).copied().ok_or_else(|| {
                EditorError::Failed(format!("マスクノード {} が見つかりません", mask_id.0))
            })?;
            if mask_node.op == "mask.refine" && consumer_count(&head, mask_id) == 1 {
                let rp: RefineParams =
                    serde_json::from_value(mask_node.params.clone()).unwrap_or_default();
                if !mask_node.enabled || !rp.invert {
                    // 非反転の mask.refine の手前へ挿入または既存 mask.paint へ追記（羽根ぼかし・膨張収縮が筆跡にも効く）
                    let pre_port = *mask_node.inputs.first().ok_or_else(|| {
                        EditorError::Failed("mask.refine の入力 0 がありません".into())
                    })?;
                    if let PortRef::Node { id: pre_id } = pre_port
                        && let Some(pre_node) = by_id.get(&pre_id).copied()
                        && pre_node.op == "mask.paint"
                        && pre_node.enabled
                        && consumer_count(&head, pre_id) == 1
                    {
                        Edit::AppendItems {
                            node: pre_id,
                            field: "actions".into(),
                            items: actions_json,
                        }
                    } else {
                        Edit::InsertSubgraph {
                            nodes: vec![SubgraphNode {
                                op: "mask.paint".into(),
                                v: 1,
                                params: json!({ "actions": actions_json }),
                                inputs: vec![port_to_subgraph(pre_port)],
                                seed: None,
                                enabled: true,
                            }],
                            splice: Some(SubgraphSplice::NodeInput {
                                node: mask_id,
                                input_index: 0,
                                new_index: 0,
                            }),
                        }
                    }
                } else {
                    // 反転済み mask.refine の手前に描くと足す／引くが画面と逆になるため、後ろに mask.paint → 新 mask.refine(恒等) を積む
                    Edit::InsertSubgraph {
                        nodes: vec![
                            SubgraphNode {
                                op: "mask.paint".into(),
                                v: 1,
                                params: json!({ "actions": actions_json }),
                                inputs: vec![SubgraphPort::Node { id: mask_id }],
                                seed: None,
                                enabled: true,
                            },
                            SubgraphNode {
                                op: "mask.refine".into(),
                                v: 1,
                                params: json!({ "morph": 0, "feather": 0.0, "invert": false }),
                                inputs: vec![SubgraphPort::New { index: 0 }],
                                seed: None,
                                enabled: true,
                            },
                        ],
                        splice: Some(SubgraphSplice::NodeInput {
                            node,
                            input_index: mask_port_idx,
                            new_index: 1,
                        }),
                    }
                }
            } else if mask_node.op == "mask.paint"
                && mask_node.enabled
                && consumer_count(&head, mask_id) == 1
            {
                Edit::AppendItems {
                    node: mask_id,
                    field: "actions".into(),
                    items: actions_json,
                }
            } else {
                Edit::InsertSubgraph {
                    nodes: vec![SubgraphNode {
                        op: "mask.paint".into(),
                        v: 1,
                        params: json!({ "actions": actions_json }),
                        inputs: vec![SubgraphPort::Node { id: mask_id }],
                        seed: None,
                        enabled: true,
                    }],
                    splice: Some(SubgraphSplice::NodeInput {
                        node,
                        input_index: mask_port_idx,
                        new_index: 0,
                    }),
                }
            }
        }
        PortRef::Input { id: in_id } => Edit::InsertSubgraph {
            nodes: vec![SubgraphNode {
                op: "mask.paint".into(),
                v: 1,
                params: json!({ "actions": actions_json }),
                inputs: vec![SubgraphPort::Input { id: in_id }],
                seed: None,
                enabled: true,
            }],
            splice: Some(SubgraphSplice::NodeInput {
                node,
                input_index: mask_port_idx,
                new_index: 0,
            }),
        },
    };

    let committed = editor
        .runtime
        .preview(|e| commit_doc_checked(e, st, edit, CommitMode::Step))
        .map_err(|e| EditorError::from_engine("マスクへ筆を加筆できません", e))?;
    Ok(committed.created.into_iter().collect())
}

/// `Step::RemoveNodeMask`：`layer.blend(prev, op(prev), mask_branch)` のマスクと合成ノードを外し、`op(prev)` を背骨へ 1 Undo 手で昇格する。
pub(super) fn remove_node_mask(
    editor: &Editor,
    st: &mut State,
    node: NodeId,
) -> Result<Vec<NodeId>, EditorError> {
    let head = st.session.head().clone();
    let blend = head
        .nodes()
        .find(|n| n.id == node)
        .ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} が見つかりません", node.0),
            issues: Vec::new(),
        })?;
    if blend.meta.is_some_and(|m| m.locked) {
        return Err(EditorError::Invalid {
            message: "ロックされたレイヤーのマスクは外せません".into(),
            issues: Vec::new(),
        });
    }
    if blend.op != "layer.blend"
        || blend.inputs.len() < 3
        || consumer_count(&head, node) == 0
        || !super::image_tools::blend_offset_is_zero(&head, node)
    {
        return Err(EditorError::Invalid {
            message: format!("ノード {} はマスク付き調整ではありません", node.0),
            issues: Vec::new(),
        });
    }
    let prev = blend.inputs[0];
    let PortRef::Node { id: op_id } = blend.inputs[1] else {
        return Err(EditorError::Invalid {
            message: "マスク付き調整の操作ノードが見つかりません".into(),
            issues: Vec::new(),
        });
    };
    let op_node = head
        .nodes()
        .find(|n| n.id == op_id)
        .ok_or_else(|| EditorError::Invalid {
            message: format!("操作ノード {} が見つかりません", op_id.0),
            issues: Vec::new(),
        })?;
    if op_node.inputs.len() != 1
        || op_node.inputs.first().copied() != Some(prev)
        || consumer_count(&head, op_id) != 1
    {
        return Err(EditorError::Invalid {
            message: "標準のマスク付き調整ダイヤモンドではないためマスクを外せません".into(),
            issues: Vec::new(),
        });
    }
    editor
        .runtime
        .preview(|e| {
            commit_doc_checked(
                e,
                st,
                Edit::RemoveSubgraph {
                    node,
                    replacement: Some(PortRef::Node { id: op_id }),
                },
                CommitMode::Step,
            )
        })
        .map_err(|e| EditorError::from_engine("マスクを外せません", e))?;
    // 背骨へ昇格した `op_id` を選択維持できるよう返す
    Ok(vec![op_id])
}

// ===== マスク枝の自由変形・ワープ & 選択範囲内画素の切り出し自由変形（M24 段 4。docs/editing.md §24.5） =====

fn push_graph_node(
    g: &mut Graph,
    op: &str,
    v: u16,
    inputs: Vec<PortRef>,
    params: Json,
    meta: Option<NodeMeta>,
) -> Result<NodeId, EditorError> {
    if g.next_id >= MAX_USER_NODE_ID {
        return Err(EditorError::TooLarge("ノードの ID を使い切りました".into()));
    }
    let id = NodeId(g.next_id);
    g.next_id += 1;
    let meta = NodeMeta::normalize(meta, id).map_err(|issue| EditorError::Invalid {
        message: issue.message.clone(),
        issues: vec![issue],
    })?;
    g.nodes.push(Node {
        id,
        op: op.to_string(),
        v,
        params,
        inputs,
        seed: u64::from(id.0),
        enabled: true,
        meta,
    });
    Ok(id)
}

fn preview_or_commit_mask_edit(
    editor: &Editor,
    st: &mut State,
    edit: Edit,
    mode: HandleMode,
    what: &str,
) -> Result<Vec<NodeId>, EditorError> {
    editor
        .runtime
        .preview(|e| match mode {
            HandleMode::Preview => preview_checked(e, st, edit).map(|()| Vec::new()),
            HandleMode::Commit(m) => {
                commit_doc_checked(e, st, edit, m).map(|c| c.created.into_iter().collect())
            }
        })
        .map_err(|e| EditorError::from_engine(what, e))
}

fn cancel_mask_preview(editor: &Editor, st: &mut State) -> Result<Vec<NodeId>, EditorError> {
    st.paint_stream = None;
    if st.session.cancel_preview().is_some() {
        editor
            .runtime
            .preview(|e| ensure_plan(e, st))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?;
    }
    Ok(Vec::new())
}

/// `Step::TransformNodeMask`：レイヤーマスク・確定済みマスク枝末尾への自由変形（`canvas: Keep, outside: Mask`）。
pub(super) fn transform_node_mask(
    editor: &Editor,
    st: &mut State,
    node: NodeId,
    corners: [[f64; 2]; 4],
    filter: WarpFilter,
    mode: HandleMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(EditorError::Invalid {
            message: "音声のエディタではマスクを変形できません".into(),
            issues: Vec::new(),
        });
    }
    let head = st.session.head().clone();
    let head_shapes = st.shapes_for(&head);
    let head_plan = if st.plan_rev == st.session.head_rev() {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(&head, &head_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };
    let g = head.to_graph();
    ensure_downstream_identity_for_layer(
        &head_plan,
        &g,
        st.output,
        node,
        "この文書のマスクを変形できません",
        "後ろに大きさや向きを変える操作があるため、この操作のマスクはキャンバス上で変形できません",
    )?;
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let target = by_id
        .get(&node)
        .copied()
        .ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} が見つかりません", node.0),
            issues: Vec::new(),
        })?;
    let ancestor_locked = super::layers::tree::parse_graph(&g, st.output)
        .is_some_and(|p| p.is_effectively_locked(node));
    if target.meta.as_ref().is_some_and(|m| m.locked) || ancestor_locked {
        return Err(EditorError::Invalid {
            message: "ロックされたレイヤーのマスクは変形できません".into(),
            issues: Vec::new(),
        });
    }
    let (mask_port_idx, mask_port) =
        node_mask_port(target).ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} にはマスクがありません", node.0),
            issues: Vec::new(),
        })?;
    let params = TransformParams {
        corners,
        canvas: TransformCanvas::Keep,
        outside: OutsideFill::Mask,
        filter,
        preview_bounds: None,
    };

    if let PortRef::Node { id: mid } = mask_port
        && let Some(mn) = by_id.get(&mid).copied()
        && mn.op == "image.transform"
        && mn.enabled
        && consumer_count(&head, mid) == 1
    {
        let updates = vec![
            NodeParamUpdate {
                node: mid,
                key: "corners".into(),
                value: json!(params.corners),
            },
            NodeParamUpdate {
                node: mid,
                key: "canvas".into(),
                value: json!("keep"),
            },
            NodeParamUpdate {
                node: mid,
                key: "outside".into(),
                value: json!("mask"),
            },
            NodeParamUpdate {
                node: mid,
                key: "filter".into(),
                value: serde_json::to_value(params.filter)
                    .map_err(|e| EditorError::Failed(format!("filter を直列化できません: {e}")))?,
            },
        ];
        return preview_or_commit_mask_edit(
            editor,
            st,
            Edit::SetMultiParams { updates },
            mode,
            "マスクの自由変形を更新できません",
        );
    }

    if kura_engine::ops::image::transform::is_identity(&params) {
        return cancel_mask_preview(editor, st);
    }

    let params_json = serde_json::to_value(&params).map_err(|e| {
        EditorError::Failed(format!("image.transform の引数を直列化できません: {e}"))
    })?;
    let edit = Edit::InsertSubgraph {
        nodes: vec![SubgraphNode {
            op: "image.transform".into(),
            v: 1,
            params: params_json,
            inputs: vec![port_to_subgraph(mask_port)],
            seed: None,
            enabled: true,
        }],
        splice: Some(SubgraphSplice::NodeInput {
            node,
            input_index: mask_port_idx,
            new_index: 0,
        }),
    };
    preview_or_commit_mask_edit(editor, st, edit, mode, "マスクを自由変形できません")
}

/// `Step::WarpNodeMask`：レイヤーマスク・確定済みマスク枝末尾へのワープ（`canvas: Keep, outside: Mask`）。
#[allow(clippy::too_many_arguments)]
pub(super) fn warp_node_mask(
    editor: &Editor,
    st: &mut State,
    node: NodeId,
    cols: u8,
    rows: u8,
    points: Vec<[f64; 2]>,
    filter: WarpFilter,
    mode: HandleMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(EditorError::Invalid {
            message: "音声のエディタではマスクをワープできません".into(),
            issues: Vec::new(),
        });
    }
    let head = st.session.head().clone();
    let head_shapes = st.shapes_for(&head);
    let head_plan = if st.plan_rev == st.session.head_rev() {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(&head, &head_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };
    let g = head.to_graph();
    ensure_downstream_identity_for_layer(
        &head_plan,
        &g,
        st.output,
        node,
        "この文書のマスクをワープできません",
        "後ろに大きさや向きを変える操作があるため、この操作のマスクはキャンバス上でワープできません",
    )?;
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let target = by_id
        .get(&node)
        .copied()
        .ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} が見つかりません", node.0),
            issues: Vec::new(),
        })?;
    let ancestor_locked = super::layers::tree::parse_graph(&g, st.output)
        .is_some_and(|p| p.is_effectively_locked(node));
    if target.meta.as_ref().is_some_and(|m| m.locked) || ancestor_locked {
        return Err(EditorError::Invalid {
            message: "ロックされたレイヤーのマスクはワープできません".into(),
            issues: Vec::new(),
        });
    }
    let (mask_port_idx, mask_port) =
        node_mask_port(target).ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} にはマスクがありません", node.0),
            issues: Vec::new(),
        })?;
    let params = WarpParams {
        cols,
        rows,
        points,
        canvas: TransformCanvas::Keep,
        outside: OutsideFill::Mask,
        filter,
        preview_bounds: None,
        preview_level: 0,
    };

    if let PortRef::Node { id: mid } = mask_port
        && let Some(mn) = by_id.get(&mid).copied()
        && mn.op == "image.warp"
        && mn.enabled
        && consumer_count(&head, mid) == 1
    {
        let updates = vec![
            NodeParamUpdate {
                node: mid,
                key: "cols".into(),
                value: json!(params.cols),
            },
            NodeParamUpdate {
                node: mid,
                key: "rows".into(),
                value: json!(params.rows),
            },
            NodeParamUpdate {
                node: mid,
                key: "points".into(),
                value: json!(params.points),
            },
            NodeParamUpdate {
                node: mid,
                key: "canvas".into(),
                value: json!("keep"),
            },
            NodeParamUpdate {
                node: mid,
                key: "outside".into(),
                value: json!("mask"),
            },
            NodeParamUpdate {
                node: mid,
                key: "filter".into(),
                value: serde_json::to_value(params.filter)
                    .map_err(|e| EditorError::Failed(format!("filter を直列化できません: {e}")))?,
            },
        ];
        return preview_or_commit_mask_edit(
            editor,
            st,
            Edit::SetMultiParams { updates },
            mode,
            "マスクのワープを更新できません",
        );
    }

    if kura_engine::ops::image::warp::is_identity(&params) {
        return cancel_mask_preview(editor, st);
    }

    let params_json = serde_json::to_value(&params)
        .map_err(|e| EditorError::Failed(format!("image.warp の引数を直列化できません: {e}")))?;
    let edit = Edit::InsertSubgraph {
        nodes: vec![SubgraphNode {
            op: "image.warp".into(),
            v: 1,
            params: params_json,
            inputs: vec![port_to_subgraph(mask_port)],
            seed: None,
            enabled: true,
        }],
        splice: Some(SubgraphSplice::NodeInput {
            node,
            input_index: mask_port_idx,
            new_index: 0,
        }),
    };
    preview_or_commit_mask_edit(editor, st, edit, mode, "マスクをワープできません")
}

/// 選択画素の自由変形 1 単位ダイヤモンド（`M` → `M_inv` → `E` → `C` → `T` → `F` → `out(mix, role=SelectionTransform)`）を `g` へ追加し、`out` のノード ID を返す。
fn push_selection_transform_diamond(
    g: &mut Graph,
    prev: PortRef,
    m_id: NodeId,
    t_params_json: Json,
) -> Result<NodeId, EditorError> {
    let m_inv = push_graph_node(
        g,
        "mask.refine",
        1,
        vec![PortRef::Node { id: m_id }],
        json!({ "morph": 0, "feather": 0.0, "invert": true }),
        None,
    )?;
    let e_id = push_graph_node(
        g,
        "mask.erase",
        1,
        vec![prev, PortRef::Node { id: m_id }],
        json!({ "opacity": 1.0 }),
        None,
    )?;
    let c_id = push_graph_node(
        g,
        "mask.erase",
        1,
        vec![prev, PortRef::Node { id: m_inv }],
        json!({ "opacity": 1.0 }),
        None,
    )?;
    let t_id = push_graph_node(
        g,
        "image.transform",
        1,
        vec![PortRef::Node { id: c_id }],
        t_params_json,
        None,
    )?;
    let blend_over = serde_json::to_value(BlendParams {
        mode: LayerBlendMode::Normal,
        composite: LayerComposite::Over,
        opacity: 1.0,
        offset: IPoint { x: 0, y: 0 },
    })
    .map_err(|e| EditorError::Failed(format!("layer.blend の引数を直列化できません: {e}")))?;
    let f_id = push_graph_node(
        g,
        "layer.blend",
        2,
        vec![PortRef::Node { id: e_id }, PortRef::Node { id: t_id }],
        blend_over,
        None,
    )?;
    let blend_mix = serde_json::to_value(BlendParams {
        mode: LayerBlendMode::Normal,
        composite: LayerComposite::Mix,
        opacity: 1.0,
        offset: IPoint { x: 0, y: 0 },
    })
    .map_err(|e| EditorError::Failed(format!("layer.blend の引数を直列化できません: {e}")))?;
    push_graph_node(
        g,
        "layer.blend",
        2,
        vec![prev, PortRef::Node { id: f_id }],
        blend_mix,
        Some(NodeMeta {
            name: None,
            locked: false,
            role: Some(LayerRole::SelectionTransform),
        }),
    )
}

/// `Step::TransformSelectedPixels`：選択範囲内の画素を切り出して自由変形する（外殻 `mix` 包摂の 1 単位ダイヤモンド DAG）。
/// - `HandleMode::Preview`：ドラッグ中の仮表示（選択範囲は解除せず、`Esc`/`CancelPreview` で 0 汚染取消可能）。
/// - `HandleMode::Commit`：1 手 Undo で確定し選択範囲を自動解除（`UnifiedUndo` 1 回で文書戻し＋選択復元）。
pub(super) fn transform_selected_pixels(
    editor: &Editor,
    st: &mut State,
    target: PaintTarget,
    corners: [[f64; 2]; 4],
    filter: WarpFilter,
    mode: HandleMode,
) -> Result<Vec<NodeId>, EditorError> {
    let (full, _) = require_single_image(st)?;
    let expr = st
        .selection
        .effective_expr()
        .cloned()
        .ok_or_else(|| EditorError::Invalid {
            message: "選択範囲がありません".into(),
            issues: Vec::new(),
        })?;
    expr.check_limits()?;

    let t_params = TransformParams {
        corners,
        canvas: TransformCanvas::Keep,
        outside: OutsideFill::Transparent,
        filter,
        preview_bounds: None,
    };
    if kura_engine::ops::image::transform::is_identity(&t_params) {
        return cancel_mask_preview(editor, st);
    }
    let t_params_json = serde_json::to_value(&t_params).map_err(|e| {
        EditorError::Failed(format!("image.transform の引数を直列化できません: {e}"))
    })?;

    let head = st.session.head().clone();
    let head_shapes = st.shapes_for(&head);
    let head_plan = if st.plan_rev == st.session.head_rev() {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(&head, &head_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };

    let mut g = head.to_graph();
    let out_id = match target {
        PaintTarget::BackboneTail => {
            let (prev, _, _, _) = resolve_insertion_boundary(editor, st, None)?;
            let (m_id, _, _) = expand_expr_into_graph(&expr, &mut g, prev, false)?;
            let out_id = push_selection_transform_diamond(&mut g, prev, m_id, t_params_json)?;
            if let Some(o) = g.outputs.iter_mut().find(|o| o.id == st.output) {
                o.from = PortRef::Node { id: out_id };
            }
            out_id
        }
        PaintTarget::Background => {
            let parsed = super::layers::tree::parse_graph(&g, st.output).ok_or_else(|| {
                EditorError::Invalid {
                    message: "この文書のレイヤー構造を解析できません".into(),
                    issues: Vec::new(),
                }
            })?;
            let root_chain =
                parsed
                    .chain(ChainTarget::Root)
                    .ok_or_else(|| EditorError::Invalid {
                        message: "背景の接続先が見つかりません".into(),
                        issues: Vec::new(),
                    })?;
            if let Some(&first_id) = root_chain.items.first() {
                ensure_downstream_identity_including(
                    &head_plan,
                    st.output,
                    first_id,
                    "背景の選択部分を変形できません",
                    "後ろに大きさや向きを変える操作があるため、背景の選択部分を変形できません",
                )?;
            } else if head_plan.spine_space_chain(st.output).is_none() {
                return Err(EditorError::Invalid {
                    message: "背景の選択部分を変形できません".into(),
                    issues: Vec::new(),
                });
            }
            let prev = parsed.root_chain_entry;
            let (m_id, _, _) = expand_expr_into_graph(&expr, &mut g, prev, false)?;
            let out_id = push_selection_transform_diamond(&mut g, prev, m_id, t_params_json)?;
            super::layers::ops::splice_after_root_preamble(&mut g, &parsed, out_id)?;
            out_id
        }
        PaintTarget::Layer(layer_id) => {
            let parsed = super::layers::tree::parse_graph(&g, st.output).ok_or_else(|| {
                EditorError::Invalid {
                    message: "この文書のレイヤー構造を解析できません".into(),
                    issues: Vec::new(),
                }
            })?;
            let layer = parsed
                .layer(layer_id)
                .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
                .clone();
            let mut check_id = Some(layer_id);
            let mut check_hops = 0usize;
            while let Some(cid) = check_id {
                check_hops += 1;
                if check_hops > parsed.layers.len() + 1 {
                    break;
                }
                if let Some(cl) = parsed.layer(cid) {
                    if cl.locked {
                        return Err(EditorError::Invalid {
                            message: "ロックされたレイヤーの選択部分は変形できません".into(),
                            issues: Vec::new(),
                        });
                    }
                    if !cl.visible {
                        return Err(EditorError::Invalid {
                            message: "非表示のレイヤーの選択部分は変形できません".into(),
                            issues: Vec::new(),
                        });
                    }
                    check_id = cl.parent;
                } else {
                    break;
                }
            }
            if !matches!(layer.kind, LayerKind::Pixel | LayerKind::Image) {
                return Err(EditorError::Invalid {
                    message: "選択部分の変形を適用できるのは背景・画素・画像レイヤーだけです"
                        .into(),
                    issues: Vec::new(),
                });
            }
            let root_ancestor = parsed.root_ancestor(layer_id).unwrap_or(layer_id);
            ensure_downstream_identity(
                &head_plan,
                st.output,
                root_ancestor,
                "このレイヤーの選択部分を変形できません",
                "後ろに大きさや向きを変える操作があるため、キャンバス座標から選択部分を変形できません",
            )?;
            let body_off = layer.body_offset()?;
            let mut ox = body_off.x;
            let mut oy = body_off.y;
            let mut cur_chain = layer.chain;
            let mut cur_parent = layer.parent;
            let mut hops = 0usize;
            while let Some(pid) = cur_parent {
                hops += 1;
                if hops > parsed.layers.len() + 1 {
                    break;
                }
                if let Some(pl) = parsed.layer(pid) {
                    if pl.kind == LayerKind::IsolatedGroup
                        && matches!(cur_chain, ChainTarget::Group(gid) if gid == pid)
                    {
                        if pl.has_branch_transform() {
                            return Err(EditorError::Invalid {
                                message:
                                    "変形や拡大縮小されたグループ内のレイヤーでは選択部分を変形できません"
                                        .into(),
                                issues: Vec::new(),
                            });
                        }
                        let p_off = pl.body_offset()?;
                        ox = ox
                            .checked_add(p_off.x)
                            .ok_or_else(|| EditorError::Invalid {
                                message: "オフセット座標が範囲外です".into(),
                                issues: Vec::new(),
                            })?;
                        oy = oy
                            .checked_add(p_off.y)
                            .ok_or_else(|| EditorError::Invalid {
                                message: "オフセット座標が範囲外です".into(),
                                issues: Vec::new(),
                            })?;
                    }
                    cur_chain = pl.chain;
                    cur_parent = pl.parent;
                } else {
                    break;
                }
            }

            let prev = layer
                .content_tail
                .or(layer.branch_tail)
                .ok_or_else(|| EditorError::Failed("レイヤーの枝出力がありません".into()))?;
            let (cons_node, cons_port) = layer
                .content_consumer
                .or(layer.branch_consumer)
                .ok_or_else(|| EditorError::Failed("レイヤーの枝接続先がありません".into()))?;
            let prev_shape = super::histogram::port_shape(&head_plan, &head_shapes, prev)
                .ok_or_else(|| EditorError::Failed("レイヤーの枝出力の形がありません".into()))?;
            let Shape::Image {
                w: Dim::Exact(lw64),
                h: Dim::Exact(lh64),
                ..
            } = prev_shape
            else {
                return Err(EditorError::Invalid {
                    message: "幅と高さが確定したレイヤーだけ選択部分を変形できます".into(),
                    issues: Vec::new(),
                });
            };
            let cw = u32::try_from(full.0)
                .map_err(|_| EditorError::TooLarge("キャンバスが大きすぎます".into()))?;
            let ch = u32::try_from(full.1)
                .map_err(|_| EditorError::TooLarge("キャンバスが大きすぎます".into()))?;
            let lw = u32::try_from(lw64)
                .map_err(|_| EditorError::TooLarge("レイヤーが大きすぎます".into()))?;
            let lh = u32::try_from(lh64)
                .map_err(|_| EditorError::TooLarge("レイヤーが大きすぎます".into()))?;

            // レイヤー局所座標へ選択マスクを揃える（docs/editing.md §24.5）：
            // オフセット (0, 0) かつキャンバス同寸なら 1:1 そのまま接続。
            // オフセットあり／異寸レイヤーならキャンバス座標系で展開した `M_canvas` へ
            // `image.canvas(rect={x: ox, y: oy, w: lw, h: lh}, fill=[0,0,0,255])` を挟んで `Gray8` 維持・外 0 で切り出す。
            let m_id = if ox == 0 && oy == 0 && lw64 == full.0 && lh64 == full.1 {
                expand_expr_into_graph(&expr, &mut g, prev, false)?.0
            } else {
                let ref_port = if expr.reads_image_pixels() {
                    let nx = ox.checked_neg().ok_or_else(|| EditorError::Invalid {
                        message: "オフセット座標が範囲外です".into(),
                        issues: Vec::new(),
                    })?;
                    let ny = oy.checked_neg().ok_or_else(|| EditorError::Invalid {
                        message: "オフセット座標が範囲外です".into(),
                        issues: Vec::new(),
                    })?;
                    let prev_canvas = push_graph_node(
                        &mut g,
                        "image.canvas",
                        1,
                        vec![prev],
                        json!({
                            "rect": { "x": nx, "y": ny, "w": cw, "h": ch },
                            "fill": null
                        }),
                        None,
                    )?;
                    PortRef::Node { id: prev_canvas }
                } else {
                    let blank_ref = push_graph_node(
                        &mut g,
                        "image.blank",
                        1,
                        Vec::new(),
                        json!({
                            "width": cw,
                            "height": ch,
                            "format": "gray8",
                            "color": [0, 0, 0, 255]
                        }),
                        None,
                    )?;
                    PortRef::Node { id: blank_ref }
                };
                let (m_canvas, _, _) = expand_expr_into_graph(&expr, &mut g, ref_port, false)?;
                push_graph_node(
                    &mut g,
                    "image.canvas",
                    1,
                    vec![PortRef::Node { id: m_canvas }],
                    json!({
                        "rect": { "x": ox, "y": oy, "w": lw, "h": lh },
                        "fill": [0, 0, 0, 255]
                    }),
                    None,
                )?
            };

            let out_id = push_selection_transform_diamond(&mut g, prev, m_id, t_params_json)?;
            if let Some(cn) = g.nodes.iter_mut().find(|n| n.id == cons_node) {
                cn.inputs[cons_port] = PortRef::Node { id: out_id };
            }
            out_id
        }
    };

    super::layers::tree::prune_unreachable(&mut g, st.output);
    g.sort_dfs()
        .map_err(|e| EditorError::from_engine("選択部分の変形の並びを整列できません", e))?;

    match mode {
        HandleMode::Preview => {
            editor
                .runtime
                .preview(|e| preview_checked(e, st, Edit::Replace { graph: g }))
                .map_err(|e| EditorError::from_engine("選択部分の変形を仮表示できません", e))?;
            Ok(Vec::new())
        }
        HandleMode::Commit(m) => {
            let before_rev = st.session.head_rev();
            let committed = editor
                .runtime
                .preview(|e| commit_checked(e, st, Edit::Replace { graph: g }, m))
                .map_err(|e| EditorError::from_engine("選択部分を変形できません", e))?;
            finish_selection_apply(editor, st, before_rev, committed, expr, full);
            Ok(if committed.noop {
                Vec::new()
            } else {
                vec![out_id]
            })
        }
    }
}

// ===== 統合 `⌘Z` / `⇧⌘Z` タイムラインと、編集ステップ後の選択同期 =====

/// 通常の文書確定後に `Committed` の正確な結果（`noop` / `merged` / 初期値戻し消滅 / 新規手）を統合タイムラインへ記録する（C1）。
pub(super) fn record_doc_commit(st: &mut State, before_rev: Rev, committed: Committed) {
    if committed.noop {
        return;
    }
    st.selection.timeline_redo.clear();
    if committed.merged {
        if let Some(TimelineEntry::Doc {
            before_rev: prev_before,
            after_rev: prev_after,
        }) = st.selection.timeline_undo.back_mut()
            && *prev_after == before_rev
        {
            if *prev_before == committed.rev {
                // Merge で 1 つ前の手と同じ中身に戻り、EditSession 側で直前エントリが消滅した
                st.selection.timeline_undo.pop_back();
            } else {
                *prev_after = committed.rev;
            }
            return;
        }
        // 防御：万一直前 Doc と突き合わせられなくても、古い rev へ戻った消滅時に偽エントリを積まない
        if committed.rev < before_rev {
            return;
        }
    }
    st.selection.push_timeline(TimelineEntry::Doc {
        before_rev,
        after_rev: committed.rev,
    });
}

/// 通常の `Step::Undo` が実行された直後の統合タイムライン同期（適用直後の `Step::Undo` でも適用直前の選択を復元する）。
pub(super) fn on_direct_doc_undo(
    editor: &Editor,
    st: &mut State,
    before_rev: Rev,
    vp: &ImageViewport,
) {
    let after_rev = st.session.head_rev();
    if after_rev == before_rev {
        return;
    }
    if let Some(TimelineEntry::Apply {
        before_rev: br,
        after_rev: ar,
        saved,
        canvas,
    }) = st.selection.timeline_undo.back().cloned()
        && ar == before_rev
        && br == after_rev
    {
        if let Some(e) = st.selection.timeline_undo.pop_back() {
            st.selection.timeline_redo.push(e);
        }
        match image_size_status(st) {
            ImageSizeStatus::Exact(sz) if sz == canvas => {
                st.selection.provisional = None;
                st.selection.current = saved;
                st.selection.canvas = st.selection.current.as_ref().map(|_| canvas);
                st.selection.bump_change_seq();
                let _ = evaluate_and_publish_or_clear(editor, st, vp, &NoMonitor);
            }
            ImageSizeStatus::UnresolvedAtMost(_) => {
                // Dim::AtMost で未確定の rev：仮復元し、直後の self.render → sync_after_step で実寸を確定検証する
                st.selection.provisional = None;
                st.selection.current = saved;
                st.selection.canvas = st.selection.current.as_ref().map(|_| canvas);
                st.selection.eval = None;
                st.selection.bump_change_seq();
            }
            _ => {}
        }
        return;
    }
    if matches!(
        st.selection.timeline_undo.back(),
        Some(TimelineEntry::Doc {
            before_rev: br,
            after_rev: ar,
        }) if *ar == before_rev && *br == after_rev
    ) && let Some(e) = st.selection.timeline_undo.pop_back()
    {
        st.selection.timeline_redo.push(e);
    }
}

/// 通常の `Step::Redo` が実行された直後の統合タイムライン同期。
pub(super) fn on_direct_doc_redo(editor: &Editor, st: &mut State, before_rev: Rev) {
    let after_rev = st.session.head_rev();
    if after_rev == before_rev {
        return;
    }
    if matches!(
        st.selection.timeline_redo.last(),
        Some(TimelineEntry::Apply {
            before_rev: br,
            after_rev: ar,
            ..
        }) if *br == before_rev && *ar == after_rev
    ) && let Some(e) = st.selection.timeline_redo.pop()
    {
        st.selection.timeline_undo.push_back(e);
        clear_active_and_published(editor, st);
        return;
    }
    if matches!(
        st.selection.timeline_redo.last(),
        Some(TimelineEntry::Doc {
            before_rev: br,
            after_rev: ar,
        }) if *br == before_rev && *ar == after_rev
    ) && let Some(e) = st.selection.timeline_redo.pop()
    {
        st.selection.timeline_undo.push_back(e);
    }
}

/// `Step::UnifiedUndo`：選択範囲と文書の統合取り消し（`docs/editing.md` §21.5）。
pub(super) fn unified_undo(
    editor: &Editor,
    st: &mut State,
    vp: &ImageViewport,
) -> Result<Vec<NodeId>, EditorError> {
    if st.selection.provisional.take().is_some() {
        st.selection.bump_change_seq();
    }
    st.paint_stream = None;
    if st.session.cancel_preview().is_some() {
        editor
            .runtime
            .preview(|e| ensure_plan(e, st).map_err(EngineError::Invalid))
            .map_err(|e| EditorError::from_engine("仮の状態を取り消せません", e))?;
    }
    while let Some(entry) = st.selection.timeline_undo.pop_back() {
        match entry {
            TimelineEntry::Selection {
                before,
                after,
                canvas,
            } => {
                let canvas_ok = match image_size_status(st) {
                    ImageSizeStatus::Exact(sz) => sz == canvas,
                    ImageSizeStatus::UnresolvedAtMost(_) => st.selection.canvas == Some(canvas),
                    ImageSizeStatus::NotSingleImage => false,
                };
                if !canvas_ok {
                    // 古い寸法の選択エントリは安全に読み飛ばす
                    continue;
                }
                st.session.seal();
                st.selection.current = before.clone();
                st.selection.canvas = before.as_ref().map(|_| canvas);
                st.selection.bump_change_seq();
                if st.selection.undo_stack.pop_back().is_some() {
                    st.selection.redo_stack.push(after.clone());
                }
                st.selection.timeline_redo.push(TimelineEntry::Selection {
                    before,
                    after,
                    canvas,
                });
                let _ = evaluate_and_publish_or_clear(editor, st, vp, &NoMonitor);
                return Ok(Vec::new());
            }
            TimelineEntry::Apply {
                before_rev,
                after_rev,
                saved,
                canvas,
            } => {
                if !st.session.can_undo() || st.session.head_rev() != after_rev {
                    continue;
                }
                let undone = editor
                    .runtime
                    .preview(|e| {
                        let rev = st.session.undo();
                        ensure_plan(e, st).map_err(EngineError::Invalid)?;
                        Ok::<_, EngineError>(rev)
                    })
                    .map_err(|e| EditorError::from_engine("取り消せません", e))?;
                st.selection.timeline_redo.push(TimelineEntry::Apply {
                    before_rev,
                    after_rev,
                    saved: saved.clone(),
                    canvas,
                });
                if undone == Some(before_rev) {
                    match image_size_status(st) {
                        ImageSizeStatus::Exact(sz) if sz == canvas => {
                            st.selection.current = saved;
                            st.selection.canvas = st.selection.current.as_ref().map(|_| canvas);
                            st.selection.bump_change_seq();
                            let _ = evaluate_and_publish_or_clear(editor, st, vp, &NoMonitor);
                        }
                        ImageSizeStatus::UnresolvedAtMost(_) => {
                            st.selection.current = saved;
                            st.selection.canvas = st.selection.current.as_ref().map(|_| canvas);
                            st.selection.eval = None;
                            st.selection.bump_change_seq();
                        }
                        _ => {}
                    }
                }
                return Ok(Vec::new());
            }
            TimelineEntry::Doc {
                before_rev,
                after_rev,
            } => {
                if !st.session.can_undo() || st.session.head_rev() != after_rev {
                    continue;
                }
                editor
                    .runtime
                    .preview(|e| {
                        st.session.undo();
                        ensure_plan(e, st).map_err(EngineError::Invalid)
                    })
                    .map_err(|e| EditorError::from_engine("取り消せません", e))?;
                st.selection.timeline_redo.push(TimelineEntry::Doc {
                    before_rev,
                    after_rev,
                });
                return Ok(Vec::new());
            }
        }
    }
    // タイムラインが空でも文書履歴が残っていればそのまま文書 Undo へ繋ぐ
    if st.session.can_undo() {
        editor
            .runtime
            .preview(|e| {
                st.session.undo();
                ensure_plan(e, st).map_err(EngineError::Invalid)
            })
            .map_err(|e| EditorError::from_engine("取り消せません", e))?;
    }
    Ok(Vec::new())
}

/// `Step::UnifiedRedo`：選択範囲と文書の統合やり直し（`docs/editing.md` §21.5）。
pub(super) fn unified_redo(
    editor: &Editor,
    st: &mut State,
    vp: &ImageViewport,
) -> Result<Vec<NodeId>, EditorError> {
    if st.selection.provisional.take().is_some() {
        st.selection.bump_change_seq();
    }
    st.paint_stream = None;
    if st.session.cancel_preview().is_some() {
        editor
            .runtime
            .preview(|e| ensure_plan(e, st).map_err(EngineError::Invalid))
            .map_err(|e| EditorError::from_engine("仮の状態を取り消せません", e))?;
    }
    while let Some(entry) = st.selection.timeline_redo.pop() {
        match entry {
            TimelineEntry::Selection {
                before,
                after,
                canvas,
            } => {
                let canvas_ok = match image_size_status(st) {
                    ImageSizeStatus::Exact(sz) => sz == canvas,
                    ImageSizeStatus::UnresolvedAtMost(_) => {
                        st.selection.canvas.is_none_or(|c| c == canvas)
                    }
                    ImageSizeStatus::NotSingleImage => false,
                };
                if !canvas_ok {
                    continue;
                }
                st.session.seal();
                st.selection.current = after.clone();
                st.selection.canvas = after.as_ref().map(|_| canvas);
                st.selection.bump_change_seq();
                if st.selection.redo_stack.pop().is_some() {
                    if st.selection.undo_stack.len() >= SELECTION_HISTORY_MAX {
                        st.selection.undo_stack.pop_front();
                    }
                    st.selection.undo_stack.push_back(before.clone());
                }
                st.selection
                    .timeline_undo
                    .push_back(TimelineEntry::Selection {
                        before,
                        after,
                        canvas,
                    });
                let _ = evaluate_and_publish_or_clear(editor, st, vp, &NoMonitor);
                return Ok(Vec::new());
            }
            TimelineEntry::Apply {
                before_rev,
                after_rev,
                saved,
                canvas,
            } => {
                if !st.session.can_redo() || st.session.head_rev() != before_rev {
                    continue;
                }
                editor
                    .runtime
                    .preview(|e| {
                        st.session.redo();
                        ensure_plan(e, st).map_err(EngineError::Invalid)
                    })
                    .map_err(|e| EditorError::from_engine("やり直せません", e))?;
                st.selection.timeline_undo.push_back(TimelineEntry::Apply {
                    before_rev,
                    after_rev,
                    saved,
                    canvas,
                });
                clear_active_and_published(editor, st);
                return Ok(Vec::new());
            }
            TimelineEntry::Doc {
                before_rev,
                after_rev,
            } => {
                if !st.session.can_redo() || st.session.head_rev() != before_rev {
                    continue;
                }
                editor
                    .runtime
                    .preview(|e| {
                        st.session.redo();
                        ensure_plan(e, st).map_err(EngineError::Invalid)
                    })
                    .map_err(|e| EditorError::from_engine("やり直せません", e))?;
                st.selection.timeline_undo.push_back(TimelineEntry::Doc {
                    before_rev,
                    after_rev,
                });
                return Ok(Vec::new());
            }
        }
    }
    if st.session.can_redo() {
        editor
            .runtime
            .preview(|e| {
                st.session.redo();
                ensure_plan(e, st).map_err(EngineError::Invalid)
            })
            .map_err(|e| EditorError::from_engine("やり直せません", e))?;
    }
    Ok(Vec::new())
}

/// `Editor::run`（`edit_step` / `edit_view`）の描画後に選択範囲を同期して `StepOutcome.selection` を組む。
/// - 1 枚画像でなくなった（音声・フレーム列）、または確定した出力 0 の寸法が変わった → 自動クリア。
/// - `Dim::AtMost` で現在 `rev` の実寸が未確定（`Superseded`・`Failed` 等）のときは次回確定描画までクリアを保留する（M2）。
/// - 画素を読む選択（`Wand`・`ColorRange`）が有効かつ文書 rev が変わった → 最新出力 0 で再評価。
/// - 図形・筆のみの選択は寸法不変なら再評価 0 回・同じ `gen` のまま返す。
pub(super) fn sync_after_step(
    editor: &Editor,
    st: &mut State,
    vp: &ImageViewport,
) -> Option<SelectionSummary> {
    let full = match image_size_status(st) {
        ImageSizeStatus::NotSingleImage => {
            if st.selection.effective_expr().is_some()
                || !st.selection.undo_stack.is_empty()
                || !st.selection.redo_stack.is_empty()
            {
                auto_clear_for_size_change(editor, st);
            }
            return None;
        }
        ImageSizeStatus::UnresolvedAtMost(upper) => {
            // まだ段 0 描画が確定していない Dim::AtMost rev では寸法不一致と誤認して履歴を消さない（M2）
            let fallback = st.selection.canvas.unwrap_or(upper);
            return Some(st.selection.summary(
                fallback,
                st.session.can_undo(),
                st.session.can_redo(),
            ));
        }
        ImageSizeStatus::Exact(full) => full,
    };
    if let Some(prev_size) = st.selection.canvas
        && prev_size != full
    {
        auto_clear_for_size_change(editor, st);
    } else if let Some(expr) = st.selection.effective_expr() {
        let needs_reeval = match &st.selection.eval {
            None => true,
            Some(ev) => {
                ev.full != full || (expr.reads_image_pixels() && ev.rev != st.session.rev())
            }
        };
        if needs_reeval {
            let _ = evaluate_and_publish_or_clear(editor, st, vp, &NoMonitor);
        }
    }
    Some(
        st.selection
            .summary(full, st.session.can_undo(), st.session.can_redo()),
    )
}
