//! 画像エディタのセッション（M12 の段 4。docs/editing.md §12.8・§12.12・§12.13、docs/architecture.md §3）。ロジックは
//! kura-core の `edit::editor`。
//!
//! - どれも `spawn_blocking` で動かし、ジョブにしない（利用者がその場で待つ表示の用意。描くのはエディタのプレビューのプール、
//!   予算の確保はプールの外）。保存（`edit_save`）だけが保存のジョブを積む。
//! - `edit_open` → `{ session, …, result }`：前のエディタは閉じる。下書きがあれば `draft.exists`（`fromDraft: true` で開き直すと
//!   下書きの文書で開く）。
//! - `edit_step`（手をまとめて当て、描くのは最後に 1 回）・`edit_view`（パン・ズーム・段の変更だけ）→ 状態・文書の差分・表示。
//!   表示のタイルは kura:// の `/edit/{session}/{rev}/{level}/{frame}/{tx}/{ty}`（`.png` で PNG）で、`view.changed` のタイル
//!   だけを今の rev で取り直す。新しい要求が来ると前の描画は止まり、`view.type` が `superseded` になる（当てた手は残る）。
//! - 手は kura-engine の `Edit`（feature `specta` で TS に出す）。断った手は `rejected`（指摘はノード・引数つき）、描けなければ
//!   `view.type` が `failed`（`TooLarge`・`Busy`・`Invalid`・`ToolMissing`）。
//!
//! DTO はほかの班の dto.rs の変更とぶつからないよう、このファイルに置く（名前は `Edit` で始める）。

use kura_core::edit::HorizonSuggestion;
use kura_core::edit::editor::audio::handles::{AudioNodeView, Handle, HandleMode, Marks};
use kura_core::edit::editor::audio::measure::{LoudnessState, LoudnessValues};
use kura_core::edit::editor::audio::peaks::PeaksInfo;
use kura_core::edit::editor::audio::timeline::SourcePiece;
use kura_core::edit::editor::formats::EditFormats;
use kura_core::edit::editor::{
    self, AudioLength, AudioSourceInfo, AudioViewInfo, AudioViewport, ChainTarget, ChangedSpans,
    ChangedTiles, CompareViewOutcome, DisplayColorSpace, DisplayHistogram, DocDelta, DraftInfo,
    EditorEnv, EditorError, FrameInfo, HistogramTarget, ImageCompare, ImageCompareMapping,
    ImageCompareView, ImageNodeInfo, ImageViewInfo, ImageViewport, LayerImportWarning,
    LayerInterpolation, LayerKind, LayerMaskInit, LayerMode, LayerResizeSpec, LayerSummary,
    LayerThumbInfo, LayerThumbOutcome, LayerTree, MaskViewInfo, MaskViewOutcome, MlRemoveBgTarget,
    MlSelectOutcome, MlStepOutcome, NodeSummary, OpenRequest, Opened, PaintTarget, Problem,
    ProblemCode, Rejected, Sampled, SaveMode, SaveStarted, SelectionCombineMode, SelectionOp,
    SelectionOpOutcome, SelectionRefineSummary, SelectionSummary, SourceInfo, Status, Step,
    StepOutcome, UnmanagedColorProfile, VersionSummary, ViewInfo, ViewOutcome, Viewport,
};
use kura_core::edit::save::{PendingSave, PendingSaveMode, pending_saves};
use kura_core::ml_worker::MlGenerator;
use kura_engine::Issue;
use kura_engine::doc::{FormatChoice, NodeId, NodeMeta, OutputSpec, PortRef};
use kura_engine::geom::{FixedRect, IPoint, IRect};
use kura_engine::imaging::warp::{OutsideFill, TransformCanvas, UNIT_QUAD, WarpFilter};
use kura_engine::op::OpDescriptor;
use kura_engine::ops::image::liquify::LiquifyEdge;
use kura_engine::ops::image::perspective::PerspectiveMode;
use kura_engine::ops::image::rotate::RotateCanvas;
use kura_engine::ops::layer::blend::LayerBlendMode;
use kura_engine::ops::mask::fill::MaskFillBlend;
use kura_engine::ops::mask::shape::{FillRule, ShapeKind};
use kura_engine::paint::{Connectivity, FixedPointList};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::specta_types::JsonValue;
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::State;

use super::blocking;
use crate::dto::JobStateDto;
use crate::error::{AppError, AppErrorCode};
use crate::state::AppState;

// ===== 入力 =====

/// 矩形（等倍のキャンバスの座標）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct EditRectDto {
    pub x: i64,
    pub y: i64,
    pub w: u32,
    pub h: u32,
}

/// 区間（フレームの半開区間 [start, end)）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub struct EditSpanDto {
    pub start: u64,
    pub end: u64,
}

/// 表示の要求（ビューポート）：種類ごとの和（`type` で分ける）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditViewportDto {
    Image(EditImageViewportDto),
    Audio(EditAudioViewportDto),
}

/// 音声の表示の要求。区間はどれも出力のフレーム。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditAudioViewportDto {
    /// 見えている区間（波形の段の作り直しを見えている所から進める。描く範囲には入れない）。
    pub visible: Option<EditSpanDto>,
    /// 描いて配ってほしい区間（4 つまで。先のものほど優先。`/edit/{session}/{rev}/pcm/…` で取る区間）。
    pub spans: Vec<EditSpanDto>,
    /// 操作中（ドラッグの途中）：波形の段を直さない・裏の仕事をしない。
    pub interacting: bool,
    /// 編集中のノード（キャッシュに固定する）。
    pub focus: Option<u32>,
    /// 裏の仕事（波形の段の作り直し・ラウドネスの計り）を少し進める。
    pub work: bool,
    /// スペクトルの頼み（2 つまで：前と後。M17 段 4。省けば頼まない）。
    #[serde(default)]
    pub spec: Vec<EditSpecRequestDto>,
    /// スペクトログラムの頼み（M17 段 8。見えている区間 `visible` を時間の縮小の段で作る。省けば頼まない）。
    #[serde(default)]
    pub spectro: Option<EditSpectroRequestDto>,
    /// 試聴の頼み（一時的に外して聞く。M17 段 6。省けば頼まない）。
    #[serde(default)]
    pub audition: Option<EditAuditionRequestDto>,
    /// 圧縮量の段の頼み（M18 段 5。ノードの表示だけの系列と入力・出力の水準。省けば頼まない）。
    #[serde(default)]
    pub dynamics: Option<EditDynamicsRequestDto>,
}

/// 圧縮量の段の頼み（M18 段 5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditDynamicsRequestDto {
    /// ノード（出力の時間の写しの連鎖にあるもの。系列を出さないノードなら状態は null）。
    pub node: u32,
    /// 面の幅（CSS の画素）。段は Rust が見えている区間とこの幅から選ぶ（1 画素に 1 列以上の最も粗い段）。
    pub width: u32,
    /// 作り始める所（再生位置か、止まっていればカーソル。出力のフレーム）。null は見えている区間の頭から。
    pub anchor: Option<u64>,
}

/// 試聴の頼み（M17 段 6）：ノード `bypass` を外した音を、区間 `spans`（再生の先読み。長い音声だけ使う）で描いて配る。文書は
/// 変えない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditAuditionRequestDto {
    pub bypass: u32,
    pub spans: Vec<EditSpanDto>,
}

/// 試聴の様子（M17 段 6）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditAuditionPhaseDto {
    /// 外した音を配れる（`auditionId` で取る）。
    Ready,
    /// 外した音の流し解きを裏で進めている（その間の `auditionId` は `samplesId`：外していない音）。
    Solving { progress: f64 },
    /// 外せない（文書にないノード・外すと出力の形が変わる・計画を作れない）。
    Unavailable,
}

/// 試聴の情報（M17 段 6）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditAuditionDto {
    /// 外すノード。
    pub node: u32,
    pub phase: EditAuditionPhaseDto,
    /// 試聴の値の有効な区間（`/edit/{session}/audition/{auditionId}/pcm/…` で取れる所）。
    pub valid: Vec<EditSpanDto>,
    /// 外して聞く音のラウドネス（`edit_measure` の `audition` で頼む。`auditionId` で覚える）。
    pub loudness: EditLoudnessStateDto,
}

impl From<kura_core::edit::editor::audio::audition::AuditionInfo> for EditAuditionDto {
    fn from(a: kura_core::edit::editor::audio::audition::AuditionInfo) -> Self {
        use kura_core::edit::editor::audio::audition::AuditionPhase;
        Self {
            node: a.node.0,
            phase: match a.phase {
                AuditionPhase::Ready => EditAuditionPhaseDto::Ready,
                AuditionPhase::Solving(progress) => EditAuditionPhaseDto::Solving { progress },
                AuditionPhase::Unavailable => EditAuditionPhaseDto::Unavailable,
            },
            valid: a
                .valid
                .into_iter()
                .map(|(start, end)| EditSpanDto { start, end })
                .collect(),
            loudness: a.loudness.into(),
        }
    }
}

/// 計る音の役（M17 段 6。音量を合わせて聞く）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditMeasureTargetDto {
    /// 今の出力（表示の `samplesId`）。
    Output,
    /// 元（全部のノードを外した計画の出力。入力の全体）。
    Input,
    /// 外して聞く音（`auditionId`。外して聞いていなければ invalid）。
    Audition,
}

impl From<EditMeasureTargetDto> for kura_core::edit::editor::audio::measure::MeasureTarget {
    fn from(t: EditMeasureTargetDto) -> Self {
        match t {
            EditMeasureTargetDto::Output => Self::Output,
            EditMeasureTargetDto::Input => Self::Input,
            EditMeasureTargetDto::Audition => Self::Audition,
        }
    }
}

/// スペクトルのチャンネル（M17 段 4）：番号（0 から）・M・S・和（各チャンネルのパワーの和）。中身のない変種も `{}` の形に
/// する（内部のタグの単位の変種は知らない項目を拒まない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditSpecChannelDto {
    Index { index: u16 },
    Mid {},
    Side {},
    Sum {},
}

impl From<EditSpecChannelDto> for kura_engine::audio::spec::SpecChannel {
    fn from(c: EditSpecChannelDto) -> Self {
        match c {
            EditSpecChannelDto::Index { index } => Self::Index(index),
            EditSpecChannelDto::Mid {} => Self::Mid,
            EditSpecChannelDto::Side {} => Self::Side,
            EditSpecChannelDto::Sum {} => Self::Sum,
        }
    }
}

impl From<kura_engine::audio::spec::SpecChannel> for EditSpecChannelDto {
    fn from(c: kura_engine::audio::spec::SpecChannel) -> Self {
        use kura_engine::audio::spec::SpecChannel;
        match c {
            SpecChannel::Index(index) => Self::Index { index },
            SpecChannel::Mid => Self::Mid {},
            SpecChannel::Side => Self::Side {},
            SpecChannel::Sum => Self::Sum {},
        }
    }
}

/// スペクトルのポートの向き（ノードの入力＝前・出力＝後）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditSpecSideDto {
    Input,
    Output,
}

impl From<EditSpecSideDto> for kura_core::edit::editor::audio::spec::SpecSide {
    fn from(s: EditSpecSideDto) -> Self {
        match s {
            EditSpecSideDto::Input => Self::Input,
            EditSpecSideDto::Output => Self::Output,
        }
    }
}

impl From<kura_core::edit::editor::audio::spec::SpecSide> for EditSpecSideDto {
    fn from(s: kura_core::edit::editor::audio::spec::SpecSide) -> Self {
        use kura_core::edit::editor::audio::spec::SpecSide;
        match s {
            SpecSide::Input => Self::Input,
            SpecSide::Output => Self::Output,
        }
    }
}

/// スペクトルの頼み 1 つ（M17 段 4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditSpecRequestDto {
    /// ノード（null は文書の出力で、向きは `output`。ノードは出力の時間の写しの連鎖にあるものだけ）。
    pub node: Option<u32>,
    pub side: EditSpecSideDto,
    pub channel: EditSpecChannelDto,
    /// 出力のフレームの区間（先のものほど先に作る）。
    pub spans: Vec<EditSpanDto>,
}

/// スペクトログラムのチャンネルの選び方（M17 段 8）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditSpectroChannelsDto {
    /// チャンネルごとの段（波形と同じ。モノラルは 1 段）。
    Split {},
    /// 1 つ（和・M・S・各チャンネル）。
    One { channel: EditSpecChannelDto },
}

impl From<EditSpectroChannelsDto> for kura_core::edit::editor::audio::spectro::SpectroChannels {
    fn from(c: EditSpectroChannelsDto) -> Self {
        match c {
            EditSpectroChannelsDto::Split {} => Self::Split,
            EditSpectroChannelsDto::One { channel } => Self::One(channel.into()),
        }
    }
}

/// スペクトログラムの頼み（M17 段 8）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditSpectroRequestDto {
    /// ノード（null は文書の出力で、向きは `output`。ノードは出力の時間の写しの連鎖にあるものだけ）。
    pub node: Option<u32>,
    pub side: EditSpecSideDto,
    pub channels: EditSpectroChannelsDto,
    /// 面の幅（CSS の画素）。段は Rust が見えている区間とこの幅から選ぶ（1 画素に 1 列以上の最も粗い段）。
    pub width: u32,
    /// 作り始める所（再生位置か、止まっていればカーソル。出力のフレーム）。null は見えている区間の頭から。
    pub anchor: Option<u64>,
}

/// 画像の表示の要求。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditImageViewportDto {
    /// 表示するフレーム（1 枚の画像は 0）。
    pub frame: u32,
    /// 表示する範囲（等倍のキャンバスの座標）。null は全体。
    pub rect: Option<EditRectDto>,
    /// 等倍の 1 画素あたりの装置の画素（拡大率 × devicePixelRatio）。段は Rust が決める。
    pub scale: f64,
    /// 操作中（ドラッグ・ズームの途中）なら 1 段粗く描く。
    pub interacting: bool,
    /// 編集中のノード（キャッシュに固定する）。
    pub focus: Option<u32>,
}

impl From<EditImageViewportDto> for ImageViewport {
    fn from(v: EditImageViewportDto) -> Self {
        Self {
            frame: v.frame,
            rect: v.rect.map(|r| IRect::new(r.x, r.y, r.w, r.h)),
            scale: v.scale,
            interacting: v.interacting,
            focus: v.focus.map(NodeId),
        }
    }
}

impl From<EditViewportDto> for Viewport {
    fn from(v: EditViewportDto) -> Self {
        match v {
            EditViewportDto::Image(v) => Self::Image(v.into()),
            EditViewportDto::Audio(v) => Self::Audio(AudioViewport {
                visible: v.visible.map(|s| (s.start, s.end)),
                spans: v.spans.into_iter().map(|s| (s.start, s.end)).collect(),
                interacting: v.interacting,
                focus: v.focus.map(NodeId),
                work: v.work,
                spec: v
                    .spec
                    .into_iter()
                    .map(|r| kura_core::edit::editor::audio::spec::SpecRequest {
                        node: r.node.map(NodeId),
                        side: r.side.into(),
                        channel: r.channel.into(),
                        spans: r.spans.into_iter().map(|s| (s.start, s.end)).collect(),
                    })
                    .collect(),
                spectro: v.spectro.map(|r| {
                    kura_core::edit::editor::audio::spectro::SpectroRequest {
                        node: r.node.map(NodeId),
                        side: r.side.into(),
                        channels: r.channels.into(),
                        width: r.width,
                        anchor: r.anchor,
                    }
                }),
                audition: v.audition.map(|a| {
                    kura_core::edit::editor::audio::audition::AuditionRequest {
                        bypass: NodeId(a.bypass),
                        spans: a.spans.into_iter().map(|s| (s.start, s.end)).collect(),
                    }
                }),
                dynamics: v.dynamics.map(|r| {
                    kura_core::edit::editor::audio::dynamics::DynamicsRequest {
                        node: NodeId(r.node),
                        width: r.width,
                        anchor: r.anchor,
                    }
                }),
            }),
        }
    }
}

/// 描画・修正の書き込み先（`EditStepDto::Paint` / `EditStepDto::PaintStream`。M23 段 4）。
/// 内部タグ付きの単位変種でも未知項目を拒めるよう `{}` 形にする。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditPaintTargetDto {
    /// 背骨末尾互換（従来の `targetLayer` 省略相当）。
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

/// 手 1 つ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum EditStepDto {
    /// 確定する（`merge` は同じ引数を続けて変える手を 1 手にまとめる：キーボードの矢印・数値の入力）。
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
    /// まとめている途中の手を閉じる（blur・Enter）。
    Seal,
    /// 描画・修正の動作（`paint.actions` の要素）を 1 手で確定適用する：
    /// `target` で背骨末尾・背景・指定レイヤー（画素・画像）を選べる（M23 段 4）。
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
    /// ポインタ離上時は `CommitPreview { mode: "step" }` で 1 手確定、中止時は `CancelPreview` で 0 汚染破棄する。
    PaintStream {
        #[specta(type = Vec<JsonValue>)]
        actions: Vec<serde_json::Value>,
        #[serde(default)]
        #[specta(optional)]
        target: EditPaintTargetDto,
    },
    /// 音声のハンドル（表示している出力のフレーム）を、ノード `node` の引数にする（なければ末尾に足す）。Rust が下流の時間の
    /// 写しを逆にたどってノードの座標にする。外したノードは有効に戻す。写せなければ断る。
    Handle {
        handle: EditHandleDto,
        node: Option<u32>,
        mode: EditHandleModeDto,
    },
    /// レベル・ホワイトバランスの［自動］（M19 段 5）：対象ノードの入力 0 を等倍で解析して通常の `SetParams` として書く。
    AutoAdjust {
        node: u32,
    },
    /// ホワイトバランス［グレー点スポイト］（M19 段 7）：対象ノードの入力 0 の 1 画素を等倍で拾い、
    /// 中立グレーにする `(temperature, tint)` を線形光逆算して 1 手で書く。
    WhiteBalancePick {
        node: u32,
        frame: u32,
        x: i64,
        y: i64,
        #[serde(default)]
        in_node_space: bool,
    },
    /// プリセット（M14 レシピ）を指定位置 `at`（`0..=nodes.len()`）へ 1 手で挿入する（M19 段 7）。
    ApplyPreset {
        recipe_id: i64,
        at: u32,
    },
    /// 選択範囲へマスク付き調整・効果ダイヤモンドを `Edit::InsertSubgraph` 1 手で当てる（M21 段 4）。
    ApplySelectionAdjust {
        op: String,
        v: u16,
        #[specta(type = JsonValue)]
        params: serde_json::Value,
        #[serde(default)]
        at: Option<u32>,
    },
    /// 選択範囲を塗る（末尾 `mask.refine` ＋ `mask.fill` を 1 手で挿入。M21 段 4）。
    ApplySelectionFill {
        color: [u8; 4],
        opacity: f64,
        #[serde(default)]
        blend: EditMaskFillBlendDto,
        #[serde(default)]
        at: Option<u32>,
    },
    /// 選択範囲を消す（末尾 `mask.refine` ＋ `mask.erase` を 1 手で挿入。M21 段 4）。
    ApplySelectionErase {
        opacity: f64,
        #[serde(default)]
        at: Option<u32>,
    },
    /// 選択範囲で切り抜く（単一整数矩形は `image.crop` 1 ノード、それ以外は反転 `mask.erase` ＋ `image.crop` 1 手。M21 段 4）。
    ApplySelectionCrop,
    /// 確定済みマスク付き操作（`layer.blend` / `mask.fill` / `mask.erase`）のマスク枝へ筆を加筆する（M21 段 4・段 6）。
    PaintNodeMask {
        node: u32,
        #[specta(type = Vec<JsonValue>)]
        actions: Vec<serde_json::Value>,
    },
    /// マスク付き調整ダイヤモンド（`layer.blend`）のマスクを外し、調整ノードを背骨へ昇格する（M21 段 4・段 6）。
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
    /// 指定レイヤー（グループ・クリップ基底なら子孫ごと）を 1 手で削除する（M22 段 2）。
    RemoveLayer {
        layer: u32,
    },
    /// 指定レイヤーを直上へ 1 手で複製する（M22 段 2）。
    DuplicateLayer {
        layer: u32,
    },
    /// 指定レイヤーを別位置・別階層へ 1 手で移動する（M22 段 2）。
    MoveLayer {
        layer: u32,
        target: EditChainTargetDto,
        at: u32,
    },
    /// 同一鎖上の選択レイヤー群を 1 手でグループ化する（M22 段 2）。
    GroupLayers {
        layers: Vec<u32>,
        #[serde(default = "default_true")]
        #[specta(optional)]
        pass_through: bool,
        #[serde(default)]
        #[specta(optional)]
        name: Option<String>,
    },
    /// 指定グループを 1 手で解除し、子レイヤーを親鎖へ展開する（M22 段 2）。
    UngroupLayer {
        layer: u32,
    },
    /// 指定レイヤーのクリッピング ON/OFF を 1 手で切り替える（M22 段 2）。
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
    /// 指定レイヤーの合成モード（通過⇔分離 1 手変換含む）・不透明度を変更する（M22 段 2）。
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
    /// 指定レイヤーを直下のレイヤーまたは背景と 1 手で結合する（M22 段 2）。
    MergeDown {
        layer: u32,
    },
    /// 同一鎖上の 2 つ以上の選択レイヤーを 1 枚の画素レイヤーへ 1 手で結合する（M22 段 2）。
    MergeLayers {
        layers: Vec<u32>,
    },
    /// 画像全体を 1 枚に統合（平坦化）する（1 Undo 手。M22 段 2）。
    FlattenLayers,
    /// 対象（平坦背骨・背景・画素／画像／分離グループ）へ自由変形（`image.transform` v1）を適用・再編集する（M24 段 4）。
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
    /// 対象（平坦背骨・背景・画素／画像／分離グループ）へ制御格子ワープ（`image.warp` v1）を適用・再編集する（M24 段 4）。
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
    /// 背骨末尾（または指定 `image.perspective` ノード）へ遠近の補正（`image.perspective` v1）を適用・再編集する（M24 段 4）。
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
    /// 対象（平坦背骨・背景・画素／画像／分離グループ）へゆがみ（`image.liquify` v1）をストリーミング追記・確定する（M24 段 4）。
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
    /// 確定済みマスク付き操作・レイヤーマスク枝末尾を自由変形する（`canvas: Keep, outside: Mask`、`Gray8` 維持。M24 段 4）。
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
    /// 確定済みマスク付き操作・レイヤーマスク枝末尾をワープする（`canvas: Keep, outside: Mask`、`Gray8` 維持。M24 段 4）。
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
    /// 図形レイヤーの基本図形を等価な 3 次ベジェパスへ 1 Undo 手で変換する（M25 段 4）。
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
    /// レイヤー効果（`layer.effects` v1）を外し `blend.offset` を 1 手で復元する（M25 段 4）。
    RemoveLayerEffects {
        layer: u32,
    },
}

fn default_handle_step() -> EditHandleModeDto {
    EditHandleModeDto::Step
}

fn default_transform_canvas_keep() -> EditTransformCanvasDto {
    EditTransformCanvasDto::Keep
}

fn default_unit_quad() -> [[f64; 2]; 4] {
    UNIT_QUAD
}

/// 自由変形・ワープのキャンバス決め方（M24 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditTransformCanvasDto {
    /// 変形後の外接矩形に合わせてキャンバスを広げる。
    #[default]
    Expand,
    /// 元のキャンバス寸法を保つ。
    Keep,
}

impl From<EditTransformCanvasDto> for TransformCanvas {
    fn from(c: EditTransformCanvasDto) -> Self {
        match c {
            EditTransformCanvasDto::Expand => Self::Expand,
            EditTransformCanvasDto::Keep => Self::Keep,
        }
    }
}

/// 自由変形・ワープの外側領域の扱い（M24 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditOutsideFillDto {
    /// 外側を完全透明で埋める。
    #[default]
    Transparent,
    /// 外側を画像の端の色で引き伸ばして埋める。
    Clamp,
    /// マスク専用（`Gray8`/`Gray16` 維持・外側は 0・線形カバレッジ補間）。
    Mask,
}

impl From<EditOutsideFillDto> for OutsideFill {
    fn from(o: EditOutsideFillDto) -> Self {
        match o {
            EditOutsideFillDto::Transparent => Self::Transparent,
            EditOutsideFillDto::Clamp => Self::Clamp,
            EditOutsideFillDto::Mask => Self::Mask,
        }
    }
}

/// 変形 4 操作の補間フィルタ（M24 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditWarpFilterDto {
    /// 最近傍（ドット絵向け）。
    Nearest,
    /// バイリニア（線形光補間）。
    Bilinear,
    /// Lanczos3（高品質線形光補間）。
    #[default]
    Lanczos3,
}

impl From<EditWarpFilterDto> for WarpFilter {
    fn from(f: EditWarpFilterDto) -> Self {
        match f {
            EditWarpFilterDto::Nearest => Self::Nearest,
            EditWarpFilterDto::Bilinear => Self::Bilinear,
            EditWarpFilterDto::Lanczos3 => Self::Lanczos3,
        }
    }
}

/// 遠近の補正モード（M24 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditPerspectiveModeDto {
    /// 垂直・水平・縦横比スライダーによる補正。
    #[default]
    Sliders,
    /// 4 点指定による正面化補正。
    Quad,
}

impl From<EditPerspectiveModeDto> for PerspectiveMode {
    fn from(m: EditPerspectiveModeDto) -> Self {
        match m {
            EditPerspectiveModeDto::Sliders => Self::Sliders,
            EditPerspectiveModeDto::Quad => Self::Quad,
        }
    }
}

/// 遠近の補正（`sliders` モード）のキャンバス決め方（M24 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditRotateCanvasDto {
    /// 最大内接矩形へ自動で切り抜く。
    #[default]
    Crop,
    /// 元のキャンバス寸法を保つ。
    Keep,
    /// 補正後の外接矩形に合わせてキャンバスを広げる。
    Expand,
}

impl From<EditRotateCanvasDto> for RotateCanvas {
    fn from(c: EditRotateCanvasDto) -> Self {
        match c {
            EditRotateCanvasDto::Crop => Self::Crop,
            EditRotateCanvasDto::Keep => Self::Keep,
            EditRotateCanvasDto::Expand => Self::Expand,
        }
    }
}

/// ゆがみのキャンバス外参照の扱い（M24 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditLiquifyEdgeDto {
    /// 外側を画像の端の色で引き伸ばして参照する。
    #[default]
    Clamp,
    /// 外側を透明として参照する。
    Transparent,
}

impl From<EditLiquifyEdgeDto> for LiquifyEdge {
    fn from(e: EditLiquifyEdgeDto) -> Self {
        match e {
            EditLiquifyEdgeDto::Clamp => Self::Clamp,
            EditLiquifyEdgeDto::Transparent => Self::Transparent,
        }
    }
}

/// レイヤーの種類（M22 段 2・M25 段 4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditLayerKindDto {
    Pixel,
    Image,
    Adjustment,
    IsolatedGroup,
    PassThroughGroup,
    Text,
    Shape,
}

impl From<LayerKind> for EditLayerKindDto {
    fn from(k: LayerKind) -> Self {
        match k {
            LayerKind::Pixel => Self::Pixel,
            LayerKind::Image => Self::Image,
            LayerKind::Adjustment => Self::Adjustment,
            LayerKind::IsolatedGroup => Self::IsolatedGroup,
            LayerKind::PassThroughGroup => Self::PassThroughGroup,
            LayerKind::Text => Self::Text,
            LayerKind::Shape => Self::Shape,
        }
    }
}

/// レイヤーの合成モード（グループの `passThrough` ＋ `layer.blend` 全 20 種。M22 段 2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditLayerModeDto {
    PassThrough,
    Normal,
    Darken,
    Multiply,
    ColorBurn,
    LinearBurn,
    Lighten,
    Screen,
    ColorDodge,
    LinearDodge,
    Overlay,
    SoftLight,
    HardLight,
    Difference,
    Exclusion,
    Subtract,
    Divide,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl From<LayerMode> for EditLayerModeDto {
    fn from(m: LayerMode) -> Self {
        match m {
            LayerMode::PassThrough => Self::PassThrough,
            LayerMode::Blend(b) => match b {
                LayerBlendMode::Normal => Self::Normal,
                LayerBlendMode::Darken => Self::Darken,
                LayerBlendMode::Multiply => Self::Multiply,
                LayerBlendMode::ColorBurn => Self::ColorBurn,
                LayerBlendMode::LinearBurn => Self::LinearBurn,
                LayerBlendMode::Lighten => Self::Lighten,
                LayerBlendMode::Screen => Self::Screen,
                LayerBlendMode::ColorDodge => Self::ColorDodge,
                LayerBlendMode::LinearDodge => Self::LinearDodge,
                LayerBlendMode::Overlay => Self::Overlay,
                LayerBlendMode::SoftLight => Self::SoftLight,
                LayerBlendMode::HardLight => Self::HardLight,
                LayerBlendMode::Difference => Self::Difference,
                LayerBlendMode::Exclusion => Self::Exclusion,
                LayerBlendMode::Subtract => Self::Subtract,
                LayerBlendMode::Divide => Self::Divide,
                LayerBlendMode::Hue => Self::Hue,
                LayerBlendMode::Saturation => Self::Saturation,
                LayerBlendMode::Color => Self::Color,
                LayerBlendMode::Luminosity => Self::Luminosity,
            },
        }
    }
}

impl From<EditLayerModeDto> for LayerMode {
    fn from(m: EditLayerModeDto) -> Self {
        match m {
            EditLayerModeDto::PassThrough => Self::PassThrough,
            EditLayerModeDto::Normal => Self::Blend(LayerBlendMode::Normal),
            EditLayerModeDto::Darken => Self::Blend(LayerBlendMode::Darken),
            EditLayerModeDto::Multiply => Self::Blend(LayerBlendMode::Multiply),
            EditLayerModeDto::ColorBurn => Self::Blend(LayerBlendMode::ColorBurn),
            EditLayerModeDto::LinearBurn => Self::Blend(LayerBlendMode::LinearBurn),
            EditLayerModeDto::Lighten => Self::Blend(LayerBlendMode::Lighten),
            EditLayerModeDto::Screen => Self::Blend(LayerBlendMode::Screen),
            EditLayerModeDto::ColorDodge => Self::Blend(LayerBlendMode::ColorDodge),
            EditLayerModeDto::LinearDodge => Self::Blend(LayerBlendMode::LinearDodge),
            EditLayerModeDto::Overlay => Self::Blend(LayerBlendMode::Overlay),
            EditLayerModeDto::SoftLight => Self::Blend(LayerBlendMode::SoftLight),
            EditLayerModeDto::HardLight => Self::Blend(LayerBlendMode::HardLight),
            EditLayerModeDto::Difference => Self::Blend(LayerBlendMode::Difference),
            EditLayerModeDto::Exclusion => Self::Blend(LayerBlendMode::Exclusion),
            EditLayerModeDto::Subtract => Self::Blend(LayerBlendMode::Subtract),
            EditLayerModeDto::Divide => Self::Blend(LayerBlendMode::Divide),
            EditLayerModeDto::Hue => Self::Blend(LayerBlendMode::Hue),
            EditLayerModeDto::Saturation => Self::Blend(LayerBlendMode::Saturation),
            EditLayerModeDto::Color => Self::Blend(LayerBlendMode::Color),
            EditLayerModeDto::Luminosity => Self::Blend(LayerBlendMode::Luminosity),
        }
    }
}

/// 拡大縮小の補間指定（M22 段 2）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditLayerInterpolationDto {
    #[default]
    Auto,
    Smooth,
    Nearest,
}

impl From<LayerInterpolation> for EditLayerInterpolationDto {
    fn from(i: LayerInterpolation) -> Self {
        match i {
            LayerInterpolation::Auto => Self::Auto,
            LayerInterpolation::Smooth => Self::Smooth,
            LayerInterpolation::Nearest => Self::Nearest,
        }
    }
}

impl From<EditLayerInterpolationDto> for LayerInterpolation {
    fn from(i: EditLayerInterpolationDto) -> Self {
        match i {
            EditLayerInterpolationDto::Auto => Self::Auto,
            EditLayerInterpolationDto::Smooth => Self::Smooth,
            EditLayerInterpolationDto::Nearest => Self::Nearest,
        }
    }
}

/// レイヤー鎖の指定先（親背骨・グループ子鎖・クリッピング子鎖。M22 段 2）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditChainTargetDto {
    #[default]
    Root,
    Group {
        node: u32,
    },
    Clip {
        node: u32,
    },
}

impl From<ChainTarget> for EditChainTargetDto {
    fn from(t: ChainTarget) -> Self {
        match t {
            ChainTarget::Root => Self::Root,
            ChainTarget::Group(id) => Self::Group { node: id.0 },
            ChainTarget::Clip(id) => Self::Clip { node: id.0 },
        }
    }
}

impl From<EditChainTargetDto> for ChainTarget {
    fn from(t: EditChainTargetDto) -> Self {
        match t {
            EditChainTargetDto::Root => Self::Root,
            EditChainTargetDto::Group { node } => Self::Group(NodeId(node)),
            EditChainTargetDto::Clip { node } => Self::Clip(NodeId(node)),
        }
    }
}

/// 軸平行拡大縮小の指定（M22 段 2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditLayerResizeSpecDto {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub interpolation: EditLayerInterpolationDto,
}

impl From<EditLayerResizeSpecDto> for LayerResizeSpec {
    fn from(r: EditLayerResizeSpecDto) -> Self {
        Self {
            width: r.width,
            height: r.height,
            interpolation: r.interpolation.into(),
        }
    }
}

/// レイヤーマスク追加時の初期化方法（M22 段 2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditLayerMaskInitDto {
    RevealAll,
    HideAll,
    FromSelection,
}

impl From<EditLayerMaskInitDto> for LayerMaskInit {
    fn from(i: EditLayerMaskInitDto) -> Self {
        match i {
            EditLayerMaskInitDto::RevealAll => Self::RevealAll,
            EditLayerMaskInitDto::HideAll => Self::HideAll,
            EditLayerMaskInitDto::FromSelection => Self::FromSelection,
        }
    }
}

/// 選択範囲を塗る合成方法（`mask.fill` の `blend`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditMaskFillBlendDto {
    #[default]
    Over,
    Replace,
}

impl From<EditMaskFillBlendDto> for MaskFillBlend {
    fn from(b: EditMaskFillBlendDto) -> Self {
        match b {
            EditMaskFillBlendDto::Over => Self::Over,
            EditMaskFillBlendDto::Replace => Self::Replace,
        }
    }
}

/// 音声のハンドル（どれも表示している出力のフレーム）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum EditHandleDto {
    /// 切り詰めの枠 `[start, end)`。
    Trim { start: u64, end: u64 },
    /// フェードインの終わり。
    FadeIn { end: u64 },
    /// フェードアウトの始まり。
    FadeOut { start: u64 },
    /// ループの区間（null は消す）。
    Loop { range: Option<EditSpanDto> },
}

/// ハンドルの手の当て方（`preview` はドラッグの途中、`step`・`merge` は確定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditHandleModeDto {
    Preview,
    Step,
    Merge,
}

impl From<EditHandleDto> for Handle {
    fn from(h: EditHandleDto) -> Self {
        match h {
            EditHandleDto::Trim { start, end } => Self::Trim { start, end },
            EditHandleDto::FadeIn { end } => Self::FadeIn { end },
            EditHandleDto::FadeOut { start } => Self::FadeOut { start },
            EditHandleDto::Loop { range } => Self::Loop {
                range: range.map(|s| (s.start, s.end)),
            },
        }
    }
}

impl From<EditHandleModeDto> for HandleMode {
    fn from(m: EditHandleModeDto) -> Self {
        match m {
            EditHandleModeDto::Preview => Self::Preview,
            EditHandleModeDto::Step => Self::Commit(CommitMode::Step),
            EditHandleModeDto::Merge => Self::Commit(CommitMode::Merge),
        }
    }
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
        };
        Ok(step)
    }
}

/// 保存の向き。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditSaveModeDto {
    /// 上書き（アイテム ID を保ったまま版を足す）。
    Overwrite,
    /// 別名で保存（新しいアイテム。`stem` は元のファイル名の語幹、拡張子は出力の形式で決まる）。
    SaveAs { title: String, stem: String },
    /// 版 `to` に戻す（0 が元）。終わったら `status.needsReopen` が真になるので開き直す。
    Revert { to: i64 },
}

impl From<EditSaveModeDto> for SaveMode {
    fn from(m: EditSaveModeDto) -> Self {
        match m {
            EditSaveModeDto::Overwrite => Self::Overwrite,
            EditSaveModeDto::SaveAs { title, stem } => Self::SaveAs { title, stem },
            EditSaveModeDto::Revert { to } => Self::Revert { to },
        }
    }
}

// ===== 出力 =====

/// エディタの状態。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditStatusDto {
    /// 今の文書の番号（仮の値があればその番号）。タイルはこの番号で取る。
    pub rev: u64,
    /// 確定した頭の番号。
    pub head: u64,
    pub provisional: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    /// 確定した頭が保存したものと違う（閉じるときに確かめる）。
    pub dirty: bool,
    /// 動いている保存のジョブ（終わったら `edit_view` で状態を取り直す）。
    pub saving: Option<i64>,
    /// 版に戻したので開き直す。
    pub needs_reopen: bool,
}

impl From<Status> for EditStatusDto {
    fn from(s: Status) -> Self {
        Self {
            rev: s.rev,
            head: s.head,
            provisional: s.provisional,
            can_undo: s.can_undo,
            can_redo: s.can_redo,
            dirty: s.dirty,
            saving: s.saving,
            needs_reopen: s.needs_reopen,
        }
    }
}

/// 追記だけの配列の引数の数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct EditLogDto {
    pub field: String,
    pub count: u64,
}

/// ノードの要約。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct EditNodeDto {
    pub id: u32,
    pub op: String,
    pub v: u16,
    pub enabled: bool,
    /// 入力ポート列（M21 段 4。背骨単位・マスク付き操作の構造識別に使う）。
    pub inputs: Vec<PortRef>,
    /// 正規の形の引数（追記だけの配列は `[]`。要素の数は `log`）。
    #[specta(type = JsonValue)]
    pub params: serde_json::Value,
    pub log: Option<EditLogDto>,
    /// 描画に影響しないノードのメタ情報（M22 段 1）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub meta: Option<NodeMeta>,
}

impl From<NodeSummary> for EditNodeDto {
    fn from(n: NodeSummary) -> Self {
        Self {
            id: n.id.0,
            op: n.op,
            v: n.v,
            enabled: n.enabled,
            inputs: n.inputs,
            params: n.params,
            log: n.log.map(|l| EditLogDto {
                field: l.field,
                count: u64::try_from(l.count).unwrap_or(u64::MAX),
            }),
            meta: n.meta,
        }
    }
}

/// 文書の差分（前に返した文書から）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct EditDocDeltaDto {
    /// 差分の元の rev（null は全体：`nodes` にすべてのノード）。
    pub base: Option<u64>,
    /// 今のノードの並び。ここにないノードは消えた。
    pub order: Vec<u32>,
    /// 足した・変わったノード。
    pub nodes: Vec<EditNodeDto>,
    /// 出力（変わったときだけ）。
    pub outputs: Option<Vec<OutputSpec>>,
}

impl From<DocDelta> for EditDocDeltaDto {
    fn from(d: DocDelta) -> Self {
        Self {
            base: d.base,
            order: d.order.into_iter().map(|n| n.0).collect(),
            nodes: d.nodes.into_iter().map(Into::into).collect(),
            outputs: d.outputs,
        }
    }
}

/// フレームの矩形（段の座標）と表示時間。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditFrameDto {
    pub index: u32,
    pub x: i64,
    pub y: i64,
    pub w: u32,
    pub h: u32,
    pub duration_ms: Option<u32>,
}

impl From<FrameInfo> for EditFrameDto {
    fn from(f: FrameInfo) -> Self {
        Self {
            index: f.index,
            x: f.rect.x,
            y: f.rect.y,
            w: f.rect.w,
            h: f.rect.h,
            duration_ms: f.duration_ms,
        }
    }
}

/// フレームの変わったタイル（`[tx, ty]`。フレームの画像の座標）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct EditFrameTilesDto {
    pub frame: u32,
    pub tiles: Vec<[u32; 2]>,
}

/// 変わったタイル。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditChangedDto {
    /// すべて取り直す（最初の表示・段や形が変わった）。
    All,
    /// このタイルだけ取り直す（空なら何も変わっていない）。
    Tiles { frames: Vec<EditFrameTilesDto> },
}

impl From<ChangedTiles> for EditChangedDto {
    fn from(c: ChangedTiles) -> Self {
        match c {
            ChangedTiles::All => Self::All,
            ChangedTiles::Tiles(t) => Self::Tiles {
                frames: t
                    .into_iter()
                    .map(|(frame, tiles)| EditFrameTilesDto { frame, tiles })
                    .collect(),
            },
        }
    }
}

/// 表示した結果：種類ごとの和（`type` で分ける）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditViewDto {
    Image(Box<EditImageViewDto>),
    /// 音声（箱に入れる：画像の結果より大きい）。
    Audio(Box<EditAudioViewDto>),
}

impl From<ViewInfo> for EditViewDto {
    fn from(v: ViewInfo) -> Self {
        match v {
            ViewInfo::Image(v) => Self::Image(Box::new((*v).into())),
            ViewInfo::Audio(v) => Self::Audio(Box::new((*v).into())),
        }
    }
}

/// 出力のフレームの区間の変わり。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditSpansChangeDto {
    /// すべて取り直す（最初の表示・形が変わった）。
    All,
    /// この区間だけ取り直す（空なら何も変わっていない）。
    Spans { spans: Vec<EditSpanDto> },
}

impl From<ChangedSpans> for EditSpansChangeDto {
    fn from(c: ChangedSpans) -> Self {
        match c {
            ChangedSpans::All => Self::All,
            ChangedSpans::Spans(s) => Self::Spans {
                spans: s.into_iter().map(span).collect(),
            },
        }
    }
}

fn span((start, end): (u64, u64)) -> EditSpanDto {
    EditSpanDto { start, end }
}

/// 波形の段の状態（`/edit/{session}/{rev}/peaks/{bin}/{tile}` の `{rev}` は、この `rev`＝段の世代）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditPeaksInfoDto {
    /// 公開した今の段の世代（`/edit/{s}/{rev}/peaks/…` に使う番号。なければ null）。文書の rev とは別の数で、セッションの
    /// 中で公開のたびに増え、同じ番号のタイルの中身は変わらない（immutable）。直している途中（`pending`）は、前の文書の段か、
    /// 開いたときの仮の段（ライブラリの解析の段）のことがある。
    pub rev: Option<u64>,
    /// その段のレート・チャンネル数・長さ。
    pub rate: u32,
    pub channels: u16,
    pub frames: u64,
    /// その段が持つ段のビンのフレーム数（細かい順。ライブラリの粗い段だけを仮に出しているときはその段だけ）。
    pub bins: Vec<u32>,
    /// タイル 1 枚のビンの数（1,024）。
    pub tile_bins: u32,
    /// 前に返した世代の段から変わった区間（この区間に掛かるタイルを取り直す）。
    pub changed: EditSpansChangeDto,
    /// 直している途中（古い段・仮の段を出している。手が止まったら `work: true` で頼み直す）。
    pub pending: bool,
}

impl From<PeaksInfo> for EditPeaksInfoDto {
    fn from(p: PeaksInfo) -> Self {
        Self {
            rev: p.rev,
            rate: p.rate,
            channels: p.channels,
            frames: p.frames,
            bins: p.bins,
            tile_bins: p.tile_bins,
            changed: p.changed.into(),
            pending: p.pending,
        }
    }
}

/// 元への写しの 1 区分（出力の `[outStart, outEnd)` は元の `inStart + round((out − outStart) × inRate / outRate)`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSourcePieceDto {
    pub out_start: u64,
    pub out_end: u64,
    pub in_start: u64,
    pub in_rate: u32,
    pub out_rate: u32,
}

impl From<SourcePiece> for EditSourcePieceDto {
    fn from(p: SourcePiece) -> Self {
        Self {
            out_start: p.out_start,
            out_end: p.out_end,
            in_start: p.in_start,
            in_rate: p.in_rate,
            out_rate: p.out_rate,
        }
    }
}

/// ノードの引数の位置を出力のフレームに写したもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum EditAudioMarksDto {
    /// 切り詰めの枠（このノードを外して入力を出しているときの位置）。
    Trim { start: u64, end: u64 },
    /// フェード。`inEnd`・`outStart` は三角の位置（フェードインの終わり・フェードアウトの始まり）。`inStart`・`outEnd` は
    /// 曲線を引く見かけの始まり・終わり（フェードの区間の写しを延ばした位置。符号つきで、下流で頭・終わりを切られていれば
    /// 出力の範囲の外）。どれも長さ 0・写せなければ null（`inStart`・`outEnd` が null なら曲線を描かない）。
    Fade {
        in_start: Option<i64>,
        in_end: Option<u64>,
        out_start: Option<u64>,
        out_end: Option<i64>,
    },
    /// ループの区間。
    Loop { start: u64, end: u64 },
}

impl From<Marks> for EditAudioMarksDto {
    fn from(m: Marks) -> Self {
        match m {
            Marks::Trim { start, end } => Self::Trim { start, end },
            Marks::Fade {
                in_start,
                in_end,
                out_start,
                out_end,
            } => Self::Fade {
                in_start,
                in_end,
                out_start,
                out_end,
            },
            Marks::Loop { start, end } => Self::Loop { start, end },
        }
    }
}

/// 出力につながるノード 1 つ（入力 → 出力の順）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditAudioNodeDto {
    pub id: u32,
    pub op: String,
    pub enabled: bool,
    /// 入力 0 のレートと長さ（引数の欄で時間と標本を変換する）・チャンネルの数（イコライザの曲線・チャンネルの選び方。M17 段 5）。
    pub in_rate: u32,
    pub in_frames: u64,
    pub in_channels: u16,
    /// ハンドルの位置（写せない・印のない操作は null）。
    pub marks: Option<EditAudioMarksDto>,
}

impl From<AudioNodeView> for EditAudioNodeDto {
    fn from(n: AudioNodeView) -> Self {
        Self {
            id: n.id.0,
            op: n.op,
            enabled: n.enabled,
            in_rate: n.in_rate,
            in_frames: n.in_frames,
            in_channels: n.in_channels,
            marks: n.marks.map(Into::into),
        }
    }
}

/// ラウドネスの値（`AssetAudioFactsDto` の同じ名前の欄と同じ意味。計れない値は null）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditLoudnessDto {
    /// 積分ラウドネス（LUFS）。
    pub loudness: Option<f64>,
    /// 積分を計れなかった理由（`tooShort`・`silent`・`belowGate`・`lowRate`・`nonFinite`）。
    pub loudness_reason: Option<String>,
    /// ラウドネスレンジ（LU）。
    pub loudness_range: Option<f64>,
    /// トゥルーピーク（dBTP）。
    pub true_peak: Option<f64>,
    /// サンプルピーク（dBFS）。
    pub sample_peak: Option<f64>,
}

impl From<LoudnessValues> for EditLoudnessDto {
    fn from(v: LoudnessValues) -> Self {
        Self {
            loudness: v.loudness,
            loudness_reason: v.loudness_reason,
            loudness_range: v.loudness_range,
            true_peak: v.true_peak,
            sample_peak: v.sample_peak,
        }
    }
}

/// ラウドネスの状態（`samplesId` は計った出力の指紋。今の表示の `samplesId` と違えば古い）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum EditLoudnessStateDto {
    /// まだ計っていない（`edit_measure` で頼む）。
    Idle,
    /// 計っている（裏の仕事で進む）。
    Measuring {
        samples_id: String,
        progress: f64,
    },
    Ready {
        samples_id: String,
        loudness: EditLoudnessDto,
    },
    Failed {
        samples_id: String,
        message: String,
    },
}

impl From<LoudnessState> for EditLoudnessStateDto {
    fn from(s: LoudnessState) -> Self {
        match s {
            LoudnessState::Idle => Self::Idle,
            LoudnessState::Measuring {
                samples_id,
                progress,
            } => Self::Measuring {
                samples_id,
                progress,
            },
            LoudnessState::Ready { samples_id, values } => Self::Ready {
                samples_id,
                loudness: values.into(),
            },
            LoudnessState::Failed {
                samples_id,
                message,
            } => Self::Failed {
                samples_id,
                message,
            },
        }
    }
}

/// マーカー（出力のフレームの位置と名前）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct EditMarkerDto {
    pub pos: u64,
    pub name: String,
}

/// 音声の表示した結果（`/edit/{session}/{rev}/pcm/{a}-{b}` で、`valid` の区間の PCM を取る）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditAudioViewDto {
    pub rev: u64,
    /// 今の出力のレート・チャンネル数・長さ（フレーム）。
    pub rate: u32,
    pub channels: u16,
    pub frames: u64,
    /// 今の出力のループ点（終わりは含まない）。
    #[serde(rename = "loop")]
    pub loop_range: Option<EditSpanDto>,
    pub markers: Vec<EditMarkerDto>,
    /// 出力の指紋（量子化を含む）の先頭 8 バイトの 16 進。PCM の kura チャンクのデコーダ `kura-edit/1:{samplesId}`。
    pub samples_id: String,
    /// 前回の表示から変わった区間（出力のフレーム。この区間の PCM・波形を捨てる）。
    pub changed: EditSpansChangeDto,
    pub meta_changed: bool,
    /// 公開した表示の値の有効な区間（PCM を取れる所）。
    pub valid: Vec<EditSpanDto>,
    /// 波形の段の状態。
    pub peaks: EditPeaksInfoDto,
    /// 出力のフレームを元のフレームへ写す区分（写せなければ null：聞き比べを出さない）。
    pub source_map: Option<Vec<EditSourcePieceDto>>,
    /// 出力につながるノード。
    pub nodes: Vec<EditAudioNodeDto>,
    /// ラウドネスの状態（覚えているもの。`edit_measure` で頼む）。
    pub loudness: EditLoudnessStateDto,
    /// 裏の仕事が残っている（手が止まったら `work: true` で頼み直す）。
    pub work: bool,
    /// この `work: true` の頼みでは、誤り・予算の断りのために裏の仕事が 1 チャンクも進まなかった（中止は含めない）。連鎖をやめて
    /// 待ってから頼み直す。
    pub work_stalled: bool,
    pub warnings: Vec<Issue>,
    pub drawn_nodes: u64,
    /// 描くのにかかった時間（ミリ秒）。
    pub ms: f64,
    /// 流し解きの進み（0〜1。M17 段 3）。null でなければ、頭の文書の流し解きを裏で進めていて、この表示（`rev`）は最後に
    /// 公開した rev の計画で描いた頭より古いもの。フロントは古い表示として当て（手元の値・枠を戻さない）、`work: true` を
    /// 頼み続ける（ドラッグ中も手が止まったら）。解き終えると新しい rev の表示になる。
    pub solving: Option<f64>,
    /// 頼んだスペクトルのポートの状態（M17 段 4。`/edit/{session}/spec/{key}/{channel}/0/{chunk}` でタイルを取る）。
    pub spec: Vec<EditSpecPortDto>,
    /// スペクトログラムの状態（M17 段 8。頼みがない・ポートを解けなければ null で、フロントは出力に戻す。
    /// `/edit/{session}/spec/{key}/{channel}/{level}/{tile}` でタイルを取る）。
    pub spectro: Option<EditSpectroDto>,
    /// 圧縮量の段の状態（M18 段 5。頼みがない・系列を出さないノード・流し解きの間（握る計画にノードがない）は null。
    /// `/edit/{session}/dyn/{key}/{bin}/{tile}` でタイルを取る）。
    pub dynamics: Option<EditDynamicsDto>,
    /// 最後に頼んだスペクトルの区間の平均（向きごとに 1 つ）の状態（値は載せない。`ready` になったら `edit_spec_average` を
    /// 頼み直すと覚えた値が返る。`idle` は出力が変わって予約を捨てたので、頼み直す）。
    pub spec_average: Vec<EditSpecAverageStatusDto>,
    /// 鳴らす音の指紋（M17 段 6）。試聴の重ねがなければ `samplesId`。違えば、再生は
    /// `/edit/{session}/audition/{auditionId}/pcm/{a}-{b}`（デコーダ `kura-edit/1:{auditionId}`）を `audition.valid` の区間で取る。
    pub audition_id: String,
    /// 試聴の情報（頼みに試聴があるときだけ）。
    pub audition: Option<EditAuditionDto>,
    /// 元のラウドネス（M17 段 6。`edit_measure` の `input` で頼む）。
    pub input_loudness: EditLoudnessStateDto,
}

/// スペクトルの区間の平均の頼み（M17 段 4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditSpecAverageRequestDto {
    /// ノード（null は文書の出力で、向きは `output`。ノードは出力の時間の写しの連鎖にあるものだけ）。
    pub node: Option<u32>,
    pub side: EditSpecSideDto,
    pub channel: EditSpecChannelDto,
    /// 出力のフレームの区間（中心がこの中に入るフレームを数える）。
    pub start: u64,
    pub end: u64,
}

impl From<EditSpecAverageRequestDto>
    for kura_core::edit::editor::audio::spec_average::SpecAverageRequest
{
    fn from(r: EditSpecAverageRequestDto) -> Self {
        Self {
            node: r.node.map(NodeId),
            side: r.side.into(),
            channel: r.channel.into(),
            start: r.start,
            end: r.end,
        }
    }
}

impl From<kura_core::edit::editor::audio::spec_average::SpecAverageRequest>
    for EditSpecAverageRequestDto
{
    fn from(r: kura_core::edit::editor::audio::spec_average::SpecAverageRequest) -> Self {
        Self {
            node: r.node.map(|n| n.0),
            side: r.side.into(),
            channel: r.channel.into(),
            start: r.start,
            end: r.end,
        }
    }
}

/// スペクトルの区間の平均の状態（M17 段 4）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditSpecAverageDto {
    /// 予約した（裏の仕事で求める。フロントは `work: true` を頼み続ける）。
    Measuring {
        progress: f64,
    },
    /// 帯ごとの平均（パワーの領域）と最大（dB。−120 で止める）。`frames` が 0 なら空。
    Ready {
        frames: u64,
        mean: Vec<f32>,
        max: Vec<f32>,
    },
    Failed {
        message: String,
    },
}

impl From<kura_core::edit::editor::audio::spec_average::SpecAverageState> for EditSpecAverageDto {
    fn from(s: kura_core::edit::editor::audio::spec_average::SpecAverageState) -> Self {
        use kura_core::edit::editor::audio::spec_average::SpecAverageState;
        match s {
            SpecAverageState::Measuring { progress } => Self::Measuring { progress },
            SpecAverageState::Ready(v) => Self::Ready {
                frames: v.frames,
                mean: v.mean,
                max: v.max,
            },
            SpecAverageState::Failed { message } => Self::Failed { message },
        }
    }
}

/// 表示の情報に載せるスペクトルの区間の平均の状態（値は載せない）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditSpecAveragePhaseDto {
    Idle,
    Measuring { progress: f64 },
    Ready,
    Failed { message: String },
}

/// 最後に頼んだ区間の状態。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSpecAverageStatusDto {
    pub request: EditSpecAverageRequestDto,
    /// 求めているポートの鍵（スペクトルのポートの `key` と同じ）。
    pub key: String,
    pub phase: EditSpecAveragePhaseDto,
}

impl From<kura_core::edit::editor::audio::spec_average::SpecAverageStatus>
    for EditSpecAverageStatusDto
{
    fn from(s: kura_core::edit::editor::audio::spec_average::SpecAverageStatus) -> Self {
        use kura_core::edit::editor::audio::spec_average::SpecAveragePhase;
        Self {
            request: s.request.into(),
            key: s.key,
            phase: match s.phase {
                SpecAveragePhase::Idle => EditSpecAveragePhaseDto::Idle,
                SpecAveragePhase::Measuring { progress } => {
                    EditSpecAveragePhaseDto::Measuring { progress }
                }
                SpecAveragePhase::Ready => EditSpecAveragePhaseDto::Ready,
                SpecAveragePhase::Failed { message } => EditSpecAveragePhaseDto::Failed { message },
            },
        }
    }
}

/// スペクトルのポート 1 つの状態（M17 段 4）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSpecPortDto {
    pub node: Option<u32>,
    pub side: EditSpecSideDto,
    pub channel: EditSpecChannelDto,
    /// ポートの鍵（32 字の 16 進。URL に入れる）。
    pub key: String,
    /// ポートのレート・長さ（フレーム）。
    pub rate: u32,
    pub frames: u64,
    /// 式 `kura-spec/1` の窓の大きさ・hop・帯の数。
    pub n: u32,
    pub hop: u32,
    pub bands: u32,
    /// 出力のフレーム → ポートのフレームの写しの区分（`in` がポート）。
    pub map: Vec<EditSourcePieceDto>,
    /// 1 回の頼みで受け付けるチャンクの数（置き場に収まる数。超えた分は頼みの順で切り、`ready`・`pending` に入らない）。
    pub max_chunks: u64,
    /// 置き場にあるチャンクの番号の区間（半開）。
    pub ready: Vec<EditSpanDto>,
    /// まだ作っていないチャンクがある（フロントは `work: true` を頼む）。
    pub pending: bool,
}

impl From<kura_core::edit::editor::audio::spec::SpecPortInfo> for EditSpecPortDto {
    fn from(p: kura_core::edit::editor::audio::spec::SpecPortInfo) -> Self {
        Self {
            node: p.node.map(|n| n.0),
            side: p.side.into(),
            channel: p.channel.into(),
            key: p.key,
            rate: p.rate,
            frames: p.frames,
            n: p.n,
            hop: p.hop,
            bands: p.bands,
            map: p.map.into_iter().map(Into::into).collect(),
            max_chunks: p.max_chunks,
            ready: p.ready.into_iter().map(span).collect(),
            pending: p.pending,
        }
    }
}

/// スペクトログラムの状態（M17 段 8）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSpectroDto {
    pub node: Option<u32>,
    pub side: EditSpecSideDto,
    /// ポートのチャンネルの数。
    pub port_channels: u16,
    /// 作るチャンネル（分けるなら各チャンネルの番号）。選べないチャンネルを頼むと空で、何も作らない（フロントが選び直す）。
    pub channels: Vec<EditSpecChannelDto>,
    /// ポートの鍵（32 字の 16 進。URL に入れる）。
    pub key: String,
    /// ポートのレート・長さ（フレーム）。
    pub rate: u32,
    pub frames: u64,
    /// 式 `kura-spec/1` の窓の大きさ・hop・帯の数。
    pub n: u32,
    pub hop: u32,
    pub bands: u32,
    /// 出力のフレーム → ポートのフレームの写しの区分（`in` がポート）。
    pub map: Vec<EditSourcePieceDto>,
    /// 選んだ時間の縮小の段と、その 1 列の STFT のフレームの数 f（段のタイル 1 枚は f チャンク）。
    pub level: u8,
    pub per_column: u64,
    /// 置き場にある段のタイルの番号の区間（半開。どのチャンネルもそろったもの）。
    pub ready: Vec<EditSpanDto>,
    /// まだ作っていないタイルがある（フロントは `work: true` を頼む）。
    pub pending: bool,
    /// 頼んだチャンクの数と、そのうちそろっている数（「作っています… n%」）。
    pub wanted: u64,
    pub built: u64,
}

impl From<kura_core::edit::editor::audio::spectro::SpectroInfo> for EditSpectroDto {
    fn from(p: kura_core::edit::editor::audio::spectro::SpectroInfo) -> Self {
        Self {
            node: p.node.map(|n| n.0),
            side: p.side.into(),
            port_channels: p.port_channels,
            channels: p.channels.into_iter().map(Into::into).collect(),
            key: p.key,
            rate: p.rate,
            frames: p.frames,
            n: p.n,
            hop: p.hop,
            bands: p.bands,
            map: p.map.into_iter().map(Into::into).collect(),
            level: p.level,
            per_column: p.per_column,
            ready: p.ready.into_iter().map(span).collect(),
            pending: p.pending,
            wanted: p.wanted,
            built: p.built,
        }
    }
}

/// 表示だけの系列の信号（M18 段 5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditSeriesSignalDto {
    Channel { index: u16 },
    Mid,
    Side,
}

/// 表示だけの系列 1 本が表すもの（M18 段 5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSeriesSlotDto {
    /// 引数のバンドの番号（0 から。ダイナミック EQ の動くバンド。ダイナミクスは null）。
    pub band: Option<u16>,
    pub signal: EditSeriesSignalDto,
    /// この信号に掛かるか（掛からない枠の値はいつも 0）。
    pub active: bool,
}

impl From<kura_engine::op::SeriesSlot> for EditSeriesSlotDto {
    fn from(s: kura_engine::op::SeriesSlot) -> Self {
        use kura_engine::op::SeriesSignal;
        Self {
            band: s.band,
            signal: match s.signal {
                SeriesSignal::Channel(index) => EditSeriesSignalDto::Channel { index },
                SeriesSignal::Mid => EditSeriesSignalDto::Mid,
                SeriesSignal::Side => EditSeriesSignalDto::Side,
            },
            active: s.active,
        }
    }
}

/// 圧縮量の段の状態（M18 段 5）。タイル（`kdy1`）の 1 列は、系列ごとの［最も低い値, 最も高い値］（0.01 dB）と、入力・出力の
/// チャンネルの最大の |標本| の dBFS（0.01 dB。無音は −32768）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditDynamicsDto {
    pub node: u32,
    /// ノードの出力のポートの鍵（32 字の 16 進。URL に入れる）。
    pub key: String,
    /// ノードの出力のレート・長さ（フレーム）。
    pub rate: u32,
    pub frames: u64,
    /// ノードの入力・出力のチャンネルの数。
    pub in_channels: u16,
    pub out_channels: u16,
    /// 系列の並び（系列 i が表すもの）。
    pub layout: Vec<EditSeriesSlotDto>,
    /// 出力のフレーム → ノードの出力のフレームの写しの区分（`in` がノードの出力）。
    pub map: Vec<EditSourcePieceDto>,
    /// 見えている区間のために選んだ段のビン（フレーム）。
    pub bin: u32,
    /// 置き場にある、選んだ段のタイルの番号の区間（半開）。
    pub ready: Vec<EditSpanDto>,
    /// 置き場にある、ビン 256 のタイルの番号の区間（メーター。作り始める所とその次を作る）。
    pub fine: Vec<EditSpanDto>,
    /// まだ作っていないタイルがある（曲の全体の粗い段を含む。フロントは `work: true` を頼む）。
    pub pending: bool,
    /// 曲の全体のうち作ったチャンクの、系列の最も低い値・最も高い値（0.01 dB）。作っていなければ null。
    pub extent: Option<EditDbRangeDto>,
    /// 曲の全体を作った（`extent` が全体のもの）。
    pub complete: bool,
}

/// 0.01 dB の範囲（M18 段 5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditDbRangeDto {
    pub low: i16,
    pub high: i16,
}

impl From<kura_core::edit::editor::audio::dynamics::DynamicsInfo> for EditDynamicsDto {
    fn from(d: kura_core::edit::editor::audio::dynamics::DynamicsInfo) -> Self {
        Self {
            node: d.node.0,
            key: d.key,
            rate: d.rate,
            frames: d.frames,
            in_channels: d.in_channels,
            out_channels: d.out_channels,
            layout: d.layout.into_iter().map(Into::into).collect(),
            map: d.map.into_iter().map(Into::into).collect(),
            bin: d.bin,
            ready: d.ready.into_iter().map(span).collect(),
            fine: d.fine.into_iter().map(span).collect(),
            pending: d.pending,
            extent: d.extent.map(|(low, high)| EditDbRangeDto { low, high }),
            complete: d.complete,
        }
    }
}

impl From<AudioViewInfo> for EditAudioViewDto {
    fn from(v: AudioViewInfo) -> Self {
        Self {
            rev: v.rev,
            rate: v.rate,
            channels: v.channels,
            frames: v.frames,
            loop_range: v.loop_range.map(span),
            markers: v
                .markers
                .into_iter()
                .map(|(pos, name)| EditMarkerDto { pos, name })
                .collect(),
            samples_id: v.samples_id,
            changed: v.changed.into(),
            meta_changed: v.meta_changed,
            valid: v.valid.into_iter().map(span).collect(),
            peaks: v.peaks.into(),
            source_map: v
                .source_map
                .map(|m| m.into_iter().map(Into::into).collect()),
            nodes: v.nodes.into_iter().map(Into::into).collect(),
            loudness: v.loudness.into(),
            work: v.work,
            work_stalled: v.work_stalled,
            warnings: v.warnings,
            drawn_nodes: v.drawn_nodes,
            ms: v.ms,
            solving: v.solving,
            spec: v.spec.into_iter().map(Into::into).collect(),
            spectro: v.spectro.map(Into::into),
            dynamics: v.dynamics.map(Into::into),
            spec_average: v.spec_average.into_iter().map(Into::into).collect(),
            audition_id: v.audition_id,
            audition: v.audition.map(Into::into),
            input_loudness: v.input_loudness.into(),
        }
    }
}

/// 画面へ出す色空間（CanvasRenderingContext2D の `colorSpace` にそのまま渡す）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "kebab-case")]
pub enum EditColorSpaceDto {
    Srgb,
    DisplayP3,
}

impl From<DisplayColorSpace> for EditColorSpaceDto {
    fn from(c: DisplayColorSpace) -> Self {
        match c {
            DisplayColorSpace::Srgb => Self::Srgb,
            DisplayColorSpace::DisplayP3 => Self::DisplayP3,
        }
    }
}

/// 表示を sRGB で代替している非対応 ICC プロファイルの情報。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditUnmanagedColorProfileDto {
    pub name: Option<String>,
}

impl From<UnmanagedColorProfile> for EditUnmanagedColorProfileDto {
    fn from(p: UnmanagedColorProfile) -> Self {
        Self { name: p.name }
    }
}

/// 画像ドキュメントの各ノードの形式遷移・座標逆写像可否（M19 段 7・M24 段 5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditImageNodeInfoDto {
    pub id: u32,
    pub in_format: Option<String>,
    pub out_format: Option<String>,
    pub mappable_from_output: bool,
    /// 入力 0 の等倍幅（確定時。平坦背骨末尾の自由変形／ワープ再編集 0px 基準復元用）。
    #[specta(optional)]
    pub in_width: Option<u64>,
    /// 入力 0 の等倍高さ（確定時）。
    #[specta(optional)]
    pub in_height: Option<u64>,
}

impl From<ImageNodeInfo> for EditImageNodeInfoDto {
    fn from(n: ImageNodeInfo) -> Self {
        Self {
            id: n.id.0,
            in_format: n.in_format,
            out_format: n.out_format,
            mappable_from_output: n.mappable_from_output,
            in_width: n.in_width,
            in_height: n.in_height,
        }
    }
}

/// 比較表示の対象（`edit_compare_view` 用。M19 段 7）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditImageCompareDto {
    /// 文書の入力 0（元）。
    Original,
    /// 指定ノードの入力 0（選んだ操作の直前）。
    NodeInput { node: u32 },
}

impl From<EditImageCompareDto> for ImageCompare {
    fn from(c: EditImageCompareDto) -> Self {
        match c {
            EditImageCompareDto::Original => Self::Original,
            EditImageCompareDto::NodeInput { node } => Self::NodeInput(NodeId(node)),
        }
    }
}

/// 比較対象座標 → 通常出力座標の軸平行アフィン対応（`x_out = scaleX * x_cmp + offsetX`）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditCompareMappingDto {
    pub scale_x: f64,
    pub scale_y: f64,
    pub offset_x: f64,
    pub offset_y: f64,
}

impl From<ImageCompareMapping> for EditCompareMappingDto {
    fn from(m: ImageCompareMapping) -> Self {
        Self {
            scale_x: m.scale_x,
            scale_y: m.scale_y,
            offset_x: m.offset_x,
            offset_y: m.offset_y,
        }
    }
}

/// 比較表示した結果（`/edit/{session}/compare/{key}/{level}/{frame}/{tx}/{ty}` でタイルを取る）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditImageCompareViewDto {
    pub key: String,
    pub rev: u64,
    pub level: u8,
    pub fallback: Option<String>,
    pub full_width: u64,
    pub full_height: u64,
    pub width: u64,
    pub height: u64,
    pub frames: Vec<EditFrameDto>,
    pub format: Option<String>,
    pub color_space: EditColorSpaceDto,
    pub tile: u32,
    pub changed: EditChangedDto,
    pub mapping: Option<EditCompareMappingDto>,
    pub ms: f64,
}

impl From<ImageCompareView> for EditImageCompareViewDto {
    fn from(v: ImageCompareView) -> Self {
        Self {
            key: v.key,
            rev: v.rev,
            level: v.level,
            fallback: v.fallback,
            full_width: v.full.0,
            full_height: v.full.1,
            width: v.canvas.0,
            height: v.canvas.1,
            frames: v.frames.into_iter().map(Into::into).collect(),
            format: v.format,
            color_space: v.color_space.into(),
            tile: v.tile,
            changed: v.changed.into(),
            mapping: v.mapping.map(Into::into),
            ms: v.ms,
        }
    }
}

/// 独立 IPC `edit_compare_view` の結果（M19 段 7）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditCompareViewResultDto {
    Shown { view: Box<EditImageCompareViewDto> },
    Superseded,
    Failed { problem: EditProblemDto },
}

impl From<CompareViewOutcome> for EditCompareViewResultDto {
    fn from(o: CompareViewOutcome) -> Self {
        match o {
            CompareViewOutcome::Shown(v) => Self::Shown {
                view: Box::new((*v).into()),
            },
            CompareViewOutcome::Superseded => Self::Superseded,
            CompareViewOutcome::Failed(p) => Self::Failed { problem: p.into() },
        }
    }
}

/// レイヤー 1 行の要約（`EditLayerTreeDto.layers`。M22 段 2）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditLayerSummaryDto {
    pub id: u32,
    pub kind: EditLayerKindDto,
    pub parent: Option<u32>,
    pub chain: EditChainTargetDto,
    pub index_in_chain: u32,
    pub clipped: bool,
    pub clipped_base: bool,
    pub depth: u8,
    pub name: Option<String>,
    pub locked: bool,
    pub visible: bool,
    pub mode: EditLayerModeDto,
    pub opacity: f64,
    pub offset: EditPointDto,
    pub width: Option<u64>,
    pub height: Option<u64>,
    /// 枝出力ポートの画素形式名（`rgba8`・`rgb8`・`gray8`・`indexed8` 等。M23 段 5）。
    pub format: Option<String>,
    pub op_node: Option<u32>,
    pub op_name: Option<String>,
    pub mask_node: Option<u32>,
    pub has_mask: bool,
    pub resize_node: Option<u32>,
    pub interpolation: Option<EditLayerInterpolationDto>,
    /// 枝末尾の有効・排他 `image.transform` ノード ID（M24 段 4）。
    pub transform_node: Option<u32>,
    /// 枝末尾の有効・排他 `image.warp` ノード ID（M24 段 4）。
    pub warp_node: Option<u32>,
    /// 枝末尾の有効・排他 `image.liquify` ノード ID（M24 段 4）。
    pub liquify_node: Option<u32>,
    /// `transform_node` / `warp_node` 入力 0 の等倍幅（非破壊再編集の 0px 基準復元用。M24 段 5）。
    #[specta(optional)]
    pub transform_base_width: Option<u64>,
    /// `transform_node` / `warp_node` 入力 0 の等倍高さ（非破壊再編集の 0px 基準復元用。M24 段 5）。
    #[specta(optional)]
    pub transform_base_height: Option<u64>,
    pub paint_node: Option<u32>,
    pub fixed_input: Option<u16>,
    pub standalone: bool,
    /// 文字レイヤーの `text.render` ノード ID（M25 段 4）。
    #[specta(optional)]
    pub text_node: Option<u32>,
    /// 図形レイヤーの `shape.render` ノード ID（M25 段 4）。
    #[specta(optional)]
    pub shape_node: Option<u32>,
    /// 枝末尾の排他 `layer.effects` ノード ID（有効・無効とも吸収。M25 段 4）。
    #[specta(optional)]
    pub effects_node: Option<u32>,
    /// `effects_node` が存在し有効かつ 1 つ以上の実効効果を持つか（`fx` バッジ用。M25 段 4）。
    #[specta(optional)]
    pub effects_enabled: bool,
    /// `effects_node` 有効時の実拡張量 `[left, top, right, bottom]`（無効・不在時は `null`。M25 段 4）。
    #[specta(optional)]
    pub effects_pad: Option<[u32; 4]>,
    /// 文字レイヤーのアンカー基準原点 `[originX, originY]`（M25 段 4）。
    #[specta(optional)]
    pub text_origin: Option<[i64; 2]>,
    /// 文字レイヤーが参照する固定フォント群 `[主フォント, 補助1..=7]` の BLAKE3 16 進ハッシュ列（M25 段 5）。
    #[specta(optional)]
    pub text_font_hashes: Option<Vec<String>>,
    /// 図形レイヤーの切り出し原点 `[originX, originY]`（M25 段 4）。
    #[specta(optional)]
    pub shape_origin: Option<[i64; 2]>,
    /// 枝に 1 つ以上の有効な下流変形が付いているか（M25 段 4）。
    #[specta(optional)]
    pub has_downstream_transform: bool,
    /// 単一 ML 根を持つ `edit_ml_assets` 由来マスクの生成器識別子（例 `"vision.foreground/1"`・`"vision.person/1"`。M26 段 3）。
    #[specta(optional)]
    pub ml_mask_generator: Option<String>,
    /// 単一 ML 根の由来 `input_key` と現入力が食い違っているか（M26 段 3）。
    #[specta(optional)]
    pub ml_mask_stale: bool,
}

impl From<LayerSummary> for EditLayerSummaryDto {
    fn from(l: LayerSummary) -> Self {
        Self {
            id: l.id.0,
            kind: l.kind.into(),
            parent: l.parent.map(|n| n.0),
            chain: l.chain.into(),
            index_in_chain: u32::try_from(l.index_in_chain).unwrap_or(u32::MAX),
            clipped: l.clipped,
            clipped_base: l.clipped_base,
            depth: l.depth,
            name: l.name,
            locked: l.locked,
            visible: l.visible,
            mode: l.mode.into(),
            opacity: l.opacity,
            offset: EditPointDto {
                x: l.offset.x,
                y: l.offset.y,
            },
            width: l.width,
            height: l.height,
            format: l.format,
            op_node: l.op_node.map(|n| n.0),
            op_name: l.op_name,
            mask_node: l.mask_node.map(|n| n.0),
            has_mask: l.has_mask,
            resize_node: l.resize_node.map(|n| n.0),
            interpolation: l.interpolation.map(Into::into),
            transform_node: l.transform_node.map(|n| n.0),
            warp_node: l.warp_node.map(|n| n.0),
            liquify_node: l.liquify_node.map(|n| n.0),
            transform_base_width: l.transform_base_width,
            transform_base_height: l.transform_base_height,
            paint_node: l.paint_node.map(|n| n.0),
            fixed_input: l.fixed_input.map(|i| i.0),
            standalone: l.standalone,
            text_node: l.text_node.map(|n| n.0),
            shape_node: l.shape_node.map(|n| n.0),
            effects_node: l.effects_node.map(|n| n.0),
            effects_enabled: l.effects_enabled,
            effects_pad: l.effects_pad,
            text_origin: l.text_origin,
            text_font_hashes: l.text_font_hashes,
            shape_origin: l.shape_origin,
            has_downstream_transform: l.has_downstream_transform,
            ml_mask_generator: l.ml_mask_generator,
            ml_mask_stale: l.ml_mask_stale,
        }
    }
}

/// 画像文書のレイヤー階層ツリー（`EditImageViewDto.layers`。M22 段 2・M23 段 4・M24 段 4）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditLayerTreeDto {
    pub root_input: PortRef,
    /// 背景（`root_input`）直後に接続された非破壊描画・修正ノード ID（存在しなければ `null`）。
    pub root_paint_node: Option<u32>,
    /// 背景プリアンブル末尾の有効な `image.transform`（`canvas: keep`）ノード ID（M24 段 4）。
    pub root_transform_node: Option<u32>,
    /// 背景プリアンブル末尾の有効な `image.warp`（`canvas: keep`）ノード ID（M24 段 4）。
    pub root_warp_node: Option<u32>,
    /// 背景プリアンブル末尾の `image.liquify` ノード ID（M24 段 4）。
    pub root_liquify_node: Option<u32>,
    /// 背景（`root_input`）がアルファチャンネルを持つか（不透明背景で消しゴム警告を出す判定用）。
    pub root_has_alpha: bool,
    /// 背景（`root_input`）の画素形式名（`rgba8`・`rgb8`・`gray8`・`indexed8` 等。M23 段 5）。
    pub root_format: Option<String>,
    pub canvas_width: u64,
    pub canvas_height: u64,
    pub layers: Vec<EditLayerSummaryDto>,
}

impl From<LayerTree> for EditLayerTreeDto {
    fn from(t: LayerTree) -> Self {
        Self {
            root_input: t.root_input,
            root_paint_node: t.root_paint_node.map(|n| n.0),
            root_transform_node: t.root_transform_node.map(|n| n.0),
            root_warp_node: t.root_warp_node.map(|n| n.0),
            root_liquify_node: t.root_liquify_node.map(|n| n.0),
            root_has_alpha: t.root_has_alpha,
            root_format: t.root_format,
            canvas_width: t.canvas.0,
            canvas_height: t.canvas.1,
            layers: t.layers.into_iter().map(Into::into).collect(),
        }
    }
}

/// 画像の表示した結果。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditImageViewDto {
    pub rev: u64,
    /// 描いた段（0 は等倍。段 k は各軸 ⌈n/2^k⌉）。タイルの URL の `{level}`。
    pub level: u8,
    /// 求めた段から段 0 に落ちた理由。
    pub fallback: Option<String>,
    /// 等倍の出力の大きさ。
    pub full_width: u64,
    pub full_height: u64,
    /// 段のキャンバスの大きさ。
    pub width: u64,
    pub height: u64,
    pub frames: Vec<EditFrameDto>,
    /// 画素の形式（`rgba8` など）。タイルは形式によらず RGBA8。
    pub format: Option<String>,
    /// 表示する色空間（`"srgb"` または `"display-p3"`）。
    pub color_space: EditColorSpaceDto,
    /// 非対応 ICC プロファイルのため sRGB で代替表示しているときの情報（警告欄用。保存は止めない）。
    pub unmanaged_color_profile: Option<EditUnmanagedColorProfileDto>,
    /// 出力につながる各ノードの形式遷移・座標逆写像可否（M19 段 7）。
    pub nodes: Vec<EditImageNodeInfoDto>,
    /// 1 枚画像のレイヤー階層ツリー（M22 段 2）。
    #[specta(optional)]
    pub layers: Option<EditLayerTreeDto>,
    /// 親背骨（入力 0 → 出力 0）上に `SpaceMap::Reset`（自由変形・遠近の補正・ワープ・ゆがみ等）があるか（M24 段 4）。
    pub space_reset: bool,
    /// タイルの 1 辺（256）。
    pub tile: u32,
    pub changed: EditChangedDto,
    pub meta_changed: bool,
    pub warnings: Vec<Issue>,
    pub drawn_nodes: u64,
    /// 描くのにかかった時間（ミリ秒）。
    pub ms: f64,
}

impl From<ImageViewInfo> for EditImageViewDto {
    fn from(v: ImageViewInfo) -> Self {
        Self {
            rev: v.rev,
            level: v.level,
            fallback: v.fallback,
            full_width: v.full.0,
            full_height: v.full.1,
            width: v.canvas.0,
            height: v.canvas.1,
            frames: v.frames.into_iter().map(Into::into).collect(),
            format: v.format,
            color_space: v.color_space.into(),
            unmanaged_color_profile: v.unmanaged_color_profile.map(Into::into),
            nodes: v.nodes.into_iter().map(Into::into).collect(),
            layers: v.layers.map(Into::into),
            space_reset: v.space_reset,
            tile: v.tile,
            changed: v.changed.into(),
            meta_changed: v.meta_changed,
            warnings: v.warnings,
            drawn_nodes: v.drawn_nodes,
            ms: v.ms,
        }
    }
}

/// 断り・失敗（指摘はノード・引数つき）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct EditProblemDto {
    pub code: AppErrorCode,
    pub message: String,
    pub issues: Vec<Issue>,
}

fn problem_code(c: ProblemCode) -> AppErrorCode {
    match c {
        ProblemCode::Invalid => AppErrorCode::Invalid,
        ProblemCode::TooLarge => AppErrorCode::TooLarge,
        ProblemCode::Busy => AppErrorCode::Busy,
        ProblemCode::ToolMissing => AppErrorCode::ToolMissing,
        ProblemCode::Conflict => AppErrorCode::Conflict,
        ProblemCode::Failed => AppErrorCode::Internal,
    }
}

impl From<Problem> for EditProblemDto {
    fn from(p: Problem) -> Self {
        Self {
            code: problem_code(p.code),
            message: p.message,
            issues: p.issues,
        }
    }
}

/// 表示の結果。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditViewOutcomeDto {
    Shown {
        view: EditViewDto,
    },
    /// 新しい要求に取って代わられた（当てた手は残る。新しい要求の結果を待つ）。
    Superseded,
    /// 描けない（手は当たっている。取り消せる）。
    Failed {
        problem: EditProblemDto,
    },
}

impl From<ViewOutcome> for EditViewOutcomeDto {
    fn from(v: ViewOutcome) -> Self {
        match v {
            ViewOutcome::Shown(view) => Self::Shown { view: view.into() },
            ViewOutcome::Superseded => Self::Superseded,
            ViewOutcome::Failed(p) => Self::Failed { problem: p.into() },
        }
    }
}

/// 断った手（それより前の手は当たり、後の手は当てていない）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct EditRejectedDto {
    pub index: u32,
    pub problem: EditProblemDto,
}

impl From<Rejected> for EditRejectedDto {
    fn from(r: Rejected) -> Self {
        Self {
            index: u32::try_from(r.index).unwrap_or(u32::MAX),
            problem: r.problem.into(),
        }
    }
}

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

/// 手（と表示）の結果。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct EditStepResultDto {
    pub status: EditStatusDto,
    /// 足したノード。
    pub created: Vec<u32>,
    pub rejected: Option<EditRejectedDto>,
    pub doc: EditDocDeltaDto,
    pub view: EditViewOutcomeDto,
    /// 知らせ（保存が終わった・失敗した、など）。
    pub notices: Vec<String>,
    /// 1 枚画像エディタの現在の選択範囲要約（音声・フレーム列は null。M21 段 4）。
    pub selection: Option<EditSelectionDto>,
}

impl From<StepOutcome> for EditStepResultDto {
    fn from(o: StepOutcome) -> Self {
        Self {
            status: o.status.into(),
            created: o.created.into_iter().map(|n| n.0).collect(),
            rejected: o.rejected.map(Into::into),
            doc: o.doc.into(),
            view: o.view.into(),
            notices: o.notices,
            selection: o.selection.map(Into::into),
        }
    }
}

/// 下書きの有無。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditDraftDto {
    pub exists: bool,
    /// このまま保存できる（偽なら、保存すると Conflict：置いたあとに別の保存でアイテムが変わった）。
    pub fresh: bool,
    pub updated_at: Option<i64>,
    /// 下書きから開いた。
    pub opened: bool,
}

impl From<DraftInfo> for EditDraftDto {
    fn from(d: DraftInfo) -> Self {
        Self {
            exists: d.exists,
            fresh: d.fresh,
            updated_at: d.updated_at,
            opened: d.opened,
        }
    }
}

/// 音声の元の形。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct EditAudioSourceDto {
    pub rate: u32,
    pub channels: u16,
    pub frames: u64,
    /// 元のファイルの標本のビット数（分かれば）と浮動小数か。
    pub bits: Option<u16>,
    pub float: bool,
    /// 元のループ点。
    #[serde(rename = "loop")]
    pub loop_range: Option<EditSpanDto>,
    /// 値を読んだデコーダの識別子。
    pub decoder: String,
    /// 遅延の源で開いた（全体を読んでいない）。
    pub lazy: bool,
}

impl From<AudioSourceInfo> for EditAudioSourceDto {
    fn from(a: AudioSourceInfo) -> Self {
        Self {
            rate: a.rate,
            channels: a.channels,
            frames: a.frames,
            bits: a.bits,
            float: a.float,
            loop_range: a.loop_range.map(span),
            decoder: a.decoder,
            lazy: a.lazy,
        }
    }
}

/// 元の形。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct EditSourceDto {
    /// `image`・`frames`・`audio`。
    pub kind: String,
    pub width: u64,
    pub height: u64,
    pub frames: Option<u64>,
    /// 画素の形式（`rgba8`・`indexed8` など）。ファイルの形式ではない（元のファイルの形式は `EditOpenedDto.originalFormat`）。
    pub format: Option<String>,
    /// 音声の元（音声だけ）。
    pub audio: Option<EditAudioSourceDto>,
}

impl From<SourceInfo> for EditSourceDto {
    fn from(s: SourceInfo) -> Self {
        Self {
            kind: s.kind.into(),
            width: s.width,
            height: s.height,
            frames: s.frames,
            format: s.format,
            audio: s.audio.map(Into::into),
        }
    }
}

/// PSD / Aseprite レイヤー展開時の未対応要素警告 DTO（M22 段 3。docs/editing.md §22.4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditLayerImportWarningDto {
    /// 未対応要素の種別コード（`textLayer`・`smartObject`・`vectorMask`・`layerEffects`・
    /// `adjustmentOrFillLayer`・`blendMode`・`otherAttribute`）。
    pub kind: String,
    /// 対象レイヤー名（文書全体に関わる場合は null）。
    pub layer_name: Option<String>,
    /// 利用者向けの日本語説明。
    pub message: String,
}

impl From<LayerImportWarning> for EditLayerImportWarningDto {
    fn from(w: LayerImportWarning) -> Self {
        Self {
            kind: w.kind,
            layer_name: w.layer_name,
            message: w.message,
        }
    }
}

/// 開いた結果。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditOpenedDto {
    /// セッション（kura:// の `/edit/{session}/…` と、ほかのコマンドに渡す）。
    pub session: String,
    pub item_id: i64,
    pub base_version: i64,
    pub source: EditSourceDto,
    /// 元のファイルの形式の ID（`png`・`mp3` など。出力の形式の「元と同じ」が書く形式で、アイテムの今の拡張子とは違うことが
    /// ある：HEIC の元を PNG で保存したあとなど）。
    pub original_format: String,
    /// ドット絵として表示する（段は 0、拡大は最近傍・装置の画素の整数倍）。
    pub pixel_art: bool,
    pub draft: EditDraftDto,
    /// 開いたときの状態・文書（全体）・表示。
    pub result: EditStepResultDto,
    /// レシピの見本のモードで開いた（`edit_open_recipe`）。
    pub recipe: Option<EditRecipeDto>,
    /// PSD / 1 コマ Aseprite をレイヤー展開して開いたか（M22 段 3）。
    pub layers_unfolded: bool,
    /// レイヤー展開時に検出した未対応要素警告（M22 段 3。空なら問題なし）。
    pub layer_import_warnings: Vec<EditLayerImportWarningDto>,
}

/// レシピの見本のモードの印（M14 段 7）：見本のアイテムの元にレシピを継ぎ足して開いた。下書きは置かず、アイテムに保存しない
/// （保存は `recipe_replace` でレシピへ）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditRecipeDto {
    pub id: i64,
    pub name: String,
    pub description: String,
    /// レシピの結び付け（ノードはエディタの文書の ID に付け替えたもの）。
    pub bindings: Vec<kura_engine::recipe::Binding>,
    /// レシピが出力の形式を決めている（「元と同じ」でない）。
    pub with_format: bool,
}

impl From<editor::RecipeSample> for EditRecipeDto {
    fn from(r: editor::RecipeSample) -> Self {
        Self {
            id: r.id,
            name: r.name,
            description: r.description,
            bindings: r.bindings,
            with_format: r.with_format,
        }
    }
}

impl From<Opened> for EditOpenedDto {
    fn from(o: Opened) -> Self {
        Self {
            session: o.session,
            item_id: o.item_id,
            base_version: o.base_version,
            source: o.source.into(),
            original_format: o.original_format,
            pixel_art: o.pixel_art,
            draft: o.draft.into(),
            result: o.outcome.into(),
            recipe: o.recipe.map(Into::into),
            layers_unfolded: o.layers_unfolded,
            layer_import_warnings: o
                .layer_import_warnings
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

/// スポイトで拾った 1 画素。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub struct EditSampleDto {
    /// ストレートの RGBA8。
    pub rgba: [u8; 4],
    /// パレットの番号（Indexed8）。
    pub index: Option<u8>,
}

impl From<Sampled> for EditSampleDto {
    fn from(s: Sampled) -> Self {
        Self {
            rgba: s.rgba,
            index: s.index,
        }
    }
}

/// 音声の長さ（フレームと標本化周波数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub struct EditAudioLengthDto {
    pub frames: u64,
    pub rate: u32,
}

impl From<AudioLength> for EditAudioLengthDto {
    fn from(l: AudioLength) -> Self {
        Self {
            frames: l.frames,
            rate: l.rate,
        }
    }
}

/// 保存の前（アイテムの今）と後の音声の長さ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub struct EditAudioLengthsDto {
    pub before: EditAudioLengthDto,
    pub after: EditAudioLengthDto,
}

/// 保存を積んだ結果。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSaveStartedDto {
    /// 保存のジョブ（進み具合はジョブのイベント）。
    pub job: i64,
    pub status: EditStatusDto,
    /// 出力の形式を変えたときの文書の差分。
    pub doc: EditDocDeltaDto,
    /// 音声の上書き・版に戻すの前後の長さ（素材の設定が新しい長さに合うかを比べる。ms では 1 ms 未満の切り詰めもレート変換も
    /// 同じになる）。画像・別名は null。文書を描けなくても null。
    pub lengths: Option<EditAudioLengthsDto>,
    /// 画像の上書き・版に戻すで、親背骨上の `SpaceMap::Reset` により素材設定（格子・ピボット）への影響通知が必要か（M24 段 4）。
    pub space_reset: bool,
}

impl From<SaveStarted> for EditSaveStartedDto {
    fn from(s: SaveStarted) -> Self {
        Self {
            job: s.job,
            status: s.status.into(),
            doc: s.doc.into(),
            lengths: s.lengths.map(|l| EditAudioLengthsDto {
                before: l.before.into(),
                after: l.after.into(),
            }),
            space_reset: s.space_reset,
        }
    }
}

/// 版の一覧の行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditVersionDto {
    pub version: i64,
    /// `original`・`edit`・`revert`。
    pub kind: String,
    pub revert_to: Option<i64>,
    pub ext: String,
    pub format: Option<String>,
    pub size_bytes: i64,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_ms: Option<i64>,
    /// `hold`・`waiting`・`kept`・`released`（実ファイルを持っているか）。
    pub file_state: String,
    pub created_at: i64,
}

impl From<VersionSummary> for EditVersionDto {
    fn from(v: VersionSummary) -> Self {
        Self {
            version: v.version,
            kind: v.kind.into(),
            revert_to: v.revert_to,
            ext: v.ext,
            format: v.format,
            size_bytes: v.size_bytes,
            width: v.width,
            height: v.height,
            duration_ms: v.duration_ms,
            file_state: v.file_state.into(),
            created_at: v.created_at,
        }
    }
}

impl From<EditorError> for AppError {
    fn from(err: EditorError) -> Self {
        let code = match &err {
            EditorError::NoSession | EditorError::NotFound(_) => AppErrorCode::NotFound,
            EditorError::Unavailable(_) => AppErrorCode::Internal,
            EditorError::Invalid { .. } | EditorError::Failed(_) => AppErrorCode::Invalid,
            EditorError::TooLarge(_) => AppErrorCode::TooLarge,
            EditorError::Busy(_) => AppErrorCode::Busy,
            EditorError::ToolMissing(_) => AppErrorCode::ToolMissing,
            EditorError::Conflict(_) | EditorError::Mismatch(_) | EditorError::Canceled => {
                AppErrorCode::Conflict
            }
            // 保存する形式をこの環境で書けない（M13 段 3。フロントは形式を選ぶシートを出す）
            EditorError::FormatUnavailable { .. } => AppErrorCode::FormatUnavailable,
            // 前の保存が終わっていない（フロントは「前の保存が終わっていません」のシートを出す。ADR-189）
            EditorError::SavePending { .. } => AppErrorCode::SavePending,
            EditorError::Core(_) => AppErrorCode::Internal,
        };
        match err {
            EditorError::Core(core) => core.into(),
            other => Self::new(code, other.to_string()),
        }
    }
}

/// イコライザ（`audio.eq` v2）の範囲と既定（M17 段 5・M18 段 4。フロントのスペクトルの面・バンドの表は手で写さずにこれを読む）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditEqLimitsDto {
    /// バンドの数・2 次の段の数の上限。
    pub max_bands: u32,
    pub max_sections: u32,
    /// 周波数の範囲（Hz）と、止める上限（レートに対する比）。
    pub freq_min: f64,
    pub freq_max: f64,
    pub nyquist_guard: f64,
    /// 利得の範囲（±dB。バンドと出力）。
    pub gain_max: f64,
    /// Q の範囲とシェルフの上限・既定。
    pub q_min: f64,
    pub q_max: f64,
    pub shelf_q_max: f64,
    pub default_q: f64,
    /// カットの傾き（dB/oct）と既定。
    pub slopes: Vec<u32>,
    pub default_slope: u32,
    /// 動くバンド（ベル・シェルフの `dynamic`。M18 段 4）の範囲と既定。
    pub dynamic: EditEqDynamicLimitsDto,
}

/// 動くバンドの範囲（しきい値・幅（±）・attack・release・比）と既定。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditEqDynamicLimitsDto {
    pub threshold_min: f64,
    pub threshold_max: f64,
    pub range_max: f64,
    pub attack_min: f64,
    pub attack_max: f64,
    pub release_min: f64,
    pub release_max: f64,
    pub ratio_min: f64,
    pub ratio_max: f64,
    pub default_threshold: f64,
    pub default_range: f64,
    pub default_attack: f64,
    pub default_release: f64,
    pub default_ratio: f64,
}

/// `EQ_LIMITS` の値。
pub fn eq_limits() -> EditEqLimitsDto {
    use kura_engine::ops::audio::eq as e;
    EditEqLimitsDto {
        max_bands: e::MAX_BANDS as u32,
        max_sections: e::MAX_SECTIONS as u32,
        freq_min: e::FREQ_MIN,
        freq_max: e::FREQ_MAX,
        nyquist_guard: e::NYQUIST_GUARD,
        gain_max: e::GAIN_MAX,
        q_min: e::Q_MIN,
        q_max: e::Q_MAX,
        shelf_q_max: e::SHELF_Q_MAX,
        default_q: e::DEFAULT_Q,
        slopes: e::SLOPES.to_vec(),
        default_slope: e::DEFAULT_SLOPE,
        dynamic: EditEqDynamicLimitsDto {
            threshold_min: e::DYN_THRESHOLD_MIN,
            threshold_max: e::DYN_THRESHOLD_MAX,
            range_max: e::DYN_RANGE_MAX,
            attack_min: e::DYN_ATTACK_MIN,
            attack_max: e::DYN_ATTACK_MAX,
            release_min: e::DYN_RELEASE_MIN,
            release_max: e::DYN_RELEASE_MAX,
            ratio_min: e::DYN_RATIO_MIN,
            ratio_max: e::DYN_RATIO_MAX,
            default_threshold: e::DYN_DEFAULT.threshold_db,
            default_range: e::DYN_DEFAULT.range_db,
            default_attack: e::DYN_DEFAULT.attack_ms,
            default_release: e::DYN_DEFAULT.release_ms,
            default_ratio: e::DYN_DEFAULT.ratio,
        },
    }
}

/// 操作のカタログ（bindings の定数 `EDIT_OPS`。今の版の操作の ID・版・入力・引数の記述（表示の条件つき））。
pub fn edit_ops() -> Vec<OpDescriptor> {
    match kura_engine::ops::registry() {
        Ok(r) => r.catalog(),
        Err(err) => {
            tracing::error!(%err, "操作の登録表を作れません");
            Vec::new()
        }
    }
}

// ===== コマンド =====

/// エディタを開く（前のエディタは閉じる）。`fromDraft` が真で下書きがあれば、下書きの文書と土台で開く。
/// `flattenLayers` が真なら PSD / 1 コマ Aseprite をレイヤー展開せず合成済み 1 枚画像として開く（M22 段 3）。画像と音声。
#[tauri::command]
#[specta::specta]
pub async fn edit_open(
    state: State<'_, AppState>,
    item_id: i64,
    viewport: EditViewportDto,
    from_draft: Option<bool>,
    flatten_layers: Option<bool>,
) -> Result<EditOpenedDto, AppError> {
    let session = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&session)?;
        let opened = editor::open(
            &env,
            &OpenRequest {
                item_id,
                viewport: viewport.into(),
                from_draft: from_draft.unwrap_or(false),
                flatten_layers: flatten_layers.unwrap_or(false),
            },
        )?;
        Ok(opened.into())
    })
    .await
}

/// レシピ `recipe` の見本のモードでアイテム `itemId` を開く（M14 段 7。見本の元にレシピを継ぎ足す。下書きは置かず・開かず、
/// アイテムに保存しない。N → 1 のレシピ・当てられないレシピは Invalid）。
#[tauri::command]
#[specta::specta]
pub async fn edit_open_recipe(
    state: State<'_, AppState>,
    item_id: i64,
    viewport: EditViewportDto,
    recipe: i64,
) -> Result<EditOpenedDto, AppError> {
    let session = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&session)?;
        let opened = editor::open_recipe(
            &env,
            &OpenRequest {
                item_id,
                viewport: viewport.into(),
                from_draft: false,
                flatten_layers: false,
            },
            recipe,
        )?;
        Ok(opened.into())
    })
    .await
}

/// 手をまとめて当てて表示する（描くのは最後に 1 回）。
#[tauri::command]
#[specta::specta]
pub async fn edit_step(
    state: State<'_, AppState>,
    session: String,
    steps: Vec<EditStepDto>,
    viewport: EditViewportDto,
) -> Result<EditStepResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let steps = steps
            .into_iter()
            .map(TryInto::try_into)
            .collect::<Result<Vec<Step>, AppError>>()?;
        Ok(editor::step(&env, &session, steps, &viewport.into())?.into())
    })
    .await
}

/// 表示だけ（パン・ズーム・段の変更。保存が終わったあとの状態もこれで取り直す）。
#[tauri::command]
#[specta::specta]
pub async fn edit_view(
    state: State<'_, AppState>,
    session: String,
    viewport: EditViewportDto,
) -> Result<EditStepResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::view(&env, &session, &viewport.into())?.into())
    })
    .await
}

/// スポイト：今の rev の等倍の値の 1 画素（キャンバスの座標）。画像の外は null。
#[tauri::command]
#[specta::specta]
pub async fn edit_sample(
    state: State<'_, AppState>,
    session: String,
    frame: u32,
    x: i64,
    y: i64,
) -> Result<Option<EditSampleDto>, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::sample(&env, &session, frame, x, y)?.map(Into::into))
    })
    .await
}

/// 表示用ヒストグラムの対象（M19 段 7。省略時は最終出力全体）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditHistogramTargetDto {
    /// 文書の最終出力全体。
    Output,
    /// 指定ノードの入力 0 の全体（トーンカーブ・レベル補正の背景用）。
    NodeInput { node: u32 },
}

impl From<EditHistogramTargetDto> for HistogramTarget {
    fn from(t: EditHistogramTargetDto) -> Self {
        match t {
            EditHistogramTargetDto::Output => Self::Output,
            EditHistogramTargetDto::NodeInput { node } => Self::NodeInput(NodeId(node)),
        }
    }
}

/// 表示用ヒストグラム（M19 段 5・段 7。docs/editing.md §19.3）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditHistogramDto {
    /// 計算したときの文書の rev（フロントは古い rev の応答を破棄する）。
    pub rev: u64,
    /// 数えたフレーム（1 枚の画像は 0）。
    pub frame: u32,
    /// 対象ノード（出力全体なら null、ノード入力ならノード ID）。
    pub node: Option<u32>,
    pub r: Vec<u64>,
    pub g: Vec<u64>,
    pub b: Vec<u64>,
    pub y: Vec<u64>,
    /// 数えた画素の総数（アルファ 0 を除く）。
    pub count: u64,
}

impl From<DisplayHistogram> for EditHistogramDto {
    fn from(h: DisplayHistogram) -> Self {
        Self {
            rev: h.rev,
            frame: h.frame,
            node: h.node.map(|n| n.0),
            r: h.r.to_vec(),
            g: h.g.to_vec(),
            b: h.b.to_vec(),
            y: h.y.to_vec(),
            count: h.count,
        }
    }
}

/// 表示用ヒストグラム：今の rev の出力全体（または指定ノードの入力 0 全体）を長辺 ≥ 512 px の最粗段で描いて数える。
/// 進行中の表示は止めず、新しい要求に取って代わられたら null を返す。
#[tauri::command]
#[specta::specta]
pub async fn edit_histogram(
    state: State<'_, AppState>,
    session: String,
    frame: u32,
    target: Option<EditHistogramTargetDto>,
) -> Result<Option<EditHistogramDto>, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let target = target.map_or(HistogramTarget::Output, Into::into);
        Ok(editor::histogram_target(&env, &session, frame, target)?.map(Into::into))
    })
    .await
}

/// 画像エディタの比較表示（M19 段 7。通常 `edit_view` / `EditSession` とは完全に独立した読み取り専用経路）。
#[tauri::command]
#[specta::specta]
pub async fn edit_compare_view(
    state: State<'_, AppState>,
    session: String,
    viewport: EditImageViewportDto,
    target: EditImageCompareDto,
) -> Result<EditCompareViewResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp: ImageViewport = viewport.into();
        Ok(editor::compare_view(&env, &session, &vp, target.into())?.into())
    })
    .await
}

fn default_true() -> bool {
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

/// 画像エディタの選択範囲を操作してマスクタイルを配信可能にする（M21 段 4。`EditSession` は変更しない）。
#[tauri::command]
#[specta::specta]
pub async fn edit_selection_op(
    state: State<'_, AppState>,
    session: String,
    op: EditSelectionOpDto,
    viewport: EditImageViewportDto,
) -> Result<EditSelectionResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp: ImageViewport = viewport.into();
        Ok(editor::selection_op(&env, &session, op.into(), &vp)?.into())
    })
    .await
}

/// 確定済みマスク枝プレビューの情報（M21 段 4・段 6。タイルは `/edit/{session}/mask/{key}/{level}/{tx}/{ty}`）。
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

/// 確定済みマスク付き操作（`layer.blend` / `mask.fill` / `mask.erase`）のマスク枝を評価してタイル配信可能にする（M21 段 4・段 6）。
#[tauri::command]
#[specta::specta]
pub async fn edit_mask_view(
    state: State<'_, AppState>,
    session: String,
    node: u32,
    viewport: EditImageViewportDto,
) -> Result<EditMaskViewResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp: ImageViewport = viewport.into();
        Ok(editor::mask_view(&env, &session, NodeId(node), &vp)?.into())
    })
    .await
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

/// 指定レイヤーの枝出力を長辺 96 px 目標の最粗段で評価してサムネイルタイル配信可能にする（M22 段 2）。
#[tauri::command]
#[specta::specta]
pub async fn edit_layer_thumb(
    state: State<'_, AppState>,
    session: String,
    node: u32,
) -> Result<EditLayerThumbResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::layer_thumb(&env, &session, NodeId(node))?.into())
    })
    .await
}

/// 水平線検出の提案結果（`edit_detect_horizon`。M19 段 7）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditHorizonDto {
    /// ノード入力を水平にするための回転角（度、`[-180, 180]`、時計回り正）。
    pub angle: f64,
    /// 検出器の信頼度（`0.0..=1.0`）。
    pub confidence: f32,
}

impl From<HorizonSuggestion> for EditHorizonDto {
    fn from(h: HorizonSuggestion) -> Self {
        Self {
            angle: h.angle_deg,
            confidence: h.confidence,
        }
    }
}

/// `image.rotate` ノードの入力 0 から水平線の補正角を提案する（M19 段 7。Vision `VNDetectHorizonRequest`）。
/// 見つからなければ null を返す。文書自体は変更しない。
#[tauri::command]
#[specta::specta]
pub async fn edit_detect_horizon(
    state: State<'_, AppState>,
    session: String,
    node: u32,
    frame: u32,
) -> Result<Option<EditHorizonDto>, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::detect_horizon(&env, &session, NodeId(node), frame)?.map(Into::into))
    })
    .await
}

/// 音声のエディタ：今の rev の出力（量子化のあと）のラウドネス。出力の指紋ごとに覚え、短い音声はその場で計って `ready` を
/// 返す（長い音声は計りを予約して `measuring` を返し、`edit_view { work: true }` の裏の仕事で計る）。描いている途中の表示を止めない。
/// `target` で元・外して聞く音も計れる（M17 段 6。省けば今の出力）。
#[tauri::command]
#[specta::specta]
pub async fn edit_measure(
    state: State<'_, AppState>,
    session: String,
    target: Option<EditMeasureTargetDto>,
) -> Result<EditLoudnessStateDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let target = target.map_or(
            kura_core::edit::editor::audio::measure::MeasureTarget::Output,
            Into::into,
        );
        Ok(editor::audio::measure::measure_target(&env, &session, target)?.into())
    })
    .await
}

/// 音声のエディタ：今の rev の出力の区間のスペクトルの帯ごとの平均と最大（M17 段 4。`kura-spec/1`）。求めるチャンクが少なければ
/// その場で `ready` を返し、多ければ予約して `measuring` を返す（`edit_view { work: true }` の裏の仕事で求める。表示の情報の
/// `specAverage` が `ready` になったら頼み直す）。描いている途中の表示を止めない。
#[tauri::command]
#[specta::specta]
pub async fn edit_spec_average(
    state: State<'_, AppState>,
    session: String,
    request: EditSpecAverageRequestDto,
) -> Result<EditSpecAverageDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::audio::spec_average::spec_average(&env, &session, &request.into())?.into())
    })
    .await
}

/// ゼロ交差に寄せた位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub struct EditSnapDto {
    /// 寄せた位置（見つからなければ頼んだ位置）。
    pub frame: u64,
    pub found: bool,
}

/// 音声のエディタ：今の rev の出力で、`frame` に最も近いゼロ交差（半径 `radius` フレーム。4,096 で切る）。描いている途中の表示を
/// 止めない（表示の外なら区間だけを描いて読む）。
#[tauri::command]
#[specta::specta]
pub async fn edit_snap(
    state: State<'_, AppState>,
    session: String,
    frame: u64,
    radius: u32,
) -> Result<EditSnapDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let s = editor::audio::snap::snap(&env, &session, frame, radius)?;
        Ok(EditSnapDto {
            frame: s.frame,
            found: s.found,
        })
    })
    .await
}

/// イコライザの曲線のバンド 1 つ（M17 段 2）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditEqBandCurveDto {
    /// 引数のバンドの番号（外した・段のないバンドは出さない）。
    pub index: u32,
    /// `freqs` の点ごとの利得（dB）。
    pub db: Vec<f64>,
    /// 段の係数 `[b0, b1, b2, a1, a2]`。
    pub sections: Vec<Vec<f64>>,
}

/// イコライザの曲線（M17 段 2。`edit_eq_curve`）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditEqCurveDto {
    /// 周波数（Hz。20 Hz〜ナイキストの対数の格子）。
    pub freqs: Vec<f64>,
    /// 合成（全バンドの和 ＋ 出力の利得。dB。直線位相は全バンドの目標を掛けた FIR の実際の応答）。
    pub total: Vec<f64>,
    pub bands: Vec<EditEqBandCurveDto>,
    /// 直線位相の FIR（M17 段 7。最小位相・段がないときは null）。
    pub fir: Option<EditEqFirDto>,
}

/// 直線位相の FIR の長さ・遅れ（M17 段 7。前のリンギングと上限の一言に使う）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditEqFirDto {
    /// タップの数。
    pub taps: u32,
    /// 遅れ（フレーム。音の前の揺れ（前のリンギング）の最大の長さ。出力では補ってある）。
    pub delay_frames: u32,
    /// 長さの上限に届いた（低い帯の形が目標から少しずれる）。
    pub capped: bool,
}

/// イコライザの曲線の頼み（M17 段 2）。
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditEqCurveRequestDto {
    /// `audio.eq` の引数（ドラッグの仮の値でよい）。
    #[specta(type = JsonValue)]
    pub params: serde_json::Value,
    /// そのノードの入力のレート（表示の `nodes[].inRate`）。
    pub rate: u32,
    pub channels: u16,
    /// 点の数（2〜2,048）。
    pub points: u32,
}

/// イコライザの曲線（M17 段 2。docs/editing.md §18.5）：`audio.eq` の引数とレート・チャンネルの数で、`points` 点（2〜2,048）の
/// 対数の格子のバンドごと・合成の利得と係数を返す。描かず、セッションも描画の錠も待たない（ドラッグの間に点・曲線を毎回の
/// 描画で追う）。直線位相（M17 段 7）は合成を実際の FIR の応答にし、`fir` に長さ・遅れ・上限を添える。引数が読めない・範囲の
/// 外・推論で断るなら `Invalid`。
#[tauri::command]
#[specta::specta]
pub async fn edit_eq_curve(request: EditEqCurveRequestDto) -> Result<EditEqCurveDto, AppError> {
    blocking(move || {
        let EditEqCurveRequestDto {
            params,
            rate,
            channels,
            points,
        } = request;
        let c = editor::audio::eq_curve::eq_curve(&params, rate, channels, points)?;
        Ok(EditEqCurveDto {
            freqs: c.freqs,
            total: c.total,
            fir: c.fir.map(|f| EditEqFirDto {
                taps: f.taps,
                delay_frames: f.delay_frames,
                capped: f.capped,
            }),
            bands: c
                .bands
                .into_iter()
                .map(|b| EditEqBandCurveDto {
                    index: u32::try_from(b.index).unwrap_or(u32::MAX),
                    db: b.db,
                    sections: b.sections.iter().map(|s| s.to_vec()).collect(),
                })
                .collect(),
        })
    })
    .await
}

/// 書ける形式 1 つ（形式の表の行。M13 段 4C）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditWritableFormatDto {
    /// 形式の ID（`edit_save` の `format: { type: "to", format }` に渡す）。
    pub format: String,
    /// 代表の拡張子。
    pub ext: String,
    /// 今の環境（今のコーデックの組）で、今の出力の形を書けるか（MP3 は ffmpeg がなければ偽）。
    pub available: bool,
    /// 書けない理由が道具のないことなら、その道具（`"ffmpeg"`：外部の道具に頼る形式で、書き手が今の組にない）。書き手は
    /// あるが今の出力の形（レート・チャンネル数・大きさ）が合わない・書けるときは null。
    pub missing_tool: Option<String>,
    /// 形式の表の保存できるもの：可逆・ループ点・マーカー・16 ビットより細かい標本。
    pub lossless: bool,
    pub loop_points: bool,
    pub markers: bool,
    pub high_bit_depth: bool,
}

/// 書ける形式の一覧（形式の表の順で、アイテムの種類の行すべて）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditFormatsDto {
    pub formats: Vec<EditWritableFormatDto>,
    /// 今の出力の形式（Rust が解いた形式：「元と同じ」は元の形式（アイテムの今の拡張子ではない）、ほかはその形式）。保存が
    /// `FormatUnavailable` で断られた直後なら、断った形式。
    pub current: String,
    /// 今の出力の形式に書けないときに保存が使う形式（音声は Ogg Vorbis、書けなければ WAV。画像は PNG）。書ければ null。
    pub fallback: Option<String>,
}

impl From<EditFormats> for EditFormatsDto {
    fn from(f: EditFormats) -> Self {
        Self {
            formats: f
                .formats
                .into_iter()
                .map(|w| EditWritableFormatDto {
                    format: w.format,
                    ext: w.ext,
                    available: w.available,
                    missing_tool: w.missing_tool.map(str::to_string),
                    lossless: w.caps.lossless,
                    loop_points: w.caps.loop_points,
                    markers: w.caps.markers,
                    high_bit_depth: w.caps.high_bit_depth,
                })
                .collect(),
            current: f.current,
            fallback: f.fallback,
        }
    }
}

/// 書ける形式の一覧（確定した頭の出力の形で、保存のジョブと同じ今のコーデックの組で確かめる）。保存が `FormatUnavailable` で
/// 断られたときに、フロントが形式を選ぶシートに使う。
#[tauri::command]
#[specta::specta]
pub async fn edit_formats(
    state: State<'_, AppState>,
    session: String,
) -> Result<EditFormatsDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::formats::formats(&env, &session)?.into())
    })
    .await
}

/// エディタを閉じる（キャッシュ・予算の取り置きを外す。待っている下書きは置く）。今のセッションでなければ何もしない。
#[tauri::command]
#[specta::specta]
pub async fn edit_close(state: State<'_, AppState>, session: String) -> Result<(), AppError> {
    let Some(lib) = state.current() else {
        return Ok(());
    };
    blocking(move || {
        if let Some(engine) = lib.engine() {
            editor::close(engine, &session);
        }
        Ok(())
    })
    .await
}

/// 開く途中のエディタを止める（`edit_open` が返る前に閉じたとき。セッションはまだ分からないのでアイテムで指す）。そのアイテムを
/// 開いている途中なら止め、止められた `edit_open` は `Conflict`（中止）で返る（作業用のファイルの書きかけは消える）。開き終えた
/// エディタ・別のアイテム・ライブラリがないときは何もしない。
#[tauri::command]
#[specta::specta]
pub async fn edit_cancel_open(state: State<'_, AppState>, item_id: i64) -> Result<(), AppError> {
    let Some(lib) = state.current() else {
        return Ok(());
    };
    blocking(move || {
        if let Some(engine) = lib.engine() {
            editor::cancel_open(engine, item_id);
        }
        Ok(())
    })
    .await
}

/// エディタからのレイヤー付き PSD 書き出し結果（M22 段 4。docs/editing.md §22.5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditPsdExportedDto {
    /// 書き出し先のファイルパス。
    pub path: String,
    /// 書き出した PSD ファイルのバイト長。
    pub size_bytes: u64,
    /// 出力キャンバスの幅（px）。
    pub width: u32,
    /// 出力キャンバスの高さ（px）。
    pub height: u32,
    /// チャンネルビット深度（`8` または `16`）。
    pub depth: u16,
    /// 書き出した PSD レイヤーレコード数（グループ開始／終了区切りを含む）。
    pub layer_count: u32,
}

impl From<editor::PsdExportResult> for EditPsdExportedDto {
    fn from(r: editor::PsdExportResult) -> Self {
        Self {
            path: r.path.to_string_lossy().into_owned(),
            size_bytes: r.size_bytes,
            width: r.width,
            height: r.height,
            depth: r.depth,
            layer_count: r.layer_count,
        }
    }
}

/// 開いているエディタの確定頭（未保存編集含む）をレイヤー付き PSD として `path` へ書き出す
/// （M22 段 4。ライブラリ内部のパスは拒否し、セッション状態・履歴・下書きは一切変更しない）。
#[tauri::command]
#[specta::specta]
pub async fn edit_export_psd(
    state: State<'_, AppState>,
    session: String,
    path: String,
) -> Result<EditPsdExportedDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::export_psd(&env, &session, std::path::Path::new(&path))?.into())
    })
    .await
}

/// 実行中のエディタ PSD 書き出しを中止する（M22 段 4）。
#[tauri::command]
#[specta::specta]
pub async fn edit_cancel_export_psd(
    state: State<'_, AppState>,
    session: String,
) -> Result<bool, AppError> {
    let Some(lib) = state.current() else {
        return Ok(false);
    };
    blocking(move || {
        let Ok(env) = EditorEnv::of(&lib) else {
            return Ok(false);
        };
        Ok(editor::cancel_export_psd(&env, &session))
    })
    .await
}

/// ML マスク生成器識別子（`edit_ml_select`。M26 段 3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub enum EditMlGeneratorDto {
    /// 被写体マスク（Apple Vision `VNGenerateForegroundInstanceMaskRequest`）。
    #[serde(rename = "vision.foreground/1")]
    Foreground,
    /// 人物マスク（Apple Vision `VNGeneratePersonSegmentationRequest`）。
    #[serde(rename = "vision.person/1")]
    Person,
}

impl From<EditMlGeneratorDto> for MlGenerator {
    fn from(g: EditMlGeneratorDto) -> Self {
        match g {
            EditMlGeneratorDto::Foreground => Self::Foreground,
            EditMlGeneratorDto::Person => Self::Person,
        }
    }
}

/// 非破壊「背景を削除」（`edit_ml_remove_background`）の対象（M26 段 3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditMlRemoveBgTargetDto {
    /// キャンバスの背景（平坦写真またはレイヤー文書の最下層背景鎖）。
    Background,
    /// 指定レイヤー（`Image`・`Pixel`・`IsolatedGroup`）。
    Layer {
        /// 対象レイヤーのノード ID。
        node: u32,
    },
}

impl From<EditMlRemoveBgTargetDto> for MlRemoveBgTarget {
    fn from(t: EditMlRemoveBgTargetDto) -> Self {
        match t {
            EditMlRemoveBgTargetDto::Background => Self::Background,
            EditMlRemoveBgTargetDto::Layer { node } => Self::Layer(NodeId(node)),
        }
    }
}

/// `edit_ml_select` の戻り値（M26 段 3）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditMlSelectOutcomeDto {
    /// マスクを適用して選択範囲を更新した。
    Applied {
        /// 更新後の画面選択要約。
        selection: Box<EditSelectionDto>,
    },
    /// 被写体／人物が見つからなかった（文書・選択・台帳は無変更）。
    Empty {
        /// 利用者向けの日本語案内文。
        message: String,
    },
    /// 利用者操作またはセッション閉鎖により中止した。
    Canceled,
    /// 待機中に文書や選択範囲が変わったため未登録のまま破棄した。
    Superseded,
    /// 検証・予算・働き手エラー。
    Failed {
        /// エラー詳細。
        problem: EditProblemDto,
    },
}

impl From<MlSelectOutcome> for EditMlSelectOutcomeDto {
    fn from(o: MlSelectOutcome) -> Self {
        match o {
            MlSelectOutcome::Applied(s) => Self::Applied {
                selection: Box::new((*s).into()),
            },
            MlSelectOutcome::Empty { message } => Self::Empty { message },
            MlSelectOutcome::Canceled => Self::Canceled,
            MlSelectOutcome::Superseded => Self::Superseded,
            MlSelectOutcome::Failed(p) => Self::Failed { problem: p.into() },
        }
    }
}

/// `edit_ml_remove_background` および `edit_ml_regenerate_mask` の戻り値（M26 段 3）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditMlStepOutcomeDto {
    /// マスクを 1 手で適用し、最新の表示・文書差分を返した。
    Applied {
        /// 1 手適用後のステップ結果。
        result: Box<EditStepResultDto>,
    },
    /// 被写体／人物が見つからなかった（文書・台帳は無変更）。
    Empty {
        /// 利用者向けの日本語案内文。
        message: String,
    },
    /// 利用者操作またはセッション閉鎖により中止した。
    Canceled,
    /// 待機中に文書・対象レイヤー・ロック・入力が変わったため未登録のまま破棄した。
    Superseded,
    /// 検証・予算・働き手エラー。
    Failed {
        /// エラー詳細。
        problem: EditProblemDto,
    },
}

impl From<MlStepOutcome> for EditMlStepOutcomeDto {
    fn from(o: MlStepOutcome) -> Self {
        match o {
            MlStepOutcome::Applied(r) => Self::Applied {
                result: Box::new((*r).into()),
            },
            MlStepOutcome::Empty { message } => Self::Empty { message },
            MlStepOutcome::Canceled => Self::Canceled,
            MlStepOutcome::Superseded => Self::Superseded,
            MlStepOutcome::Failed(p) => Self::Failed { problem: p.into() },
        }
    }
}

/// 静止 1 コマ画像エディタで被写体または人物を検出し、画面選択範囲へ合成する（M26 段 3）。
#[tauri::command]
#[specta::specta]
pub async fn edit_ml_select(
    state: State<'_, AppState>,
    session: String,
    generator: EditMlGeneratorDto,
    combine: EditSelectionCombineDto,
    viewport: EditImageViewportDto,
) -> Result<EditMlSelectOutcomeDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp: ImageViewport = viewport.into();
        Ok(editor::ml_select(&env, &session, generator.into(), combine.into(), &vp)?.into())
    })
    .await
}

/// 背景または対応レイヤーへ `vision.foreground/1` による非破壊マスクを 1 手で適用する（M26 段 3）。
#[tauri::command]
#[specta::specta]
pub async fn edit_ml_remove_background(
    state: State<'_, AppState>,
    session: String,
    target: EditMlRemoveBgTargetDto,
    viewport: EditImageViewportDto,
) -> Result<EditMlStepOutcomeDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp = Viewport::Image(viewport.into());
        Ok(editor::ml_remove_background(&env, &session, target.into(), &vp)?.into())
    })
    .await
}

/// 単一 ML 根を持つレイヤーマスクを同じ生成器で現入力から再推論し、根の固定素材スロットだけを 1 手差し替える（M26 段 3）。
#[tauri::command]
#[specta::specta]
pub async fn edit_ml_regenerate_mask(
    state: State<'_, AppState>,
    session: String,
    layer: u32,
    viewport: EditImageViewportDto,
) -> Result<EditMlStepOutcomeDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp = Viewport::Image(viewport.into());
        Ok(editor::ml_regenerate_mask(&env, &session, NodeId(layer), &vp)?.into())
    })
    .await
}

/// 実行中の ML 働き手推論を中止する（M26 段 3）。
#[tauri::command]
#[specta::specta]
pub async fn edit_cancel_ml(state: State<'_, AppState>, session: String) -> Result<bool, AppError> {
    let Some(lib) = state.current() else {
        return Ok(false);
    };
    blocking(move || {
        let Ok(env) = EditorEnv::of(&lib) else {
            return Ok(false);
        };
        Ok(editor::cancel_ml(&env, &session))
    })
    .await
}

/// 保存のジョブを積む（確定した頭を保存する。`format` を渡すと先に出力の形式を変える手を確定する）。保存が待っている間は
/// Busy。
#[tauri::command]
#[specta::specta]
pub async fn edit_save(
    state: State<'_, AppState>,
    session: String,
    mode: EditSaveModeDto,
    format: Option<FormatChoice>,
) -> Result<EditSaveStartedDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::save(&env, &session, mode.into(), format)?.into())
    })
    .await
}

/// 終わっていない保存のジョブの向き。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "type"
)]
pub enum EditPendingSaveModeDto {
    Overwrite,
    /// 別名で保存（新しいアイテムの表示名）。
    SaveAs {
        title: String,
    },
    Revert,
}

/// 終わっていない保存のジョブ 1 件。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditPendingSaveDto {
    pub job: i64,
    pub item_id: i64,
    /// 保存しているアイテムの表示名（別名で保存では元にしたアイテム。行がなければ null）。
    pub item_title: Option<String>,
    pub mode: EditPendingSaveModeDto,
    pub state: JobStateDto,
    pub progress: Option<f64>,
    pub message: Option<String>,
}

impl From<PendingSave> for EditPendingSaveDto {
    fn from(p: PendingSave) -> Self {
        Self {
            job: p.job,
            item_id: p.item_id,
            item_title: p.item_title,
            mode: match p.mode {
                PendingSaveMode::Overwrite => EditPendingSaveModeDto::Overwrite,
                PendingSaveMode::SaveAs { title } => EditPendingSaveModeDto::SaveAs { title },
                PendingSaveMode::Revert => EditPendingSaveModeDto::Revert,
            },
            state: p.state.into(),
            progress: p.progress,
            message: p.message,
        }
    }
}

/// アイテムの版の一覧（版の順。まだ保存していなければ空）。
#[tauri::command]
#[specta::specta]
pub async fn edit_versions(
    state: State<'_, AppState>,
    item_id: i64,
) -> Result<Vec<EditVersionDto>, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let list = lib
            .library()
            .db()
            .read(|c| editor::version_list(c, item_id))?;
        Ok(list.into_iter().map(Into::into).collect())
    })
    .await
}

/// 終わっていない保存のジョブ（古い順。エディタを閉じたあとのカプセル・開き直したエディタの保存のボタン。ADR-189）。
#[tauri::command]
#[specta::specta]
pub async fn edit_pending_saves(
    state: State<'_, AppState>,
) -> Result<Vec<EditPendingSaveDto>, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let list = lib.library().db().read(pending_saves)?;
        Ok(list.into_iter().map(Into::into).collect())
    })
    .await
}

/// アイテムの下書きを捨てる（あったら真）。
#[tauri::command]
#[specta::specta]
pub async fn edit_draft_discard(
    state: State<'_, AppState>,
    item_id: i64,
) -> Result<bool, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::discard_draft(&env, item_id)?)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use kura_core::edit::editor::audio::spec::{SpecPortInfo, SpecRequest, SpecSide};
    use kura_core::edit::editor::audio::spec_average::{
        SpecAveragePhase, SpecAverageRequest, SpecAverageState, SpecAverageStatus,
        SpecAverageValues,
    };
    use kura_core::edit::editor::audio::spectro::{SpectroChannels, SpectroInfo, SpectroRequest};
    use kura_engine::audio::spec::SpecChannel;
    use serde_json::json;

    /// フロントが送る手の JSON を読める（手は kura-engine の `Edit`。種は文字列）。知らない種類・項目は断る。
    #[test]
    fn steps_are_read_from_the_front_json() {
        let steps: Vec<EditStepDto> = serde_json::from_value(json!([
            { "type": "commit", "mode": "step",
              "edit": { "type": "addNode", "at": 0, "op": "image.flip", "v": 1,
                        "params": { "axis": "vertical" }, "seed": null, "extraInputs": [] } },
            { "type": "preview", "edit": { "type": "setParam", "node": 1, "key": "axis", "value": "horizontal" } },
            { "type": "commitPreview", "mode": "merge" },
            { "type": "cancelPreview" },
            { "type": "undo" },
            { "type": "redo" },
            { "type": "seal" },
            { "type": "paint", "actions": [{ "type": "fill", "at": { "x": 1, "y": 2 },
                "color": { "rgba": [1, 2, 3, 255] }, "tolerance": 0, "connectivity": "four",
                "contiguous": true, "frame": 0 }] },
            { "type": "handle", "handle": { "type": "trim", "start": 5, "end": 900 }, "node": 3,
              "mode": "step" },
            { "type": "handle", "handle": { "type": "loop", "range": null }, "node": null,
              "mode": "preview" },
            { "type": "handle", "handle": { "type": "fadeOut", "start": 70 }, "mode": "merge" },
        ]))
        .unwrap();
        assert_eq!(steps.len(), 11);
        let steps: Vec<Step> = steps
            .into_iter()
            .map(TryInto::try_into)
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(matches!(
            &steps[0],
            Step::Commit {
                edit: Edit::AddNode { seed: None, .. },
                mode: CommitMode::Step
            }
        ));
        assert!(matches!(
            &steps[2],
            Step::CommitPreview {
                mode: CommitMode::Merge
            }
        ));
        assert!(matches!(
            &steps[7],
            Step::Paint {
                actions,
                target: PaintTarget::BackboneTail,
            } if actions.len() == 1
        ));
        assert_eq!(
            steps[8],
            Step::Handle {
                handle: Handle::Trim { start: 5, end: 900 },
                node: Some(NodeId(3)),
                mode: HandleMode::Commit(CommitMode::Step)
            }
        );
        assert_eq!(
            steps[9],
            Step::Handle {
                handle: Handle::Loop { range: None },
                node: None,
                mode: HandleMode::Preview
            }
        );
        assert_eq!(
            steps[10],
            Step::Handle {
                handle: Handle::FadeOut { start: 70 },
                node: None,
                mode: HandleMode::Commit(CommitMode::Merge)
            }
        );
        for bad in [
            json!({ "type": "jump" }),
            json!({ "type": "commit", "edit": { "type": "removeNode", "node": 1 } }),
            json!({ "type": "commit", "mode": "step", "edit": { "type": "removeNode", "node": 1, "x": 0 } }),
            json!({ "type": "paint", "actions": [], "extra": 0 }),
            json!({ "type": "handle", "handle": { "type": "trim", "start": 0 }, "mode": "step" }),
            json!({ "type": "handle", "handle": { "type": "fadeIn", "end": 1, "x": 0 }, "mode": "step" }),
            json!({ "type": "handle", "handle": { "type": "loop", "range": null }, "mode": "commit" }),
        ] {
            assert!(
                serde_json::from_value::<EditStepDto>(bad.clone()).is_err(),
                "{bad}"
            );
        }
        let vp: EditViewportDto = serde_json::from_value(json!({
            "type": "image", "frame": 0, "rect": { "x": -4, "y": 8, "w": 100, "h": 50 }, "scale": 0.5,
            "interacting": true, "focus": 3
        }))
        .unwrap();
        let Viewport::Image(vp) = Viewport::from(vp) else {
            panic!("画像のビューポートのはず");
        };
        assert_eq!(vp.rect, Some(IRect::new(-4, 8, 100, 50)));
        assert_eq!(vp.focus, Some(NodeId(3)));
        let vp: EditViewportDto = serde_json::from_value(json!({
            "type": "audio", "visible": { "start": 0, "end": 480000 },
            "spans": [{ "start": 65536, "end": 131072 }], "interacting": false, "focus": null, "work": true
        }))
        .unwrap();
        assert_eq!(
            Viewport::from(vp),
            Viewport::Audio(AudioViewport {
                visible: Some((0, 480_000)),
                spans: vec![(65_536, 131_072)],
                interacting: false,
                focus: None,
                work: true,
                spec: Vec::new(),
                spectro: None,
                audition: None,
                dynamics: None,
            })
        );
        // 圧縮量の段の頼み（M18 段 5）：ノード・幅・作り始める所。知らない項目は拒む
        let vp: EditViewportDto = serde_json::from_value(json!({
            "type": "audio", "visible": null, "spans": [], "interacting": false, "focus": null, "work": true,
            "dynamics": { "node": 3, "width": 800, "anchor": 4800 }
        }))
        .unwrap();
        let Viewport::Audio(a) = Viewport::from(vp) else {
            panic!("音声の頼みではありません");
        };
        assert_eq!(
            a.dynamics,
            Some(kura_core::edit::editor::audio::dynamics::DynamicsRequest {
                node: NodeId(3),
                width: 800,
                anchor: Some(4_800),
            })
        );
        assert!(
            serde_json::from_value::<EditViewportDto>(json!({
                "type": "audio", "visible": null, "spans": [], "interacting": false, "focus": null,
                "work": true, "dynamics": { "node": 3, "width": 800, "anchor": null, "x": 1 }
            }))
            .is_err()
        );
        // 試聴の頼み（M17 段 6）：外すノードと区間。知らない項目は拒む
        let vp: EditViewportDto = serde_json::from_value(json!({
            "type": "audio", "visible": null, "spans": [], "interacting": false, "focus": null, "work": false,
            "audition": { "bypass": 4, "spans": [{ "start": 0, "end": 65536 }] }
        }))
        .unwrap();
        let Viewport::Audio(a) = Viewport::from(vp) else {
            panic!("音声の頼みではありません");
        };
        assert_eq!(
            a.audition,
            Some(kura_core::edit::editor::audio::audition::AuditionRequest {
                bypass: NodeId(4),
                spans: vec![(0, 65_536)],
            })
        );
        assert!(
            serde_json::from_value::<EditViewportDto>(json!({
                "type": "audio", "visible": null, "spans": [], "interacting": false, "focus": null, "work": false,
                "audition": { "bypass": 4, "spans": [], "solo": 1 }
            }))
            .is_err()
        );
        // スペクトルの頼み（M17 段 4）
        let vp: EditViewportDto = serde_json::from_value(json!({
            "type": "audio", "visible": null, "spans": [], "interacting": false, "focus": null, "work": false,
            "spec": [
                { "node": null, "side": "output", "channel": { "type": "sum" }, "spans": [{ "start": 5, "end": 9 }] },
                { "node": 3, "side": "input", "channel": { "type": "index", "index": 1 }, "spans": [] }
            ]
        }))
        .unwrap();
        let Viewport::Audio(a) = Viewport::from(vp) else {
            panic!("音声の頼みではありません");
        };
        assert_eq!(
            a.spec,
            vec![
                SpecRequest {
                    node: None,
                    side: SpecSide::Output,
                    channel: SpecChannel::Sum,
                    spans: vec![(5, 9)],
                },
                SpecRequest {
                    node: Some(NodeId(3)),
                    side: SpecSide::Input,
                    channel: SpecChannel::Index(1),
                    spans: Vec::new(),
                },
            ]
        );
        for bad in [
            json!({ "node": null, "side": "output", "channel": { "type": "index" }, "spans": [] }),
            json!({ "node": null, "side": "after", "channel": { "type": "sum" }, "spans": [] }),
            json!({ "node": null, "side": "output", "channel": { "type": "sum", "x": 1 }, "spans": [] }),
            json!({ "node": null, "side": "output", "channel": { "type": "sum" }, "spans": [], "x": 1 }),
        ] {
            assert!(
                serde_json::from_value::<EditSpecRequestDto>(bad.clone()).is_err(),
                "{bad}"
            );
        }
        // スペクトログラムの頼み（M17 段 8）
        let vp: EditViewportDto = serde_json::from_value(json!({
            "type": "audio", "visible": { "start": 0, "end": 480000 }, "spans": [], "interacting": false,
            "focus": null, "work": true,
            "spectro": { "node": 2, "side": "input", "channels": { "type": "one", "channel": { "type": "mid" } },
                         "width": 1200, "anchor": 96000 }
        }))
        .unwrap();
        let Viewport::Audio(a) = Viewport::from(vp) else {
            panic!("音声の頼みではありません");
        };
        assert_eq!(
            a.spectro,
            Some(SpectroRequest {
                node: Some(NodeId(2)),
                side: SpecSide::Input,
                channels: SpectroChannels::One(SpecChannel::Mid),
                width: 1200,
                anchor: Some(96_000),
            })
        );
        let split: EditSpectroRequestDto = serde_json::from_value(json!({
            "node": null, "side": "output", "channels": { "type": "split" }, "width": 0, "anchor": null
        }))
        .unwrap();
        assert_eq!(split.channels, EditSpectroChannelsDto::Split {});
        for bad in [
            json!({ "node": null, "side": "output", "channels": { "type": "split", "x": 1 }, "width": 1, "anchor": null }),
            json!({ "node": null, "side": "output", "channels": { "type": "one" }, "width": 1, "anchor": null }),
            json!({ "node": null, "side": "output", "channels": { "type": "split" }, "width": -1, "anchor": null }),
            json!({ "node": null, "side": "output", "channels": { "type": "split" }, "width": 1, "anchor": null, "x": 0 }),
        ] {
            assert!(
                serde_json::from_value::<EditSpectroRequestDto>(bad.clone()).is_err(),
                "{bad}"
            );
        }
        let avg: EditSpecAverageRequestDto = serde_json::from_value(json!({
            "node": null, "side": "output", "channel": { "type": "mid" }, "start": 10, "end": 20
        }))
        .unwrap();
        assert_eq!(
            SpecAverageRequest::from(avg),
            SpecAverageRequest {
                node: None,
                side: SpecSide::Output,
                channel: SpecChannel::Mid,
                start: 10,
                end: 20,
            }
        );
        assert_eq!(
            serde_json::to_value(EditSpecAverageDto::from(SpecAverageState::Ready(
                SpecAverageValues {
                    frames: 3,
                    mean: vec![-6.5],
                    max: vec![-1.0],
                }
            )))
            .unwrap(),
            json!({ "type": "ready", "frames": 3, "mean": [-6.5], "max": [-1.0] })
        );
        assert_eq!(
            serde_json::to_value(EditSpecAverageDto::from(SpecAverageState::Measuring {
                progress: 0.5
            }))
            .unwrap(),
            json!({ "type": "measuring", "progress": 0.5 })
        );
        for bad in [
            json!({ "frame": 0, "rect": null, "scale": 1.0, "interacting": false, "focus": null }),
            json!({ "type": "image", "frame": 0, "rect": null, "scale": 1.0, "interacting": false,
                    "focus": null, "extra": 1 }),
            json!({ "type": "audio", "visible": null, "spans": [{ "start": 0, "end": 1, "x": 0 }],
                    "interacting": false, "focus": null, "work": false }),
            json!({ "type": "video" }),
        ] {
            assert!(
                serde_json::from_value::<EditViewportDto>(bad.clone()).is_err(),
                "{bad}"
            );
        }
        let mode: EditSaveModeDto =
            serde_json::from_value(json!({ "type": "saveAs", "title": "写し", "stem": "copy" }))
                .unwrap();
        assert_eq!(
            SaveMode::from(mode),
            SaveMode::SaveAs {
                title: "写し".into(),
                stem: "copy".into()
            }
        );
    }

    /// 結果の JSON の形（camelCase・`type` で分ける）。
    #[test]
    fn results_serialize_for_the_front() {
        let out = StepOutcome {
            status: Status {
                rev: 3,
                head: 3,
                provisional: false,
                can_undo: true,
                can_redo: false,
                dirty: true,
                saving: None,
                needs_reopen: false,
            },
            created: vec![NodeId(2)],
            rejected: Some(Rejected {
                index: 1,
                problem: Problem {
                    code: ProblemCode::Invalid,
                    message: "x".into(),
                    issues: vec![
                        Issue::error(kura_engine::IssueCode::OutOfRange, "y").param("axis"),
                    ],
                },
            }),
            doc: DocDelta {
                base: Some(2),
                order: vec![NodeId(2)],
                nodes: Vec::new(),
                outputs: None,
            },
            view: ViewOutcome::Shown(ViewInfo::Image(Box::new(ImageViewInfo {
                rev: 3,
                level: 1,
                fallback: None,
                full: (600, 400),
                canvas: (300, 200),
                frames: vec![FrameInfo {
                    index: 0,
                    rect: IRect::new(0, 0, 300, 200),
                    duration_ms: None,
                }],
                format: Some("rgba8".into()),
                color_space: DisplayColorSpace::Srgb,
                unmanaged_color_profile: None,
                nodes: Vec::new(),
                layers: None,
                space_reset: false,
                tile: 256,
                changed: ChangedTiles::Tiles(vec![(0, vec![[1, 0]])]),
                meta_changed: false,
                warnings: Vec::new(),
                drawn_nodes: 2,
                ms: 1.5,
            }))),
            notices: Vec::new(),
            selection: None,
        };
        // 開いた結果は元のファイルの形式を持つ（`originalFormat`。画素の形式 `source.format` とは別）
        let opened = serde_json::to_value(EditOpenedDto::from(Opened {
            session: "aa01".into(),
            item_id: 7,
            base_version: 1,
            source: SourceInfo {
                kind: "image",
                width: 600,
                height: 400,
                frames: None,
                format: Some("rgba8".into()),
                audio: None,
            },
            original_format: "heic".into(),
            pixel_art: false,
            draft: kura_core::edit::editor::DraftInfo {
                exists: false,
                fresh: true,
                updated_at: None,
                opened: false,
            },
            outcome: out.clone(),
            recipe: None,
            layers_unfolded: false,
            layer_import_warnings: Vec::new(),
        }))
        .unwrap();
        assert_eq!(opened["originalFormat"], json!("heic"));
        assert_eq!(opened["source"]["format"], json!("rgba8"));
        let json = serde_json::to_value(EditStepResultDto::from(out)).unwrap();
        assert_eq!(json["status"]["canUndo"], json!(true));
        assert_eq!(json["status"]["needsReopen"], json!(false));
        assert_eq!(json["created"], json!([2]));
        assert_eq!(json["rejected"]["problem"]["code"], json!("Invalid"));
        assert_eq!(
            json["rejected"]["problem"]["issues"][0]["param"],
            json!("axis")
        );
        assert_eq!(json["view"]["type"], json!("shown"));
        assert_eq!(json["view"]["view"]["type"], json!("image"));
        assert_eq!(json["view"]["view"]["fullWidth"], json!(600));
        assert_eq!(
            json["view"]["view"]["changed"],
            json!({ "type": "tiles", "frames": [{ "frame": 0, "tiles": [[1, 0]] }] })
        );
        assert_eq!(
            serde_json::to_value(EditViewOutcomeDto::from(ViewOutcome::Superseded)).unwrap(),
            json!({ "type": "superseded" })
        );
        // 音声の表示
        let audio = EditViewOutcomeDto::from(ViewOutcome::Shown(ViewInfo::Audio(Box::new(
            AudioViewInfo {
                rev: 4,
                rate: 48_000,
                channels: 2,
                frames: 96_000,
                loop_range: Some((10, 90_000)),
                markers: vec![(5, "a".into())],
                samples_id: "0123456789abcdef".into(),
                changed: ChangedSpans::Spans(vec![(0, 65_536)]),
                meta_changed: false,
                valid: vec![(0, 96_000)],
                peaks: PeaksInfo {
                    rev: Some(3),
                    rate: 48_000,
                    channels: 2,
                    frames: 96_000,
                    bins: vec![256, 1_024],
                    tile_bins: 1_024,
                    changed: ChangedSpans::All,
                    pending: true,
                },
                source_map: Some(vec![SourcePiece {
                    out_start: 0,
                    out_end: 96_000,
                    in_start: 100,
                    in_rate: 48_000,
                    out_rate: 48_000,
                }]),
                nodes: vec![AudioNodeView {
                    id: NodeId(2),
                    op: "audio.fade".into(),
                    enabled: true,
                    in_rate: 48_000,
                    in_frames: 96_000,
                    in_channels: 2,
                    marks: Some(Marks::Fade {
                        in_start: Some(-5),
                        in_end: Some(10),
                        out_start: None,
                        out_end: None,
                    }),
                }],
                loudness: LoudnessState::Ready {
                    samples_id: "0123456789abcdef".into(),
                    values: LoudnessValues {
                        loudness: Some(-14.25),
                        loudness_reason: None,
                        loudness_range: None,
                        true_peak: Some(-1.0),
                        sample_peak: Some(-1.5),
                    },
                },
                work: true,
                work_stalled: true,
                warnings: Vec::new(),
                drawn_nodes: 1,
                ms: 2.0,
                solving: Some(0.25),
                spec: vec![SpecPortInfo {
                    node: None,
                    side: SpecSide::Output,
                    channel: SpecChannel::Side,
                    key: "00112233445566778899aabbccddeeff".into(),
                    rate: 48_000,
                    frames: 96_000,
                    n: 4096,
                    hop: 1024,
                    bands: 491,
                    map: Vec::new(),
                    max_chunks: 135,
                    ready: vec![(0, 2)],
                    pending: false,
                }],
                spectro: Some(SpectroInfo {
                    node: Some(NodeId(2)),
                    side: SpecSide::Input,
                    port_channels: 2,
                    channels: vec![SpecChannel::Index(0), SpecChannel::Index(1)],
                    key: "00112233445566778899aabbccddeeff".into(),
                    rate: 48_000,
                    frames: 96_000,
                    n: 4096,
                    hop: 1024,
                    bands: 491,
                    map: Vec::new(),
                    level: 2,
                    per_column: 16,
                    ready: vec![(0, 1)],
                    pending: true,
                    wanted: 2,
                    built: 1,
                }),
                dynamics: Some(kura_core::edit::editor::audio::dynamics::DynamicsInfo {
                    node: NodeId(3),
                    key: "00112233445566778899aabbccddeeff".into(),
                    rate: 48_000,
                    frames: 96_000,
                    in_channels: 2,
                    out_channels: 2,
                    layout: vec![
                        kura_engine::op::SeriesSlot {
                            band: None,
                            signal: kura_engine::op::SeriesSignal::Mid,
                            active: true,
                        },
                        kura_engine::op::SeriesSlot {
                            band: Some(4),
                            signal: kura_engine::op::SeriesSignal::Channel(1),
                            active: false,
                        },
                    ],
                    map: Vec::new(),
                    bin: 1_024,
                    ready: vec![(0, 1)],
                    fine: Vec::new(),
                    pending: true,
                    extent: Some((-650, 120)),
                    complete: false,
                }),
                spec_average: vec![SpecAverageStatus {
                    request: SpecAverageRequest {
                        node: None,
                        side: SpecSide::Output,
                        channel: SpecChannel::Index(0),
                        start: 0,
                        end: 100,
                    },
                    key: "00112233445566778899aabbccddeeff".into(),
                    phase: SpecAveragePhase::Measuring { progress: 0.25 },
                }],
                audition_id: "fedcba9876543210".into(),
                audition: Some(kura_core::edit::editor::audio::audition::AuditionInfo {
                    node: NodeId(3),
                    phase: kura_core::edit::editor::audio::audition::AuditionPhase::Solving(0.5),
                    valid: vec![(0, 65_536)],
                    loudness: LoudnessState::Idle,
                }),
                input_loudness: LoudnessState::Idle,
            },
        ))));
        let json = serde_json::to_value(audio).unwrap();
        assert_eq!(json["view"]["type"], json!("audio"));
        assert_eq!(json["view"]["loop"], json!({ "start": 10, "end": 90000 }));
        assert_eq!(json["view"]["solving"], json!(0.25));
        assert_eq!(
            json["view"]["spec"],
            json!([{ "node": null, "side": "output", "channel": { "type": "side" },
                     "key": "00112233445566778899aabbccddeeff", "rate": 48000, "frames": 96000, "n": 4096,
                     "hop": 1024, "bands": 491, "map": [], "maxChunks": 135, "ready": [{ "start": 0, "end": 2 }],
                     "pending": false }])
        );
        assert_eq!(
            json["view"]["spectro"],
            json!({ "node": 2, "side": "input", "portChannels": 2,
                    "channels": [{ "type": "index", "index": 0 }, { "type": "index", "index": 1 }],
                    "key": "00112233445566778899aabbccddeeff", "rate": 48000, "frames": 96000, "n": 4096,
                    "hop": 1024, "bands": 491, "map": [], "level": 2, "perColumn": 16,
                    "ready": [{ "start": 0, "end": 1 }], "pending": true, "wanted": 2, "built": 1 })
        );
        assert_eq!(
            json["view"]["dynamics"],
            json!({ "node": 3, "key": "00112233445566778899aabbccddeeff", "rate": 48000, "frames": 96000,
                    "inChannels": 2, "outChannels": 2,
                    "layout": [
                        { "band": null, "signal": { "type": "mid" }, "active": true },
                        { "band": 4, "signal": { "type": "channel", "index": 1 }, "active": false }
                    ],
                    "map": [], "bin": 1024, "ready": [{ "start": 0, "end": 1 }], "fine": [], "pending": true,
                    "extent": { "low": -650, "high": 120 }, "complete": false })
        );
        assert_eq!(
            json["view"]["specAverage"],
            json!([{ "request": { "node": null, "side": "output", "channel": { "type": "index", "index": 0 },
                                  "start": 0, "end": 100 },
                     "key": "00112233445566778899aabbccddeeff",
                     "phase": { "type": "measuring", "progress": 0.25 } }])
        );
        assert_eq!(json["view"]["samplesId"], json!("0123456789abcdef"));
        assert_eq!(json["view"]["auditionId"], json!("fedcba9876543210"));
        assert_eq!(
            json["view"]["audition"],
            json!({ "node": 3, "phase": { "type": "solving", "progress": 0.5 },
                    "valid": [{ "start": 0, "end": 65536 }], "loudness": { "type": "idle" } })
        );
        assert_eq!(json["view"]["workStalled"], json!(true));
        assert_eq!(
            json["view"]["changed"],
            json!({ "type": "spans", "spans": [{ "start": 0, "end": 65536 }] })
        );
        assert_eq!(json["view"]["markers"], json!([{ "pos": 5, "name": "a" }]));
        assert_eq!(json["view"]["valid"], json!([{ "start": 0, "end": 96000 }]));
        assert_eq!(json["view"]["work"], json!(true));
        assert_eq!(json["view"]["peaks"]["tileBins"], json!(1024));
        assert_eq!(json["view"]["peaks"]["changed"], json!({ "type": "all" }));
        assert_eq!(
            json["view"]["sourceMap"],
            json!([{ "outStart": 0, "outEnd": 96000, "inStart": 100, "inRate": 48000, "outRate": 48000 }])
        );
        assert_eq!(
            json["view"]["nodes"][0]["marks"],
            json!({ "type": "fade", "inStart": -5, "inEnd": 10, "outStart": null, "outEnd": null })
        );
        assert_eq!(json["view"]["nodes"][0]["inFrames"], json!(96000));
        assert_eq!(json["view"]["nodes"][0]["inChannels"], json!(2));
        // イコライザの範囲と既定（EQ_LIMITS）
        assert_eq!(
            serde_json::to_value(eq_limits()).unwrap(),
            json!({ "maxBands": 24, "maxSections": 48, "freqMin": 10.0, "freqMax": 30000.0,
                    "nyquistGuard": 0.49, "gainMax": 30.0, "qMin": 0.1, "qMax": 40.0, "shelfQMax": 4.0,
                    "defaultQ": std::f64::consts::FRAC_1_SQRT_2, "slopes": [6, 12, 18, 24, 36, 48, 72, 96],
                    "defaultSlope": 12,
                    "dynamic": { "thresholdMin": -60.0, "thresholdMax": 0.0, "rangeMax": 30.0,
                        "attackMin": 0.1, "attackMax": 250.0, "releaseMin": 10.0, "releaseMax": 2500.0,
                        "ratioMin": 1.0, "ratioMax": 100.0, "defaultThreshold": -24.0, "defaultRange": -6.0,
                        "defaultAttack": 10.0, "defaultRelease": 150.0, "defaultRatio": 4.0 } })
        );
        assert_eq!(
            json["view"]["loudness"],
            json!({ "type": "ready", "samplesId": "0123456789abcdef", "loudness": {
                "loudness": -14.25, "loudnessReason": null, "loudnessRange": null,
                "truePeak": -1.0, "samplePeak": -1.5 } })
        );
        assert_eq!(
            serde_json::to_value(EditLoudnessStateDto::from(LoudnessState::Measuring {
                samples_id: "ab".into(),
                progress: 0.5
            }))
            .unwrap(),
            json!({ "type": "measuring", "samplesId": "ab", "progress": 0.5 })
        );
        let source = EditSourceDto::from(SourceInfo {
            kind: "audio",
            width: 0,
            height: 0,
            frames: None,
            format: None,
            audio: Some(AudioSourceInfo {
                rate: 44_100,
                channels: 1,
                frames: 10,
                bits: Some(16),
                float: false,
                loop_range: None,
                decoder: "wav-rs-dec/1".into(),
                lazy: true,
            }),
        });
        let json = serde_json::to_value(source).unwrap();
        assert_eq!(json["audio"]["loop"], json!(null));
        assert_eq!(json["audio"]["lazy"], json!(true));
    }

    /// 書ける形式の一覧の JSON の形（camelCase。保存できるものは形式の表の値。今の出力の形式と、書けない理由の道具）。
    #[test]
    fn formats_serialize_for_the_front() {
        use kura_core::edit::editor::formats::formats_for;
        use kura_engine::codec::CodecSet;
        let shape = kura_engine::Shape::Audio {
            rate: 44_100,
            channels: 2,
            frames: kura_engine::Dim::Exact(1_000),
        };
        let dto: EditFormatsDto =
            formats_for(&CodecSet::pinned(), &FormatChoice::Keep, "mp3", &shape).into();
        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["fallback"], json!("ogg"));
        assert_eq!(json["current"], json!("mp3"));
        let rows = json["formats"].as_array().unwrap();
        let row = |id: &str| rows.iter().find(|r| r["format"] == id).unwrap().clone();
        assert_eq!(
            row("mp3"),
            json!({
                "format": "mp3",
                "ext": "mp3",
                "available": false,
                "missingTool": "ffmpeg",
                "lossless": false,
                "loopPoints": false,
                "markers": false,
                "highBitDepth": false,
            })
        );
        assert_eq!(
            row("flac"),
            json!({
                "format": "flac",
                "ext": "flac",
                "available": true,
                "missingTool": null,
                "lossless": true,
                "loopPoints": true,
                "markers": false,
                "highBitDepth": true,
            })
        );
    }

    /// エディタのエラーは画面で分ける code にする。
    #[test]
    fn editor_errors_map_to_codes() {
        for (err, code) in [
            (EditorError::NoSession, AppErrorCode::NotFound),
            (EditorError::TooLarge("x".into()), AppErrorCode::TooLarge),
            (EditorError::Busy("x".into()), AppErrorCode::Busy),
            (
                EditorError::SavePending { job: 9 },
                AppErrorCode::SavePending,
            ),
            (
                EditorError::ToolMissing("ffmpeg".into()),
                AppErrorCode::ToolMissing,
            ),
            (
                EditorError::Invalid {
                    message: "x".into(),
                    issues: Vec::new(),
                },
                AppErrorCode::Invalid,
            ),
            (EditorError::Mismatch("x".into()), AppErrorCode::Conflict),
            (
                EditorError::FormatUnavailable {
                    format: "mp3".into(),
                    fallback: Some("ogg".into()),
                },
                AppErrorCode::FormatUnavailable,
            ),
            (
                EditorError::Core(kura_core::CoreError::NotFound("x".into())),
                AppErrorCode::NotFound,
            ),
        ] {
            assert_eq!(AppError::from(err).code, code);
        }
    }

    /// 操作のカタログ：今の版の操作が入り、引数の記述に表示の条件がある。
    #[test]
    fn the_catalog_lists_current_ops_with_visibility() {
        let ops = edit_ops();
        let json = serde_json::to_value(&ops).unwrap();
        let convert = json
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["id"] == "image.convert")
            .unwrap();
        assert_eq!(
            convert["schema"]["params"][1]["visible"],
            json!({ "key": "format", "values": ["indexed8"] })
        );
        assert!(ops.iter().any(|o| o.id == "paint.actions"));
    }

    /// M21 段 4：選択操作 DTO・適用 `EditStepDto`・`EditNodeDto.inputs`・`EditSelectionDto` の JSON 形。
    #[test]
    fn selection_dtos_and_new_steps_deserialize_and_serialize() {
        let ops: Vec<EditSelectionOpDto> = serde_json::from_value(json!([
            {
                "type": "shape",
                "kind": "rect",
                "rect": { "x": 256, "y": 512, "w": 2560, "h": 1280 },
                "combine": "add"
            },
            {
                "type": "shape",
                "kind": "path",
                "path": [[[0, 0], [2560, 0], [1280, 2560]]],
                "fillRule": "evenodd",
                "antialias": false
            },
            {
                "type": "wand",
                "at": { "x": 10, "y": 20 },
                "tolerance": 32,
                "connectivity": "eight",
                "contiguous": false
            },
            {
                "type": "colorRange",
                "color": [10, 20, 30],
                "tolerance": 24,
                "softness": 12
            },
            { "type": "refine", "morph": -3, "feather": 2.5, "invert": true, "preview": true },
            { "type": "commitPreview" },
            { "type": "cancelPreview" },
            { "type": "selectAll" },
            { "type": "invert" },
            { "type": "clear" },
            { "type": "undo" },
            { "type": "redo" },
            { "type": "loadFromNode", "node": 5, "combine": "intersect" },
            { "type": "view" }
        ]))
        .unwrap();
        assert_eq!(ops.len(), 14);
        assert!(matches!(
            SelectionOp::from(ops[4].clone()),
            SelectionOp::Refine {
                morph: -3,
                invert: true,
                preview: true,
                ..
            }
        ));

        let steps: Vec<EditStepDto> = serde_json::from_value(json!([
            { "type": "applySelectionAdjust", "op": "adjust.exposure", "v": 1, "params": { "ev": 0.5 }, "at": 0 },
            { "type": "applySelectionFill", "color": [255, 0, 0, 255], "opacity": 0.8, "blend": "replace" },
            { "type": "applySelectionErase", "opacity": 1.0 },
            { "type": "applySelectionCrop" },
            { "type": "paintNodeMask", "node": 4, "actions": [] },
            { "type": "removeNodeMask", "node": 4 },
            { "type": "unifiedUndo" },
            { "type": "unifiedRedo" }
        ]))
        .unwrap();
        assert_eq!(steps.len(), 8);
        assert!(matches!(
            Step::try_from(steps[0].clone()).unwrap(),
            Step::ApplySelectionAdjust { at: Some(0), .. }
        ));
        assert!(matches!(
            Step::try_from(steps[6].clone()).unwrap(),
            Step::UnifiedUndo
        ));

        let node_json = serde_json::to_value(EditNodeDto::from(NodeSummary {
            id: NodeId(3),
            op: "layer.blend".into(),
            v: 2,
            enabled: true,
            inputs: vec![
                PortRef::Input {
                    id: kura_engine::doc::InputId(0),
                },
                PortRef::Node { id: NodeId(2) },
                PortRef::Node { id: NodeId(1) },
            ],
            params: json!({}),
            log: None,
            meta: None,
        }))
        .unwrap();
        assert_eq!(
            node_json["inputs"],
            json!([
                { "from": "input", "id": 0 },
                { "from": "node", "id": 2 },
                { "from": "node", "id": 1 }
            ])
        );

        let sel_json = serde_json::to_value(EditSelectionResultDto::from(
            SelectionOpOutcome::Shown(Box::new(SelectionSummary {
                active: true,
                provisional: false,
                generation: 7,
                level: 2,
                full: (6000, 4000),
                canvas: (1500, 1000),
                tile: 256,
                bounds: Some(IRect::new(10, 20, 300, 400)),
                tiles: vec![[0, 0], [1, 0]],
                empty: false,
                refine: SelectionRefineSummary {
                    morph: 2,
                    feather: 4.5,
                    invert: false,
                },
                can_undo: true,
                can_redo: false,
                unified_can_undo: true,
                unified_can_redo: false,
            })),
        ))
        .unwrap();
        assert_eq!(sel_json["type"], json!("shown"));
        assert_eq!(sel_json["selection"]["gen"], json!(7));
        assert_eq!(sel_json["selection"]["fullWidth"], json!(6000));
        assert_eq!(sel_json["selection"]["unifiedCanUndo"], json!(true));
    }

    /// M22 段 2 のレイヤー `EditStepDto`・`EditLayerTreeDto`・`EditLayerThumbResultDto` の JSON 変換。
    #[test]
    fn layer_steps_and_dtos_round_trip() {
        let steps: Vec<EditStepDto> = serde_json::from_value(json!([
            { "type": "addPixelLayer", "name": "線画" },
            { "type": "addImageLayer", "itemId": 42, "target": { "type": "group", "node": 3 }, "at": 0, "offset": { "x": 10, "y": -5 } },
            { "type": "addAdjustmentLayer", "op": "adjust.exposure", "v": 1, "params": { "ev": 0.5 }, "attachSelection": true },
            { "type": "addGroupLayer", "passThrough": false, "name": "背景群" },
            { "type": "moveLayer", "layer": 4, "target": { "type": "clip", "node": 2 }, "at": 0 },
            { "type": "groupLayers", "layers": [2, 3], "passThrough": true },
            { "type": "ungroupLayer", "layer": 5 },
            { "type": "setLayerClipped", "layer": 4, "clipped": true },
            { "type": "setLayerMeta", "layer": 2, "name": "空", "locked": true },
            { "type": "setLayerMeta", "layer": 2, "clearName": true },
            { "type": "setLayerVisible", "layer": 2, "visible": false },
            { "type": "setLayerBlend", "layer": 2, "mode": "softLight", "opacity": 0.75, "commitMode": "preview" },
            { "type": "setLayerBlend", "layer": 5, "mode": "passThrough" },
            { "type": "addLayerMask", "layer": 2, "init": "revealAll" },
            { "type": "removeLayerMask", "layer": 2 },
            { "type": "setLayerTransform", "layer": 2, "offset": { "x": 12, "y": 34 }, "resize": { "width": 200, "height": 100, "interpolation": "nearest" }, "commitMode": "merge" },
            { "type": "paint", "actions": [], "targetLayer": 2 },
            { "type": "mergeDown", "layer": 3 },
            { "type": "mergeLayers", "layers": [2, 3] },
            { "type": "flattenLayers" },
            { "type": "removeLayer", "layer": 2 },
            { "type": "duplicateLayer", "layer": 2 }
        ]))
        .unwrap();
        let converted: Vec<Step> = steps
            .into_iter()
            .map(TryInto::try_into)
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(converted.len(), 22);
        assert!(matches!(
            &converted[8],
            Step::SetLayerMeta {
                layer: NodeId(2),
                name: Some(Some(n)),
                locked: Some(true),
            } if n == "空"
        ));
        assert!(matches!(
            &converted[9],
            Step::SetLayerMeta {
                layer: NodeId(2),
                name: Some(None),
                locked: None,
            }
        ));
        assert!(matches!(
            &converted[11],
            Step::SetLayerBlend {
                layer: NodeId(2),
                mode: Some(LayerMode::Blend(LayerBlendMode::SoftLight)),
                opacity: Some(op),
                commit_mode: HandleMode::Preview,
            } if (*op - 0.75).abs() < 1e-12
        ));
        assert!(matches!(
            &converted[12],
            Step::SetLayerBlend {
                layer: NodeId(5),
                mode: Some(LayerMode::PassThrough),
                opacity: None,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }
        ));
        assert!(matches!(
            &converted[16],
            Step::Paint {
                target: PaintTarget::Layer(NodeId(2)),
                ..
            }
        ));

        let thumb_json = serde_json::to_value(EditLayerThumbResultDto::from(
            LayerThumbOutcome::Shown(Box::new(LayerThumbInfo {
                key: "0123456789abcdef".into(),
                rev: 4,
                node: NodeId(9),
                level: 3,
                full: (6000, 4000),
                canvas: (750, 500),
                tile: 256,
                tiles: vec![[0, 0]],
                empty: false,
                color_space: DisplayColorSpace::DisplayP3,
                ms: 1.2,
            })),
        ))
        .unwrap();
        assert_eq!(thumb_json["type"], json!("shown"));
        assert_eq!(thumb_json["thumb"]["key"], json!("0123456789abcdef"));
        assert_eq!(thumb_json["thumb"]["colorSpace"], json!("display-p3"));

        let psd_json = serde_json::to_value(EditPsdExportedDto::from(editor::PsdExportResult {
            path: std::path::PathBuf::from("/tmp/out.psd"),
            size_bytes: 12345,
            width: 1920,
            height: 1080,
            depth: 16,
            layer_count: 8,
        }))
        .unwrap();
        assert_eq!(psd_json["path"], json!("/tmp/out.psd"));
        assert_eq!(psd_json["sizeBytes"], json!(12345));
        assert_eq!(psd_json["depth"], json!(16));
        assert_eq!(psd_json["layerCount"], json!(8));
    }

    /// M23 段 4：`EditPaintTargetDto`・`EditStepDto::{Paint, PaintStream}`・同時指定拒否・`EditLayerTreeDto` 新規項目の変換。
    #[test]
    fn m23_stage4_paint_target_stream_and_layer_tree_dtos() {
        let ok_steps: Vec<EditStepDto> = serde_json::from_value(json!([
            { "type": "paint", "actions": [] },
            { "type": "paint", "actions": [], "targetLayer": 7 },
            { "type": "paint", "actions": [], "target": { "type": "backboneTail" } },
            { "type": "paint", "actions": [], "target": { "type": "background" } },
            { "type": "paint", "actions": [], "target": { "type": "layer", "node": 9 } },
            { "type": "paintStream", "actions": [] },
            { "type": "paintStream", "actions": [], "target": { "type": "background" } },
            { "type": "paintStream", "actions": [], "target": { "type": "layer", "node": 11 } },
        ]))
        .unwrap();
        let converted: Vec<Step> = ok_steps
            .into_iter()
            .map(TryInto::try_into)
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(matches!(
            converted[0],
            Step::Paint {
                target: PaintTarget::BackboneTail,
                ..
            }
        ));
        assert!(matches!(
            converted[1],
            Step::Paint {
                target: PaintTarget::Layer(NodeId(7)),
                ..
            }
        ));
        assert!(matches!(
            converted[2],
            Step::Paint {
                target: PaintTarget::BackboneTail,
                ..
            }
        ));
        assert!(matches!(
            converted[3],
            Step::Paint {
                target: PaintTarget::Background,
                ..
            }
        ));
        assert!(matches!(
            converted[4],
            Step::Paint {
                target: PaintTarget::Layer(NodeId(9)),
                ..
            }
        ));
        assert!(matches!(
            converted[5],
            Step::PaintStream {
                target: PaintTarget::BackboneTail,
                ..
            }
        ));
        assert!(matches!(
            converted[6],
            Step::PaintStream {
                target: PaintTarget::Background,
                ..
            }
        ));
        assert!(matches!(
            converted[7],
            Step::PaintStream {
                target: PaintTarget::Layer(NodeId(11)),
                ..
            }
        ));

        // target と targetLayer の同時指定は Invalid で拒否
        let conflict: EditStepDto = serde_json::from_value(json!({
            "type": "paint",
            "actions": [],
            "targetLayer": 2,
            "target": { "type": "background" }
        }))
        .unwrap();
        let err = Step::try_from(conflict).unwrap_err();
        assert_eq!(err.code, AppErrorCode::Invalid);

        // 単位変種への未知項目も deny_unknown_fields で拒否
        assert!(
            serde_json::from_value::<EditPaintTargetDto>(json!({
                "type": "background",
                "extra": 1
            }))
            .is_err()
        );

        let tree_json = serde_json::to_value(EditLayerTreeDto::from(LayerTree {
            root_input: PortRef::Input {
                id: kura_engine::doc::InputId(0),
            },
            root_paint_node: Some(NodeId(4)),
            root_transform_node: None,
            root_warp_node: None,
            root_liquify_node: None,
            root_has_alpha: false,
            root_format: Some("rgb8".into()),
            canvas: (1920, 1080),
            layers: Vec::new(),
        }))
        .unwrap();
        assert_eq!(tree_json["rootInput"], json!({ "from": "input", "id": 0 }));
        assert_eq!(tree_json["rootPaintNode"], json!(4));
        assert_eq!(tree_json["rootTransformNode"], json!(null));
        assert_eq!(tree_json["rootWarpNode"], json!(null));
        assert_eq!(tree_json["rootLiquifyNode"], json!(null));
        assert_eq!(tree_json["rootHasAlpha"], json!(false));
        assert_eq!(tree_json["rootFormat"], json!("rgb8"));
    }

    /// M24 段 4：変形 7 `EditStepDto`・選択変形 2 `EditSelectionOpDto`・`EditLayerTreeDto`/`EditSaveStartedDto` 変換。
    #[test]
    fn m24_stage4_transform_dtos_deserialize_and_convert() {
        let steps: Vec<EditStepDto> = serde_json::from_value(json!([
            {
                "type": "setLayerFreeTransform",
                "target": { "type": "layer", "node": 5 },
                "corners": [[0.0, 0.0], [1.0, 0.1], [0.9, 1.0], [0.0, 0.9]],
                "canvas": "expand",
                "outside": "transparent",
                "filter": "lanczos3",
                "commitMode": "preview"
            },
            {
                "type": "setLayerWarp",
                "target": { "type": "background" },
                "cols": 1,
                "rows": 1,
                "points": [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
                "canvas": "keep",
                "outside": "clamp",
                "filter": "bilinear",
                "commitMode": "step"
            },
            {
                "type": "applyPerspective",
                "mode": "sliders",
                "vertical": 15.0,
                "horizontal": -5.0,
                "aspect": 0.0,
                "canvas": "crop",
                "filter": "lanczos3",
                "commitMode": "step"
            },
            {
                "type": "liquifyStream",
                "target": { "type": "backboneTail" },
                "strokes": [],
                "filter": "bilinear",
                "edge": "clamp",
                "stream": true
            },
            {
                "type": "transformNodeMask",
                "node": 9,
                "corners": [[0.1, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
                "commitMode": "step"
            },
            {
                "type": "warpNodeMask",
                "node": 9,
                "cols": 1,
                "rows": 1,
                "points": [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
                "commitMode": "preview"
            },
            {
                "type": "transformSelectedPixels",
                "target": { "type": "layer", "node": 7 },
                "corners": [[0.05, 0.05], [0.95, 0.05], [0.95, 0.95], [0.05, 0.95]],
                "filter": "lanczos3",
                "commitMode": "step"
            }
        ]))
        .unwrap();
        let converted: Vec<Step> = steps
            .into_iter()
            .map(|s| Step::try_from(s).unwrap())
            .collect();
        assert!(matches!(
            converted[0],
            Step::SetLayerFreeTransform {
                target: PaintTarget::Layer(NodeId(5)),
                canvas: TransformCanvas::Expand,
                ..
            }
        ));
        assert!(matches!(
            converted[1],
            Step::SetLayerWarp {
                target: PaintTarget::Background,
                cols: 1,
                rows: 1,
                ..
            }
        ));
        assert!(matches!(
            converted[2],
            Step::ApplyPerspective {
                mode: PerspectiveMode::Sliders,
                ..
            }
        ));
        assert!(matches!(
            converted[3],
            Step::LiquifyStream {
                target: PaintTarget::BackboneTail,
                stream: true,
                ..
            }
        ));
        assert!(matches!(
            converted[4],
            Step::TransformNodeMask {
                node: NodeId(9),
                ..
            }
        ));
        assert!(matches!(
            converted[5],
            Step::WarpNodeMask {
                node: NodeId(9),
                ..
            }
        ));
        assert!(matches!(
            converted[6],
            Step::TransformSelectedPixels {
                target: PaintTarget::Layer(NodeId(7)),
                ..
            }
        ));

        let sel_ops: Vec<EditSelectionOpDto> = serde_json::from_value(json!([
            {
                "type": "transform",
                "corners": [[0.0, 0.0], [1.0, 0.0], [0.9, 1.0], [0.1, 1.0]],
                "filter": "bilinear",
                "preview": true
            },
            {
                "type": "warp",
                "cols": 1,
                "rows": 1,
                "points": [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
                "preview": false
            }
        ]))
        .unwrap();
        let sel_converted: Vec<SelectionOp> = sel_ops.into_iter().map(Into::into).collect();
        assert!(matches!(
            sel_converted[0],
            SelectionOp::Transform { preview: true, .. }
        ));
        assert!(matches!(
            sel_converted[1],
            SelectionOp::Warp { preview: false, .. }
        ));
    }

    #[test]
    fn m25_stage4_text_shape_effects_step_and_summary_dtos_roundtrip() {
        let steps: Vec<EditStepDto> = serde_json::from_value(json!([
            {
                "type": "addTextLayer",
                "fontItemId": 42,
                "fallbackFontItemIds": [43, 44],
                "params": { "text": "Kura 文字", "fontSize": 36.0 },
                "anchor": { "x": 120, "y": 80 },
                "target": { "type": "root" },
                "name": "見出し"
            },
            {
                "type": "updateTextLayer",
                "layer": 10,
                "params": { "text": "更新後", "fontSize": 48.0 },
                "fontItemIds": [42],
                "commitMode": "merge"
            },
            {
                "type": "addShapeLayer",
                "params": { "shape": { "kind": "rect", "width": 120.0, "height": 80.0 } },
                "anchor": { "x": 10, "y": 20 }
            },
            {
                "type": "updateShapeLayer",
                "layer": 12,
                "params": { "shape": { "kind": "ellipse", "width": 100.0, "height": 60.0 } },
                "commitMode": "preview"
            },
            {
                "type": "convertShapeToPath",
                "layer": 12
            },
            {
                "type": "setLayerEffects",
                "layer": 10,
                "params": {
                    "dropShadow": {
                        "enabled": true,
                        "color": [0, 0, 0, 255],
                        "opacity": 60,
                        "offsetX": 4,
                        "offsetY": 6,
                        "blur": 8,
                        "spread": 0
                    }
                },
                "commitMode": "step"
            },
            {
                "type": "removeLayerEffects",
                "layer": 10
            }
        ]))
        .unwrap();
        let converted: Vec<Step> = steps
            .into_iter()
            .map(|s| Step::try_from(s).unwrap())
            .collect();
        assert!(matches!(
            &converted[0],
            Step::AddTextLayer {
                font_item_id: 42,
                fallback_font_item_ids,
                anchor: IPoint { x: 120, y: 80 },
                ..
            } if fallback_font_item_ids == &[43, 44]
        ));
        assert!(matches!(
            &converted[1],
            Step::UpdateTextLayer {
                layer: NodeId(10),
                font_item_ids: Some(ids),
                commit_mode: HandleMode::Commit(CommitMode::Merge),
                ..
            } if ids == &[42]
        ));
        assert!(matches!(
            converted[2],
            Step::AddShapeLayer {
                anchor: IPoint { x: 10, y: 20 },
                ..
            }
        ));
        assert!(matches!(
            converted[3],
            Step::UpdateShapeLayer {
                layer: NodeId(12),
                commit_mode: HandleMode::Preview,
                ..
            }
        ));
        assert!(matches!(
            converted[4],
            Step::ConvertShapeToPath { layer: NodeId(12) }
        ));
        assert!(matches!(
            converted[5],
            Step::SetLayerEffects {
                layer: NodeId(10),
                commit_mode: HandleMode::Commit(CommitMode::Step),
                ..
            }
        ));
        assert!(matches!(
            converted[6],
            Step::RemoveLayerEffects { layer: NodeId(10) }
        ));

        // LayerSummary -> EditLayerSummaryDto の新規 M25 フィールドと EditLayerKindDto::{Text, Shape}
        assert_eq!(
            serde_json::to_value(EditLayerKindDto::Text).unwrap(),
            json!("text")
        );
        assert_eq!(
            serde_json::to_value(EditLayerKindDto::Shape).unwrap(),
            json!("shape")
        );
        let summary = LayerSummary {
            id: NodeId(10),
            kind: LayerKind::Text,
            parent: None,
            chain: ChainTarget::Root,
            index_in_chain: 0,
            clipped: false,
            clipped_base: false,
            depth: 0,
            name: Some("タイトル".into()),
            locked: false,
            visible: true,
            mode: LayerMode::Blend(LayerBlendMode::Normal),
            opacity: 1.0,
            offset: IPoint { x: 96, y: 40 },
            width: Some(180),
            height: Some(72),
            format: Some("rgba8".into()),
            op_node: None,
            op_name: None,
            mask_node: None,
            has_mask: false,
            resize_node: None,
            interpolation: None,
            transform_node: None,
            warp_node: None,
            liquify_node: None,
            transform_base_width: None,
            transform_base_height: None,
            paint_node: None,
            fixed_input: None,
            standalone: false,
            text_node: Some(NodeId(9)),
            shape_node: None,
            effects_node: Some(NodeId(11)),
            effects_enabled: true,
            effects_pad: Some([4, 2, 12, 14]),
            text_origin: Some([-2, -38]),
            text_font_hashes: Some(vec!["00".repeat(32)]),
            shape_origin: None,
            has_downstream_transform: false,
            ml_mask_generator: Some("vision.foreground/1".into()),
            ml_mask_stale: true,
        };
        let dto: EditLayerSummaryDto = summary.into();
        let val = serde_json::to_value(&dto).unwrap();
        assert_eq!(val["kind"], json!("text"));
        assert_eq!(val["textNode"], json!(9));
        assert_eq!(val["shapeNode"], json!(null));
        assert_eq!(val["effectsNode"], json!(11));
        assert_eq!(val["effectsEnabled"], json!(true));
        assert_eq!(val["effectsPad"], json!([4, 2, 12, 14]));
        assert_eq!(val["textOrigin"], json!([-2, -38]));
        assert_eq!(val["shapeOrigin"], json!(null));
        assert_eq!(val["hasDownstreamTransform"], json!(false));
        assert_eq!(val["mlMaskGenerator"], json!("vision.foreground/1"));
        assert_eq!(val["mlMaskStale"], json!(true));
    }

    /// M26 段 3（E92）ML コマンド入力・出力 DTO のシリアライズ／デシリアライズ往復検証。
    #[test]
    fn m26_ml_dtos_roundtrip() {
        let fg: EditMlGeneratorDto = serde_json::from_value(json!("vision.foreground/1")).unwrap();
        let person: EditMlGeneratorDto = serde_json::from_value(json!("vision.person/1")).unwrap();
        assert_eq!(MlGenerator::from(fg), MlGenerator::Foreground);
        assert_eq!(MlGenerator::from(person), MlGenerator::Person);
        assert_eq!(
            serde_json::to_value(fg).unwrap(),
            json!("vision.foreground/1")
        );
        assert_eq!(
            serde_json::to_value(person).unwrap(),
            json!("vision.person/1")
        );

        let bg: EditMlRemoveBgTargetDto =
            serde_json::from_value(json!({ "type": "background" })).unwrap();
        let layer: EditMlRemoveBgTargetDto =
            serde_json::from_value(json!({ "type": "layer", "node": 42 })).unwrap();
        assert_eq!(MlRemoveBgTarget::from(bg), MlRemoveBgTarget::Background);
        assert_eq!(
            MlRemoveBgTarget::from(layer),
            MlRemoveBgTarget::Layer(NodeId(42))
        );

        let empty: EditMlSelectOutcomeDto = MlSelectOutcome::Empty {
            message: "被写体が見つかりませんでした".into(),
        }
        .into();
        assert_eq!(
            serde_json::to_value(&empty).unwrap(),
            json!({ "type": "empty", "message": "被写体が見つかりませんでした" })
        );
        assert_eq!(
            serde_json::to_value(EditMlSelectOutcomeDto::from(MlSelectOutcome::Canceled)).unwrap(),
            json!({ "type": "canceled" })
        );
        assert_eq!(
            serde_json::to_value(EditMlSelectOutcomeDto::from(MlSelectOutcome::Superseded))
                .unwrap(),
            json!({ "type": "superseded" })
        );
        let failed: EditMlStepOutcomeDto = MlStepOutcome::Failed(Problem {
            code: ProblemCode::TooLarge,
            message: "大きすぎます".into(),
            issues: Vec::new(),
        })
        .into();
        assert_eq!(
            serde_json::to_value(&failed).unwrap(),
            json!({
                "type": "failed",
                "problem": {
                    "code": "TooLarge",
                    "message": "大きすぎます",
                    "issues": []
                }
            })
        );
    }
}
