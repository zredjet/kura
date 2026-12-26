//! エディタのセッション（M12 の段 4。docs/editing.md §12.8・§12.10〜§12.13、ADR-141・154）。
//!
//! 開いているライブラリに 1 つだけ（`EngineServices` が持つ。M12 の決定）。エンジンの `EditSession`（履歴）・ノードのキャッシュ・
//! 予算の確保・入力・版ごとの計画・前回の表示を持ち、手を当てて表示の経路（`render_view`）で描き、変わったタイルを返す。
//! タイルの中身は kura:// の `/edit/…`（[`tile`]）で配り、値を IPC で送らない。
//!
//! - **開く**（[`open`]）：アイテムの頭の文書（下書きから開くなら下書きの文書と土台）と、元を読む（アンカーがあれば
//!   アンカー。[`source`]。読みも対話の予算で確保し、足りなければ Busy・TooLarge）。入力を `register_external` で数え、
//!   取り置き（`default_reserved`）を立て、キャッシュの確保（`CacheLease`）を開く。下書きの有無・このまま保存できるか
//!   （`fresh`）を返す。前のエディタは閉じる。
//! - **手**（[`step`]）：手をまとめて当て（確定する手は仮の値で計画を作れることを確かめてから確定する。作れなければ断り、
//!   前の仮の値を含めて状態を変えない）、描くのは最後に 1 回。段は Rust が決め（[`view::view_level`]。ドット絵は DB の実効値）、確保は
//!   プールの外、描くのはプレビューのプール。新しい要求が来たら前の描画を止め（`Latest::supersede`。当てた手は残す）、止めた
//!   描画は `Superseded` で返す。版ごとの計画を小さな LRU で持つ（取り消しで描画のノードを読み直さない。§12.4）。
//! - **表示だけ**（[`view`]）：手のない [`step`]。保存の終わり・予算の駐車もここで拾う。
//! - **スポイト**（[`sample`]）：今の rev の等倍の計画で `spoit`（段の値からは拾わない）。描いている途中の表示は止めない。
//! - **保存**（[`save`]）：確定した頭を保存のジョブへ（`start_save`）。保存の間も編集を続けられ、同じアイテムの保存が待って
//!   いる間は次の保存を断る（Busy。このエディタが積んだものに加えて DB の保存のジョブで見るので、閉じて開き直しても効く）。ジョブが終わったら（次の要求で `jobs` を見る）、結果の版・中身で土台を更新して
//!   `mark_saved_at(積んだときの rev)`。版に戻したあとは開き直す（`needs_reopen`）。保存が予算を待って駐車しているときは、
//!   エディタのキャッシュを空にする（取り置きは外さない。M12 の決定）。
//! - **下書き**：頭が変わるたびに、間引いて（[`autosave::INTERVAL`]）頭の文書と土台を置く（`drafts::save`。保存のジョブが
//!   動いている間は `after_job`）。保存した頭に戻ったら捨てる。閉じるときは待っている分を置いてから止める。
//! - **閉じる**（[`close`]・`EngineServices::close_editor`）：エディタを閉じる・ライブラリを閉じる・切り替える・終了のどれでも
//!   同じ：中止 → キャッシュを空に → 確保を落とす → 取り置きを 0（NFR-17・ADR-154。取り置きは持ち主のエディタだけが外す：
//!   `Reservation`）。

pub mod audio;
mod autosave;
pub mod formats;
pub mod histogram;
mod image_tools;
#[cfg(test)]
mod layer_io_tests;
#[cfg(test)]
mod layer_tests;
pub mod layers;
pub mod ml;
#[cfg(test)]
mod ml_tests;
#[cfg(test)]
mod paint_retouch_tests;
pub mod selection;
#[cfg(test)]
mod selection_tests;
mod source;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod text_shapes_tests;
pub mod tile;
#[cfg(test)]
mod transform_tests;
pub mod view;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kura_engine::budget::default_reserved;
use kura_engine::codec::CodecSet;
use kura_engine::doc::{
    DecodeOptions, FormatChoice, InputId, InputRole as DocRole, NodeId, OutputId, WorkingColorSpace,
};
use kura_engine::monitor::{CancelFlag, Latest, Ticket};
use kura_engine::render::area::SpoitAt;
use kura_engine::render::cache::{FingerprintedInput, NodeCache};
use kura_engine::render::estimate::{CacheLease, CacheProbe, EstimateSpec, Source};
use kura_engine::render::region::PartialValue;
use kura_engine::render::view::{View, ViewRequest};
use kura_engine::session::{
    CommitMode, Committed, Edit, EditSession, HistoryLimits, Rev, Snapshot,
};
use kura_engine::{Digest, Engine, EngineError, Graph, Issue, Issues, Monitor, Plan, Shape, Value};
use rusqlite::Connection;
use serde_json::Value as Json;

pub use audio::{AudioViewInfo, ChangedSpans};
pub use histogram::{DisplayHistogram, HistogramTarget, histogram, histogram_target};
pub use image_tools::{compare_view, detect_horizon};
pub use layers::{
    ChainTarget, LAYER_THUMB_LONG_EDGE, LayerImportWarning, LayerInterpolation, LayerKind,
    LayerMaskInit, LayerMode, LayerResizeSpec, LayerSummary, LayerThumbInfo, LayerThumbOutcome,
    LayerTree, MAX_LAYER_DEPTH, PaintTarget, layer_thumb,
};
pub use ml::{
    MlRemoveBgTarget, MlSelectOutcome, MlStepOutcome, cancel_ml, ml_regenerate_mask,
    ml_remove_background, ml_select,
};
pub use selection::{
    MaskViewInfo, MaskViewOutcome, SELECTION_HISTORY_MAX, SelectionCombineMode, SelectionExpr,
    SelectionOp, SelectionOpOutcome, SelectionRefineSummary, SelectionSummary, mask_view,
    selection_op,
};
pub use tile::{
    CompareTileRequest, LayerTileRequest, MaskTileRequest, SelectionTileRequest, TileError,
    TileFormat, TileRequest,
};
pub use view::{
    AudioViewport, ChangedTiles, CompareViewOutcome, DisplayColorSpace, DocDelta, FrameInfo,
    ImageCompare, ImageCompareMapping, ImageCompareView, ImageNodeInfo, ImageViewInfo,
    ImageViewport, LogSummary, NodeSummary, TILE, UnmanagedColorProfile, ViewInfo, Viewport,
};

use self::autosave::{Autosave, DraftJob};
use self::view::{
    changed_tiles, display_color_space_with_working, doc_delta, format_name, frames_of, shape_size,
    unmanaged_color_profile, view_area, view_level,
};
use super::save::{Base, SaveAction, SaveRequest, check_doc, pending_save, start_save};
use super::versions::{self, FileState, VersionKind};
use super::{EngineRuntime, EngineServices, anchors, drafts, store};
use crate::CoreError;
pub use crate::edit::export_psd::PsdExportResult;
use crate::edit::export_psd::{check_export_path, export_graph_to_psd_file};
use crate::import::{MediaKind, format_id};
use crate::jobs::{JobId, JobManager, JobState};
use crate::library::{Library, LibrarySession, hex, ledger, parse_hex32};

/// 版ごとの計画を覚える数（取り消し・やり直しで描画のノードを読み直さない。docs/editing.md §12.4）。
const PLAN_LRU: usize = 8;

/// エディタを使うのに要るもの（開いているライブラリの部品）。
#[derive(Clone, Copy)]
pub struct EditorEnv<'a> {
    pub library: &'a Arc<Library>,
    pub jobs: &'a JobManager,
    pub engine: &'a Arc<EngineServices>,
}

impl<'a> EditorEnv<'a> {
    /// 開いているライブラリから（エンジンを使わないライブラリなら Unavailable）。
    pub fn of(session: &'a LibrarySession) -> Result<Self, EditorError> {
        let engine = session.engine().ok_or_else(|| {
            EditorError::Unavailable("このライブラリではエンジンを使えません".into())
        })?;
        Ok(Self {
            library: session.library(),
            jobs: session.jobs(),
            engine,
        })
    }
}

/// エディタのエラー（src-tauri が `AppError` の code に写す）。
#[derive(Debug, thiserror::Error)]
pub enum EditorError {
    /// エディタがない（閉じた・別のアイテムを開いた・開いている途中）。
    #[error("エディタがありません（閉じたか、別のアイテムを開きました）")]
    NoSession,
    /// エンジンを使えない。
    #[error("エンジンを使えません: {0}")]
    Unavailable(String),
    #[error("見つかりません: {0}")]
    NotFound(String),
    /// 手・文書・入力が正しくない（指摘はノード・引数つき）。
    #[error("{message}")]
    Invalid { message: String, issues: Vec<Issue> },
    /// 大きすぎる（メモリの予算の全体を超える。やり直しても同じ）。
    #[error("大きすぎます: {0}")]
    TooLarge(String),
    /// 混んでいる（予算が今は空いていない・前の保存が終わっていない。待ってやり直せば通りうる）。
    #[error("混んでいます: {0}")]
    Busy(String),
    /// 外部ツールがない（名前）。
    #[error("{0} が見つかりません。外部ツールの欄の案内に従って入れてください")]
    ToolMissing(String),
    #[error("競合しています: {0}")]
    Conflict(String),
    /// 記録と食い違う（アンカーが使えず、元を記録のデコーダで読み直した値が違う）。
    #[error("記録と食い違います: {0}")]
    Mismatch(String),
    /// 開いている途中で閉じた・ほかのアイテムを開いた。
    #[error("中止しました（エディタを閉じたか、ほかのアイテムを開きました）")]
    Canceled,
    /// 読めない・描けない。
    #[error("{0}")]
    Failed(String),
    /// 同じアイテムの前の保存が終わっていないので開かない（ADR-189）。終わる（中止する）と開ける。
    #[error("前の保存（ジョブ {job}）が終わっていません")]
    SavePending { job: JobId },
    /// 文書の出力の形式をこの環境では書けない（MP3 で ffmpeg がない、など。M13 段 3）。`fallback` は代わりの既定（音声は
    /// Ogg Vorbis）。保存を積む前に断る（保存する形式を選び直す）。
    #[error("{}", format_unavailable_message(.format, .fallback.as_deref()))]
    FormatUnavailable {
        format: String,
        fallback: Option<String>,
    },
    #[error(transparent)]
    Core(#[from] CoreError),
}

/// [`EditorError::FormatUnavailable`] の文。
fn format_unavailable_message(format: &str, fallback: Option<&str>) -> String {
    match fallback {
        Some(f) => format!(
            "この環境では {format} に書けません。保存する形式を選び直してください（既定は {f}）"
        ),
        None => format!("この環境では {format} に書けません。保存する形式を選び直してください"),
    }
}

impl EditorError {
    /// エンジンのエラーから（`what` は何をしようとしたか）。
    pub(crate) fn from_engine(what: &str, e: EngineError) -> Self {
        let message = format!("{what}：{e}");
        match e.root() {
            EngineError::Invalid(issues) => Self::Invalid {
                message,
                issues: issues.0.clone(),
            },
            EngineError::Limit(_) => Self::TooLarge(message),
            EngineError::CodecMissing { tool } => Self::ToolMissing(tool.clone()),
            EngineError::Canceled => Self::Canceled,
            EngineError::Mismatch(_) => Self::Mismatch(message),
            EngineError::Unsupported(_)
            | EngineError::Decode { .. }
            | EngineError::Encode { .. }
            | EngineError::Io(_)
            | EngineError::Internal(_)
            | EngineError::AtNode { .. } => Self::Failed(message),
        }
    }

    /// 結果に入れる形（手の断り・表示の失敗）。
    pub fn problem(&self) -> Problem {
        let code = match self {
            Self::Invalid { .. } | Self::NotFound(_) | Self::Failed(_) => ProblemCode::Invalid,
            Self::TooLarge(_) => ProblemCode::TooLarge,
            Self::Busy(_) | Self::SavePending { .. } => ProblemCode::Busy,
            Self::ToolMissing(_) => ProblemCode::ToolMissing,
            Self::Conflict(_) | Self::Mismatch(_) | Self::Canceled | Self::NoSession => {
                ProblemCode::Conflict
            }
            Self::Unavailable(_) | Self::Core(_) | Self::FormatUnavailable { .. } => {
                ProblemCode::Failed
            }
        };
        let issues = match self {
            Self::Invalid { issues, .. } => issues.clone(),
            _ => Vec::new(),
        };
        Problem {
            code,
            message: self.to_string(),
            issues,
        }
    }
}

/// 断り・失敗の種類（src-tauri の `AppErrorCode` に写す）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemCode {
    Invalid,
    TooLarge,
    Busy,
    ToolMissing,
    Conflict,
    Failed,
}

/// 結果に入れる断り・失敗（指摘はノード・引数つき）。
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    pub code: ProblemCode,
    pub message: String,
    pub issues: Vec<Issue>,
}

/// エディタの手 1 つ（`Edit` に、仮の値・取り消し・描画の便宜を足したもの）。
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// 確定する（`Merge` は同じ引数を続けて変える手を 1 手にまとめる）。
    Commit {
        edit: Edit,
        mode: CommitMode,
    },
    /// 仮の値（スライダー・ドラッグの途中。履歴に入らない）。
    Preview {
        edit: Edit,
    },
    /// 仮の値を確定する。
    CommitPreview {
        mode: CommitMode,
    },
    /// 仮の値を捨てる。
    CancelPreview,
    Undo,
    Redo,
    /// まとめている途中の手を閉じる（blur・Enter）。
    Seal,
    /// 描画・修正の動作（`paint.actions` の要素の JSON）を 1 手で確定する（M12・M22 段 2・M23 段 4）：
    /// - `PaintTarget::BackboneTail`：非レイヤー平坦文書互換（背骨末尾の有効な `paint.actions` へ追記、ほかは末尾に足す）。
    /// - `PaintTarget::Background`：レイヤー文書の背景（`root_paint_node` へ追記、初回は `true_root` 直後へ挿入＋`Root.items[0].entry_ports` 繋ぎ替え）。
    /// - `PaintTarget::Layer(id)`：指定画素／画像レイヤーへ累積 `offset` 逆写像して追記／`image.resize` 下流へ追加。
    Paint {
        actions: Vec<Json>,
        target: PaintTarget,
    },
    /// ドラッグ中のストリーミング描画・修正チャンクを `EditSession::preview_continue_if` で仮追記する（M23 段 4）。
    /// `pointerup` で `CommitPreview { mode: CommitMode::Step }`、`Esc`／割り込みで `CancelPreview` を送る。
    PaintStream {
        actions: Vec<Json>,
        target: PaintTarget,
    },
    /// 音声のハンドル（表示している出力のフレーム）を、対象のノードの引数にする手（`Paint` の音声版。`node` がなければ末尾に
    /// 足す。M13 段 4）。
    Handle {
        handle: audio::handles::Handle,
        node: Option<NodeId>,
        mode: audio::handles::HandleMode,
    },
    /// レベル・ホワイトバランスの［自動］（M19 段 5。docs/editing.md §19.3）：対象ノードの入力 0 を等倍で解析して
    /// 求めた引数を通常の `Edit::SetParams`（取り消し 1 手）で書き込む。1 枚の画像のときだけ通る。
    AutoAdjust {
        node: NodeId,
    },
    /// ホワイトバランス［グレー点スポイト］（M19 段 7）：対象ノードの入力 0 の 1 画素を等倍で拾い、中立グレーにする
    /// `(temperature, tint)` を線形光から逆算して通常の `Edit::SetParams`（取り消し 1 手）で書き込む。
    WhiteBalancePick {
        node: NodeId,
        frame: u32,
        x: i64,
        y: i64,
        /// 真のとき `(x, y)` はノード入力座標そのまま（下流逆写像不能時のフォールバック用）。
        in_node_space: bool,
    },
    /// プリセット（M14 レシピ）を指定位置 `at`（`0..=nodes.len()`）へ 1 手で挿入する（M19 段 7。出力形式は常に現在を維持）。
    ApplyPreset {
        recipe_id: i64,
        at: usize,
    },
    /// 選択範囲へマスク付き調整・効果ダイヤモンドを `Edit::InsertSubgraph` 1 手で当てる（M21 段 4）。
    ApplySelectionAdjust {
        op: String,
        v: u16,
        params: Json,
        at: Option<usize>,
    },
    /// 選択範囲を塗る（末尾 `mask.refine` ＋ `mask.fill` を 1 手挿入。M21 段 4）。
    ApplySelectionFill {
        color: [u8; 4],
        opacity: f64,
        blend: kura_engine::ops::mask::fill::MaskFillBlend,
        at: Option<usize>,
    },
    /// 選択範囲を消す（末尾 `mask.refine` ＋ `mask.erase` を 1 手挿入。M21 段 4）。
    ApplySelectionErase {
        opacity: f64,
        at: Option<usize>,
    },
    /// 選択範囲で切り抜く（単一整数矩形は `image.crop` 1 ノード、非矩形・ぼかし・反転ありは反転 `mask.erase` ＋ `image.crop` 1 手。M21 段 4）。
    ApplySelectionCrop,
    /// 確定済みマスク付き操作（`layer.blend` / `mask.fill` / `mask.erase`）のマスク枝へ筆を加筆する（M21 段 4・段 6）。
    PaintNodeMask {
        node: NodeId,
        actions: Vec<Json>,
    },
    /// マスク付き調整ダイヤモンド（`layer.blend`）からマスクと合成ノードを外し、調整ノードを背骨へ昇格する（M21 段 4・段 6）。
    RemoveNodeMask {
        node: NodeId,
    },
    /// 選択範囲と文書の統合取り消し（M21 段 4。`docs/editing.md` §21.5）。
    UnifiedUndo,
    /// 選択範囲と文書の統合やり直し（M21 段 4。`docs/editing.md` §21.5）。
    UnifiedRedo,
    /// 画素レイヤーを追加する（M22 段 2。`docs/editing.md` §22.3）。
    AddPixelLayer {
        target: ChainTarget,
        at: Option<usize>,
        name: Option<String>,
    },
    /// ライブラリのアイテムから画像レイヤー（`InputRole::Fixed`）を追加する（M22 段 2）。
    AddImageLayer {
        item_id: i64,
        target: ChainTarget,
        at: Option<usize>,
        name: Option<String>,
        offset: Option<kura_engine::geom::IPoint>,
    },
    /// 調整・効果レイヤーを追加する（任意で現在の選択範囲をマスクとして添付。M22 段 2）。
    AddAdjustmentLayer {
        op: String,
        v: u16,
        params: Json,
        target: ChainTarget,
        at: Option<usize>,
        name: Option<String>,
        attach_selection: bool,
    },
    /// グループレイヤー（通過または分離）を追加する（M22 段 2）。
    AddGroupLayer {
        target: ChainTarget,
        at: Option<usize>,
        pass_through: bool,
        name: Option<String>,
    },
    /// 指定レイヤー（グループ・クリップ基底なら子孫ごと）を 1 手で削除する（M22 段 2）。
    RemoveLayer {
        layer: NodeId,
    },
    /// 指定レイヤーを直上へ 1 手で複製する（`InputRole::Fixed` は 0 B 共有。M22 段 2）。
    DuplicateLayer {
        layer: NodeId,
    },
    /// 指定レイヤーを別位置・別階層へ 1 手で移動する（M22 段 2）。
    MoveLayer {
        layer: NodeId,
        target: ChainTarget,
        at: usize,
    },
    /// 同一鎖上の選択レイヤー群を 1 手でグループ化する（`⌘G`。M22 段 2）。
    GroupLayers {
        layers: Vec<NodeId>,
        pass_through: bool,
        name: Option<String>,
    },
    /// 指定グループを 1 手で解除し、子レイヤーを親鎖へ展開する（`⇧⌘G`。M22 段 2）。
    UngroupLayer {
        layer: NodeId,
    },
    /// 指定レイヤーのクリッピング ON/OFF を 1 手で切り替える（`⌥⌘G`。M22 段 2）。
    SetLayerClipped {
        layer: NodeId,
        clipped: bool,
    },
    /// 指定レイヤーの名前・ロックを変更する（`Edit::SetNodeMeta`・再描画 0 タイル。M22 段 2）。
    /// `name` は `None` = 名前は変更しない、`Some(None)` = 既定名へ戻す、`Some(Some(s))` = 名前を設定する。
    SetLayerMeta {
        layer: NodeId,
        name: Option<Option<String>>,
        locked: Option<bool>,
    },
    /// 指定レイヤーの表示／非表示を切り替える（M22 段 2）。
    SetLayerVisible {
        layer: NodeId,
        visible: bool,
    },
    /// 指定レイヤーの合成モード（通過⇔分離 1 手変換含む）・不透明度を変更する（M22 段 2）。
    SetLayerBlend {
        layer: NodeId,
        mode: Option<LayerMode>,
        opacity: Option<f64>,
        commit_mode: audio::handles::HandleMode,
    },
    /// 指定レイヤーへレイヤーマスク（全白／全黒／現在の選択範囲）を追加する（M22 段 2）。
    AddLayerMask {
        layer: NodeId,
        init: LayerMaskInit,
    },
    /// 指定レイヤーからレイヤーマスクだけを外す（M22 段 2）。
    RemoveLayerMask {
        layer: NodeId,
    },
    /// 指定レイヤーの位置・軸平行拡大縮小・通過グループ一括移動を更新する（M22 段 2）。
    SetLayerTransform {
        layer: NodeId,
        offset: Option<kura_engine::geom::IPoint>,
        delta: Option<kura_engine::geom::IPoint>,
        resize: Option<LayerResizeSpec>,
        commit_mode: audio::handles::HandleMode,
    },
    /// 指定レイヤーを直下のレイヤーまたは背景と 1 手で結合する（M22 段 2）。
    MergeDown {
        layer: NodeId,
    },
    /// 同一鎖上の 2 つ以上の選択レイヤーを 1 枚の画素レイヤーへ 1 手で結合する（M22 段 2）。
    MergeLayers {
        layers: Vec<NodeId>,
    },
    /// 画像全体を 1 枚に統合（平坦化）する（1 Undo 手。M22 段 2）。
    FlattenLayers,
    /// 対象（平坦背骨・背景・画素／画像／分離グループ）へ自由変形（`image.transform` v1）を適用・再編集する（M24 段 4）。
    SetLayerFreeTransform {
        target: PaintTarget,
        corners: [[f64; 2]; 4],
        canvas: kura_engine::imaging::warp::TransformCanvas,
        outside: kura_engine::imaging::warp::OutsideFill,
        filter: kura_engine::imaging::warp::WarpFilter,
        commit_mode: audio::handles::HandleMode,
    },
    /// 対象（平坦背骨・背景・画素／画像／分離グループ）へ制御格子ワープ（`image.warp` v1）を適用・再編集する（M24 段 4）。
    SetLayerWarp {
        target: PaintTarget,
        cols: u8,
        rows: u8,
        points: Vec<[f64; 2]>,
        canvas: kura_engine::imaging::warp::TransformCanvas,
        outside: kura_engine::imaging::warp::OutsideFill,
        filter: kura_engine::imaging::warp::WarpFilter,
        commit_mode: audio::handles::HandleMode,
    },
    /// 背骨末尾（または指定 `image.perspective` ノード）へ遠近の補正（`image.perspective` v1）を適用・再編集する（M24 段 4）。
    ApplyPerspective {
        mode: kura_engine::ops::image::perspective::PerspectiveMode,
        vertical: f64,
        horizontal: f64,
        aspect: f64,
        quad: [[f64; 2]; 4],
        canvas: kura_engine::ops::image::rotate::RotateCanvas,
        filter: kura_engine::imaging::warp::WarpFilter,
        node: Option<NodeId>,
        commit_mode: audio::handles::HandleMode,
    },
    /// 対象（平坦背骨・背景・画素／画像／分離グループ）へゆがみ（`image.liquify` v1）をストリーミング追記・確定する（M24 段 4）。
    LiquifyStream {
        target: PaintTarget,
        strokes: Vec<Json>,
        filter: kura_engine::imaging::warp::WarpFilter,
        edge: kura_engine::ops::image::liquify::LiquifyEdge,
        stream: bool,
    },
    /// 確定済みマスク付き操作・レイヤーマスク枝末尾を自由変形する（`canvas: Keep, outside: Mask`、`Gray8` 維持。M24 段 4）。
    TransformNodeMask {
        node: NodeId,
        corners: [[f64; 2]; 4],
        filter: kura_engine::imaging::warp::WarpFilter,
        commit_mode: audio::handles::HandleMode,
    },
    /// 確定済みマスク付き操作・レイヤーマスク枝末尾をワープする（`canvas: Keep, outside: Mask`、`Gray8` 維持。M24 段 4）。
    WarpNodeMask {
        node: NodeId,
        cols: u8,
        rows: u8,
        points: Vec<[f64; 2]>,
        filter: kura_engine::imaging::warp::WarpFilter,
        commit_mode: audio::handles::HandleMode,
    },
    /// 選択範囲内の画素を切り出して自由変形する（外殻 `mix` 包摂の 1 単位ダイヤモンド DAG。M24 段 4）。
    TransformSelectedPixels {
        target: PaintTarget,
        corners: [[f64; 2]; 4],
        filter: kura_engine::imaging::warp::WarpFilter,
        commit_mode: audio::handles::HandleMode,
    },
    /// 文字レイヤー（`text.render` v1＋`layer.blend` v2、`InputRole::Fixed` フォント）を追加する（M25 段 4）。
    AddTextLayer {
        font_item_id: i64,
        fallback_font_item_ids: Vec<i64>,
        params: Json,
        anchor: kura_engine::geom::IPoint,
        target: ChainTarget,
        at: Option<usize>,
        name: Option<String>,
    },
    /// 文字レイヤーの内容・書式・フォントを非破壊更新する（0 ドリフト原子補償。M25 段 4）。
    UpdateTextLayer {
        layer: NodeId,
        params: Json,
        font_item_ids: Option<Vec<i64>>,
        commit_mode: audio::handles::HandleMode,
    },
    /// 図形レイヤー（`shape.render` v1＋`layer.blend` v2）を追加する（M25 段 4）。
    AddShapeLayer {
        params: Json,
        anchor: kura_engine::geom::IPoint,
        target: ChainTarget,
        at: Option<usize>,
        name: Option<String>,
    },
    /// 図形レイヤーの形状・塗り・線を非破壊更新する（0 ドリフト原子補償＋任意のアンカー移動差分。M25 段 4・段 6）。
    UpdateShapeLayer {
        layer: NodeId,
        params: Json,
        anchor_delta: Option<kura_engine::geom::IPoint>,
        commit_mode: audio::handles::HandleMode,
    },
    /// 図形レイヤーの基本図形を等価な 3 次ベジェパスへ 1 Undo 手で変換する（M25 段 4）。
    ConvertShapeToPath {
        layer: NodeId,
    },
    /// レイヤー効果（`layer.effects` v1）を追加・更新する（`effects_pad` 差分を 1 手原子補償。M25 段 4）。
    SetLayerEffects {
        layer: NodeId,
        params: Json,
        commit_mode: audio::handles::HandleMode,
    },
    /// レイヤー効果（`layer.effects` v1）を外し `blend.offset` を 1 手で復元する（M25 段 4）。
    RemoveLayerEffects {
        layer: NodeId,
    },
}

/// エディタの状態（どの結果にも付ける）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// 今の文書の番号（仮の値があればその番号）。タイルはこの番号で取る。
    pub rev: u64,
    /// 確定した頭の番号。
    pub head: u64,
    /// 仮の値を出している。
    pub provisional: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    /// 確定した頭が保存したものと違う。
    pub dirty: bool,
    /// 動いている保存のジョブ。
    pub saving: Option<JobId>,
    /// 版に戻したので開き直す（手・保存は Conflict）。
    pub needs_reopen: bool,
}

/// 表示の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum ViewOutcome {
    Shown(ViewInfo),
    /// 新しい表示の要求（手・表示だけ）に取って代わられた（当てた手は残る。取って代わった要求が表示を返すので、その結果を
    /// 待つ。スポイトは取って代わらない）。
    Superseded,
    /// 描けない（予算・文書の誤り）。手は当たっている（取り消せる）。
    Failed(Problem),
}

/// 断った手。
#[derive(Debug, Clone, PartialEq)]
pub struct Rejected {
    /// 何番目の手か（それより前の手は当たり、それより後の手は当てていない）。
    pub index: usize,
    pub problem: Problem,
}

/// 手（と表示）の結果。
#[derive(Debug, Clone, PartialEq)]
pub struct StepOutcome {
    pub status: Status,
    /// 足したノード（`AddNode`・最初の描画）。
    pub created: Vec<NodeId>,
    pub rejected: Option<Rejected>,
    /// 前に返した文書からの差分。
    pub doc: DocDelta,
    pub view: ViewOutcome,
    /// 知らせ（保存が終わった・失敗した・予算を待っている保存のためにキャッシュを空にした、など）。
    pub notices: Vec<String>,
    /// 1 枚画像エディタの現在の選択範囲要約（音声・フレーム列は None。M21 段 4）。
    pub selection: Option<SelectionSummary>,
}

/// 下書きの有無。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DraftInfo {
    pub exists: bool,
    /// このまま保存できる（土台が今と同じで、待っている保存がない）。
    pub fresh: bool,
    pub updated_at: Option<i64>,
    /// 下書きから開いた。
    pub opened: bool,
}

/// 音声の元の形の要約。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioSourceInfo {
    pub rate: u32,
    pub channels: u16,
    pub frames: u64,
    /// 元のファイルの標本の形式（分かれば。非可逆の形式は名乗った値）。
    pub bits: Option<u16>,
    pub float: bool,
    /// 元のループ点（終わりは含まない）。
    pub loop_range: Option<(u64, u64)>,
    /// 値を読んだデコーダの識別子。
    pub decoder: String,
    /// 遅延の源で開いた（全体を読んでいない）。
    pub lazy: bool,
}

/// 元の形の要約。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    /// `image`・`frames`・`audio`。
    pub kind: &'static str,
    pub width: u64,
    pub height: u64,
    /// フレームの数（フレームの列だけ）。
    pub frames: Option<u64>,
    /// 画素の形式（`rgba8`・`indexed8` など）。ファイルの形式（PNG など）ではない（元のファイルの形式は `Opened::original_format`）。
    pub format: Option<String>,
    /// 音声の元（音声だけ）。
    pub audio: Option<AudioSourceInfo>,
}

/// 開く要求。
#[derive(Debug, Clone, PartialEq)]
pub struct OpenRequest {
    pub item_id: i64,
    pub viewport: Viewport,
    /// 下書きがあれば下書きの文書と土台で開く（なければ頭の文書）。
    pub from_draft: bool,
    /// PSD / 1 コマ Aseprite をレイヤー展開せず合成済み 1 枚画像（既定 `DecodeOptions::default()`）として開く（M22 段 3）。
    pub flatten_layers: bool,
}

/// 開いた結果。
#[derive(Debug, Clone, PartialEq)]
pub struct Opened {
    /// セッション（kura:// の `/edit/{session}/…`。再起動をまたいで重ならない）。
    pub session: String,
    pub item_id: i64,
    /// 土台の版（保存はこの版を土台にする）。
    pub base_version: i64,
    pub source: SourceInfo,
    /// 元のファイルの形式の ID（`versions::original` の拡張子の形式。出力の形式の `Keep` が書く形式で、アイテムの今の拡張子
    /// とは違うことがある：HEIC の元を PNG で保存したあとなど）。
    pub original_format: String,
    /// ドット絵として表示する（DB の実効値。段は 0、拡大は最近傍）。
    pub pixel_art: bool,
    pub draft: DraftInfo,
    /// 開いたときの状態・文書（全体）・表示。
    pub outcome: StepOutcome,
    /// レシピの見本のモードで開いた（[`open_recipe`]）。
    pub recipe: Option<RecipeSample>,
    /// PSD / 1 コマ Aseprite をレイヤー展開して開いたか（M22 段 3）。
    pub layers_unfolded: bool,
    /// レイヤー展開時に検出した未対応要素警告（M22 段 3。空なら問題なし）。
    pub layer_import_warnings: Vec<LayerImportWarning>,
}

/// レシピの見本のモード（M14 段 7。見本のアイテムの元にレシピを継ぎ足して開く。下書きを置かず、アイテムに保存しない。
/// 中身は `recipes::replace_from_editor` でレシピへ戻す）。
#[derive(Debug, Clone, PartialEq)]
pub struct RecipeSample {
    pub id: i64,
    pub name: String,
    pub description: String,
    /// レシピの結び付け（ノードはエディタの文書の ID に付け替えたもの）。
    pub bindings: Vec<kura_engine::recipe::Binding>,
    /// レシピが出力の形式を決めている（「元と同じ」でない）。
    pub with_format: bool,
}

/// 保存の向き。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveMode {
    Overwrite,
    SaveAs {
        title: String,
        stem: String,
    },
    /// 版 `to` に戻す（0 が元）。終わったら開き直す。
    Revert {
        to: i64,
    },
}

/// 音声の長さ（フレームと標本化周波数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioLength {
    pub frames: u64,
    pub rate: u32,
}

/// 保存の前（アイテムの今）と後の音声の長さ（文書の出力の形。素材の設定が新しい長さに合うかをフロントが比べる）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioLengths {
    pub before: AudioLength,
    pub after: AudioLength,
}

/// 保存を積んだ結果。
#[derive(Debug, Clone, PartialEq)]
pub struct SaveStarted {
    pub job: JobId,
    pub status: Status,
    /// 出力の形式を変えたときの文書の差分（変えなければ空）。
    pub doc: DocDelta,
    /// 音声の上書き・版に戻すの前後の長さ（画像・別名は None。文書を描けなくても None）。
    pub lengths: Option<AudioLengths>,
    /// 画像の上書き・版に戻すで、親背骨上の `SpaceMap::Reset` により素材設定（格子・ピボット）への影響通知が必要か（M24 段 4）。
    pub space_reset: bool,
}

/// スポイトで拾った 1 画素。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sampled {
    /// ストレートの RGBA8（16 ビットは四捨五入）。
    pub rgba: [u8; 4],
    /// パレットの番号（Indexed8）。
    pub index: Option<u8>,
}

/// 版の一覧の行（文字だけ。途中の版は実ファイルがないので絵は出さない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionSummary {
    pub version: i64,
    /// `original`・`edit`・`revert`。
    pub kind: &'static str,
    pub revert_to: Option<i64>,
    pub ext: String,
    pub format: Option<String>,
    pub size_bytes: i64,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_ms: Option<i64>,
    /// `hold`・`waiting`・`kept`・`released`（実ファイルを持っているか）。
    pub file_state: &'static str,
    pub created_at: i64,
}

/// 動いている保存。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Saving {
    job: JobId,
    /// 積んだときの確定した頭。
    rev: Rev,
    kind: SaveKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SaveKind {
    Overwrite,
    SaveAs,
    Revert,
}

/// 表示した今か直前の表示（配信はこれだけを読み、描いている途中の錠を待たない）。
struct Shown {
    rev: u64,
    level: u8,
    view: View,
    /// 音声の出力の指紋（`samplesId`。画像は None）。
    samples_id: Option<String>,
    /// 表示時点の文書作業色空間（`image.blank` 根で `icc == None` の Display P3 PNG タイル配信フォールバック用。M26 段 3）。
    working_color_space: Option<WorkingColorSpace>,
}

#[derive(Default)]
struct Published {
    now: Option<Shown>,
    before: Option<Shown>,
    /// 音声の元（文書の入力の値と、読んだデコーダの識別子。`/edit/{s}/input/pcm` が読む）。
    input: Option<(kura_engine::Value, String)>,
    /// 公開した今と直前の波形の段（段の世代と段。`/edit/{s}/{世代}/peaks/…` が読む。同じ世代の中身は変わらない）。
    peaks_now: Option<(u64, Arc<kura_engine::analysis::audio::peaks::Peaks>)>,
    peaks_before: Option<(u64, Arc<kura_engine::analysis::audio::peaks::Peaks>)>,
    /// スペクトルのタイルの置き場（M17 段 4。`/edit/{s}/spec/…` が読む。中身は変わらない）。
    spec: audio::spec::SpecStore,
    /// 圧縮量の段の置き場（M18 段 5。`/edit/{s}/dyn/…` が読む。中身は変わらない）。
    dynamics: audio::dynamics::DynStore,
    /// 公開した今と直前の試聴の値（M17 段 6。`auditionId` と表示。`/edit/{s}/audition/{id}/pcm` が読む。id が同じなら中身も
    /// 同じ）。
    audition_now: Option<(String, View)>,
    audition_before: Option<(String, View)>,
    /// 公開した今と直前の比較表示の値（M19 段 7。`(key, level, view, working_color_space)`。`/edit/{s}/compare/{key}/{level}/…` が読む）。
    compare_now: Option<(String, u8, View, Option<WorkingColorSpace>)>,
    compare_before: Option<(String, u8, View, Option<WorkingColorSpace>)>,
    /// 公開した今と直前の選択範囲マスク（M21 段 4。`/edit/{s}/selection/{gen}/{level}/{tx}/{ty}` が読む）。
    selection_now: Option<selection::PublishedSelection>,
    selection_before: Option<selection::PublishedSelection>,
    /// 公開した確定済みマスク枝プレビューの LRU（M21 段 4・段 6。`/edit/{s}/mask/{key}/{level}/{tx}/{ty}` が読む）。
    masks: Vec<selection::PublishedMask>,
    /// 公開したレイヤーサムネイルの LRU（M22 段 2。`/edit/{s}/layer/{key}/{level}/{tx}/{ty}` が読む）。
    layer_thumbs: Vec<layers::PublishedLayerThumb>,
}

/// エディタのセッション中に保持する固定の素材（M20 段 7。Undo・Redo やノード削除で一時的に文書から外れても
/// 再デコードしないよう保持し、現在の計画の入力集合へ射影してエンジンへ渡す）。
pub(super) struct LoadedFixed {
    pub(super) input: FingerprintedInput,
    pub(super) shape: Shape,
    #[allow(dead_code)] // デバッグ・将来の参照検査用
    pub(super) blob_id: i64,
    #[allow(dead_code)] // 元の形式（デバッグ・将来の検査用）
    pub(super) format: &'static str,
}

/// 固定の素材をエディタへ足した結果（[`add_fixed_input`]・[`add_fixed_item`]）。
#[derive(Debug, Clone)]
pub struct FixedInputAdded {
    pub input_id: InputId,
    pub hash: [u8; 32],
    pub shape: Shape,
    pub status: Status,
    pub doc: DocDelta,
}

/// エディタが追跡する一時固定ブロブの出自情報（M22 段 2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::edit::editor) struct EphemeralBlobOrigin {
    /// 現セッション内の `bake_and_register_ephemeral`（結合・平坦化）で生成したものなら `true`、
    /// 下書き再開時の `is_draft_only_blob` 推定なら `false`（外部作成 PNG がゴミ箱空で下書き専有化した可能性あり）。
    pub(in crate::edit::editor) created_in_session: bool,
}

/// エディタに読み込み済みの主入力 1 件（複数 `Primary` スロット・Undo 再同期用。M22 段 3）。
#[derive(Clone)]
struct LoadedPrimary {
    input: FingerprintedInput,
    shape: Shape,
}

/// ストリーミング仮追記の種別（描画 `Paint` とゆがみ `Liquify` を厳密隔離する。M24 段 4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StreamKind {
    Paint,
    Liquify,
}

/// 進行中の `Step::PaintStream` / `Step::LiquifyStream` 仮追記状態（無関係な未確定プレビューの呑み込み防止と
/// 背景初回 `Edit::Replace` 確定時の `StepOutcome.created` 補完に使う。M23 段 4・M24 段 4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActivePaintStream {
    /// ストリームの種別（`Paint` と `Liquify` は互いに継続しない）。
    kind: StreamKind,
    /// 最後に仮更新した `st.session.rev()`。
    rev: Rev,
    /// 進行中の書き込み先（異なるターゲットなら新規ストリームとして `head()` からやり直す）。
    target: PaintTarget,
    /// このストリームのチャンク 1 が `Edit::Replace` 等で明示作成したノード ID（`CommitPreview` 時の補完用）。
    created: Option<NodeId>,
}

/// 開いているエディタの状態（`Editor::state` の錠の中）。
struct State {
    session: EditSession,
    inputs: BTreeMap<InputId, FingerprintedInput>,
    shapes: BTreeMap<InputId, Shape>,
    /// 主入力プール（`options_digest` → デコード済みの値。レイヤー削除後の Undo で即座に再同期する。M22 段 3）。
    primary_pool: BTreeMap<[u8; 32], LoadedPrimary>,
    /// 固定の素材プール（`(source_hash, options_digest)` → デコード済みの値。セッション中は保持して Undo/Redo を即応させる）。
    fixed_pool: BTreeMap<(Digest, [u8; 32]), LoadedFixed>,
    /// セッション中のレイヤー結合・統合で作った一時固定ブロブおよび下書き専有 PNG の追跡表。
    /// 未保存クローズ・Redo 破棄時に厳密 GC する（M22 段 2）。
    ephemeral_fixed_blobs: BTreeMap<Digest, EphemeralBlobOrigin>,
    /// セッション内（`session` 履歴および `selection` 履歴）が参照している ML 固定素材の `BlobPin`（M26 段 3）。
    /// `State` 錠を保持したまま drop せず、必ず錠の外へ退避してから drop する（デッドロック防止ロック階層）。
    ml_pins: BTreeMap<[u8; 32], crate::library::BlobPin>,
    /// セッション内で対象レイヤーへ直近適用した ML 生成器識別子（同一 `blob_id` 異 `generator` 時の `stale` 解決優先用。M26 段 3）。
    ml_remembered_generators: BTreeMap<NodeId, String>,
    /// セッション内で選択・マスク生成した固定素材ハッシュの直近 ML 生成器識別子（`ApplySelection*`・`AddLayerMask(FromSelection)` 経由の同 `blob_id` 解決用。M26 段 3）。
    ml_remembered_hash_generators: BTreeMap<Digest, String>,
    /// `build_layer_tree` の O(1) ML 由来・鮮度照合キャッシュ（`(layer_id, mask_hash, input_key, remembered) -> (generator, stale)`。M26 段 3）。
    ml_meta_cache: layers::tree::MlMetaCache,
    /// このセッションで ML 固定素材が開かれた／生成された履歴があるか（終了時の未参照掃き出し判定用。M26 段 3）。
    had_ml_activity: bool,
    cache: NodeCache,
    lease: CacheLease,
    output: OutputId,
    /// 今の文書（仮の値を含む）の等倍の計画と、その番号。
    plan: Plan,
    plan_rev: Rev,
    /// 版ごとの計画（古い順。最後がいちばん新しい）。
    plans: Vec<(Rev, Plan)>,
    /// 前回の表示（`render_view` の前の値）。
    view: Option<View>,
    /// `view` を描いた時点の `rev`（`Dim::AtMost` の実寸判定で古い `view` を読まないため）。
    view_rev: Option<Rev>,
    /// 段 0 描画で確定した出力 0 の実寸 LRU（`Dim::AtMost` 文書で Undo 後の選択復元や `Superseded` 保護に使う。M21 段 4）。
    resolved_sizes: Vec<(Rev, (u64, u64))>,
    /// 前回の比較表示（同じ `(key, level)` のパン時に継ぎはぎするため通常 `view` と別に保持。M19 段 7）。
    compare_view: Option<(String, u8, View)>,
    /// セッション外の選択範囲状態と統合 `⌘Z` タイムライン（M21 段 4）。
    selection: selection::SelectionState,
    /// 進行中の `Step::PaintStream` 追跡状態（非ストリーム操作で必ずクリア。M23 段 4）。
    paint_stream: Option<ActivePaintStream>,
    /// 前にフロントへ返した文書とその番号。
    reported: (Snapshot, Rev),
    base: Base,
    pixel_art: bool,
    /// 利用者が作業の色空間を明示変更したか（偽なら広色域の固定素材を追加したとき `Srgb → DisplayP3` へ自動引き上げ）。
    explicit_color_space: bool,
    saving: Option<Saving>,
    needs_reopen: bool,
    /// 音声のエディタの状態（画像は None）。
    audio: Option<audio::AudioState>,
    /// 表示用ヒストグラムのキャッシュ（出力指紋 × 段 × フレーム → 結果。古い順）。
    histograms: Vec<(
        (kura_engine::render::cache::Fingerprint, u8, u32),
        kura_engine::analysis::image::histogram::HistogramOutput,
    )>,
}

/// 任意のスナップショット `snap` に合わせた入力の形マップを、主入力プールと固定素材プールから組む。
fn shapes_for_snapshot(
    primary_pool: &BTreeMap<[u8; 32], LoadedPrimary>,
    fixed_pool: &BTreeMap<(Digest, [u8; 32]), LoadedFixed>,
    fallback: &BTreeMap<InputId, Shape>,
    snap: &Snapshot,
) -> BTreeMap<InputId, Shape> {
    let mut out = BTreeMap::new();
    for slot in snap.inputs() {
        match slot.role {
            DocRole::Primary => {
                let from_pool = anchors::options_digest(&slot.decode)
                    .ok()
                    .and_then(|d| primary_pool.get(&d))
                    .map(|p| p.shape);
                if let Some(sh) = from_pool
                    .or_else(|| fallback.get(&slot.id).copied())
                    .or_else(|| fallback.get(&InputId(0)).copied())
                {
                    out.insert(slot.id, sh);
                }
            }
            DocRole::Fixed { hash } => {
                let from_pool = anchors::options_digest(&slot.decode)
                    .ok()
                    .and_then(|d| fixed_pool.get(&(hash, d)))
                    .map(|f| f.shape);
                if let Some(sh) = from_pool.or_else(|| fallback.get(&slot.id).copied()) {
                    out.insert(slot.id, sh);
                }
            }
            DocRole::Selection => {}
        }
    }
    out
}

impl State {
    /// 進行中の `Step::PaintStream` / `Step::LiquifyStream` を同じ種別・ターゲット上で継続できるか（無関係な `provisional` は継続しない）。
    fn can_continue_stream(&self, kind: StreamKind, target: PaintTarget) -> bool {
        self.session.is_provisional()
            && self.paint_stream.is_some_and(|s| {
                s.kind == kind && s.rev == self.session.rev() && s.target == target
            })
    }

    /// 段 0 描画で確定した `rev` の等倍出力寸法を覚える（最大 64 件 LRU）。
    pub(super) fn remember_resolved_size(&mut self, rev: Rev, size: (u64, u64)) {
        const RESOLVED_SIZE_LRU: usize = 64;
        self.resolved_sizes.retain(|(r, _)| *r != rev);
        self.resolved_sizes.push((rev, size));
        while self.resolved_sizes.len() > RESOLVED_SIZE_LRU {
            self.resolved_sizes.remove(0);
        }
    }

    /// `rev` で段 0 描画により確定した等倍出力寸法を引く。
    pub(super) fn resolved_size(&self, rev: Rev) -> Option<(u64, u64)> {
        self.resolved_sizes
            .iter()
            .rev()
            .find(|(r, _)| *r == rev)
            .map(|(_, s)| *s)
    }

    /// スナップショット `snap` の入力集合に一致する形マップ。
    pub(super) fn shapes_for(&self, snap: &Snapshot) -> BTreeMap<InputId, Shape> {
        shapes_for_snapshot(&self.primary_pool, &self.fixed_pool, &self.shapes, snap)
    }

    /// スナップショット `snap` の入力集合に一致する指紋付き入力マップ（`text.render` の実寸解決等に使用。M25 段 4）。
    pub(super) fn fingerprinted_inputs_for(
        &self,
        snap: &Snapshot,
    ) -> BTreeMap<InputId, FingerprintedInput> {
        let mut out = BTreeMap::new();
        for slot in snap.inputs() {
            let loaded = match slot.role {
                DocRole::Primary => anchors::options_digest(&slot.decode)
                    .ok()
                    .and_then(|d| self.primary_pool.get(&d))
                    .map(|p| &p.input)
                    .or_else(|| self.inputs.get(&slot.id))
                    .or_else(|| self.inputs.get(&InputId(0))),
                DocRole::Fixed { hash } => anchors::options_digest(&slot.decode)
                    .ok()
                    .and_then(|d| self.fixed_pool.get(&(hash, d)))
                    .map(|p| &p.input)
                    .or_else(|| self.inputs.get(&slot.id)),
                DocRole::Selection => None,
            };
            if let Some(fp) = loaded {
                out.insert(slot.id, fp.clone());
            }
        }
        out
    }

    /// 確定頭 `session.head()` の入力集合に一致する値マップ（PSD 書き出し等のスナップショット取得用）。
    fn inputs_for_head(&self) -> BTreeMap<InputId, kura_engine::render::InputValue> {
        let mut out = BTreeMap::new();
        for slot in self.session.head().inputs() {
            let loaded = match slot.role {
                DocRole::Primary => anchors::options_digest(&slot.decode)
                    .ok()
                    .and_then(|d| self.primary_pool.get(&d))
                    .map(|p| &p.input)
                    .or_else(|| self.inputs.get(&slot.id))
                    .or_else(|| self.inputs.get(&InputId(0))),
                DocRole::Fixed { hash } => anchors::options_digest(&slot.decode)
                    .ok()
                    .and_then(|d| self.fixed_pool.get(&(hash, d)))
                    .map(|p| &p.input)
                    .or_else(|| self.inputs.get(&slot.id)),
                DocRole::Selection => None,
            };
            if let Some(fp) = loaded {
                out.insert(
                    slot.id,
                    kura_engine::render::InputValue {
                        value: fp.value.clone(),
                        source: fp.source,
                    },
                );
            }
        }
        out
    }

    /// 今のスナップショット（`session.current()`）に合わせて `inputs` と `shapes` を同期する。
    fn sync_inputs_for_current(&mut self) {
        let mut next_in = BTreeMap::new();
        let mut next_sh = BTreeMap::new();
        for slot in self.session.current().inputs() {
            match slot.role {
                DocRole::Primary => {
                    let from_pool = anchors::options_digest(&slot.decode)
                        .ok()
                        .and_then(|d| self.primary_pool.get(&d));
                    if let Some(loaded) = from_pool {
                        next_in.insert(slot.id, loaded.input.clone());
                        next_sh.insert(slot.id, loaded.shape);
                    } else if let (Some(v), Some(&sh)) =
                        (self.inputs.get(&slot.id), self.shapes.get(&slot.id))
                    {
                        next_in.insert(slot.id, v.clone());
                        next_sh.insert(slot.id, sh);
                    } else if let (Some(v), Some(&sh)) =
                        (self.inputs.get(&InputId(0)), self.shapes.get(&InputId(0)))
                    {
                        next_in.insert(slot.id, v.clone());
                        next_sh.insert(slot.id, sh);
                    }
                }
                DocRole::Fixed { hash } => {
                    let from_pool = anchors::options_digest(&slot.decode)
                        .ok()
                        .and_then(|d| self.fixed_pool.get(&(hash, d)));
                    if let Some(loaded) = from_pool {
                        next_in.insert(slot.id, loaded.input.clone());
                        next_sh.insert(slot.id, loaded.shape);
                    } else if let (Some(v), Some(&sh)) =
                        (self.inputs.get(&slot.id), self.shapes.get(&slot.id))
                    {
                        next_in.insert(slot.id, v.clone());
                        next_sh.insert(slot.id, sh);
                    }
                }
                DocRole::Selection => {}
            }
        }
        self.inputs = next_in;
        self.shapes = next_sh;
    }

    /// 計画 `plan` の入力集合へ `inputs` を射影する（Undo/Redo・部分計画の入力数不一致を防ぐ）。
    pub(super) fn plan_inputs(&self, plan: &Plan) -> BTreeMap<InputId, FingerprintedInput> {
        histogram::plan_inputs(plan, &self.inputs)
    }

    /// キャッシュへ外部値として登録するすべての値（主入力プール＋固定素材プール＋テスト注入分）を `cache` に登録する。
    fn register_all_externals(&self, cache: &mut NodeCache) {
        for loaded in self.primary_pool.values() {
            cache.register_external(&loaded.input.value);
        }
        for loaded in self.fixed_pool.values() {
            cache.register_external(&loaded.input.value);
        }
        // プールを経由しないテスト注入入力も漏れなく数える
        for inp in self.inputs.values() {
            let in_primary = self
                .primary_pool
                .values()
                .any(|p| p.input.fingerprint == inp.fingerprint);
            let in_fixed = self
                .fixed_pool
                .values()
                .any(|f| f.input.fingerprint == inp.fingerprint);
            if !in_primary && !in_fixed {
                cache.register_external(&inp.value);
            }
        }
    }

    /// `self.cache` へ全外部入力を再登録する（`relieve` 後の復元用）。
    fn reregister_cache_externals(&mut self) {
        for loaded in self.primary_pool.values() {
            self.cache.register_external(&loaded.input.value);
        }
        for loaded in self.fixed_pool.values() {
            self.cache.register_external(&loaded.input.value);
        }
        for inp in self.inputs.values() {
            let in_primary = self
                .primary_pool
                .values()
                .any(|p| p.input.fingerprint == inp.fingerprint);
            let in_fixed = self
                .fixed_pool
                .values()
                .any(|f| f.input.fingerprint == inp.fingerprint);
            if !in_primary && !in_fixed {
                self.cache.register_external(&inp.value);
            }
        }
    }
}

/// エディタの取り置き（`default_reserved`）の持ち主（エディタのセッション。ライブラリに 1 つ。`EngineServices` が持つ）。
/// 立てる・外すはこの錠の中で行い、外すのは持ち主のときだけ（閉じ終わる前に別のアイテムを開いたとき、古いエディタの閉じ
/// 終わりが新しいエディタの取り置きを消さないように）。
#[derive(Debug, Default)]
pub(crate) struct Reservation(Mutex<Option<String>>);

impl Reservation {
    fn lock(&self) -> MutexGuard<'_, Option<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// エディタ `owner` の取り置き `bytes` を立てる（持ち主を `owner` にする）。
    fn hold(
        &self,
        budget: &kura_engine::budget::MemoryBudget,
        owner: &str,
        bytes: u64,
    ) -> Result<(), EngineError> {
        let mut slot = self.lock();
        budget.set_reserved(bytes)?;
        *slot = Some(owner.to_string());
        Ok(())
    }

    /// エディタ `owner` が持ち主なら、取り置きを 0 にして持ち主をなくす（ほかのエディタが持っていれば何もしない）。
    fn release(&self, budget: &kura_engine::budget::MemoryBudget, owner: &str) {
        let mut slot = self.lock();
        if slot.as_deref() != Some(owner) {
            return;
        }
        if let Err(err) = budget.set_reserved(0) {
            tracing::warn!(%err, "エディタの取り置きを外せませんでした");
        }
        *slot = None;
    }
}

/// 開いているエディタ（ライブラリに 1 つ。`EngineServices` が持つ）。
pub struct Editor {
    id: String,
    item_id: i64,
    /// 元ファイル（版 0）の場所・形式・ハッシュ（展開済みレイヤー文書のオンデマンド平坦比較用。M22 段 3）。
    original_path: std::path::PathBuf,
    original_format: &'static str,
    original_hash: Digest,
    /// 終了時の一時固定ブロブ解放に使うライブラリ参照（M22 段 2）。
    library: Arc<Library>,
    runtime: Arc<EngineRuntime>,
    codecs: Arc<CodecSet>,
    /// 取り置きの持ち主（ライブラリの `EngineServices` と共有）。
    reservation: Arc<Reservation>,
    /// ライブラリのエンジンの部品（音声の入力を保存に貸す・閉じるときに引き上げる。部品がエディタを持つので弱い参照）。
    services: Weak<EngineServices>,
    latest: Arc<Latest>,
    /// 比較表示専用の世代管理（通常の `latest` を supersede せず、比較要求どうしだけ間引く。M19 段 7）。
    compare_latest: Arc<Latest>,
    /// 選択範囲操作専用の世代管理（通常の `latest` を supersede せず、選択プレビュー要求どうしだけ間引く。M21 段 4）。
    selection_latest: Arc<Latest>,
    /// 確定マスク枝プレビュー用の世代管理（M21 段 4・段 6）。
    mask_latest: Arc<Latest>,
    /// レイヤーサムネイル用の世代管理（M22 段 2）。
    layer_thumb_latest: Arc<Latest>,
    /// レイヤー付き PSD 書き出しの中止フラグ（実行中のみ `Some`。M22 段 4）。
    psd_export_cancel: Mutex<Option<Arc<CancelFlag>>>,
    /// ML 働き手推論の中止フラグ（実行中のみ `Some`。M26 段 3）。
    ml_cancel: Mutex<Option<Arc<CancelFlag>>>,
    cancel: Arc<CancelFlag>,
    /// None：開いている途中か閉じた。
    state: Mutex<Option<State>>,
    /// 開き終えた（`finish_open` が状態を置いた）。開く途中の中止（[`cancel_open`]）が、状態の錠（最初の表示を描く間は
    /// 握ったまま）を待たずに開いている途中かを見分ける。
    opened: AtomicBool,
    published: Mutex<Published>,
    autosave: Autosave,
    /// レシピの見本のモードで開いたレシピ（保存を断る）。
    recipe: Option<i64>,
}

impl std::fmt::Debug for Editor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Editor")
            .field("id", &self.id)
            .field("item_id", &self.item_id)
            .finish()
    }
}

/// 再起動をまたいで重ならないセッションの値：時刻・プロセス番号・通し番号のダイジェストの 16 桁 ＋ 通し番号（16 進）。
fn session_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut h = blake3::Hasher::new();
    h.update(b"kura-editor-session-v1");
    h.update(&nanos.to_le_bytes());
    h.update(&std::process::id().to_le_bytes());
    h.update(&seq.to_le_bytes());
    format!("{}{seq:x}", hex(&h.finalize().as_bytes()[..8]))
}

/// セッションの値として受け付ける綴り（kura:// のパス。小文字の 16 進、1〜64 文字）。
pub fn is_session_id(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Editor {
    /// このエディタのセッションの値。
    pub fn id(&self) -> &str {
        &self.id
    }

    /// 編集しているアイテム。
    pub fn item_id(&self) -> i64 {
        self.item_id
    }

    #[cfg(test)]
    pub(crate) fn psd_export_cancel_for_test(&self) -> &Mutex<Option<Arc<CancelFlag>>> {
        &self.psd_export_cancel
    }

    /// 開いている途中（開き終えていない。置き場にあるものだけに使う：閉じたものも開き終えていなければ真）。
    pub(crate) fn is_opening(&self) -> bool {
        !self.opened.load(Ordering::Acquire)
    }

    /// 開いたときのコーデックの組（タイルの PNG を書く）。
    pub(crate) fn codecs(&self) -> Arc<CodecSet> {
        self.codecs.clone()
    }

    fn lock_state(&self) -> MutexGuard<'_, Option<State>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn snapshot_head_for_test(
        &self,
    ) -> (
        Graph,
        OutputId,
        BTreeMap<InputId, kura_engine::render::InputValue>,
        BTreeMap<InputId, Shape>,
    ) {
        let g = self.lock_state();
        let st = g.as_ref().expect("state");
        let head = st.session.head();
        (
            head.to_graph(),
            st.output,
            st.inputs_for_head(),
            st.shapes_for(head),
        )
    }

    #[cfg(test)]
    pub(crate) fn runtime_for_test(&self) -> &EngineRuntime {
        &self.runtime
    }

    fn lock_published(&self) -> MutexGuard<'_, Published> {
        self.published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// 表示した今か直前の表示のうち、rev と段が同じものの値（配信用。なければ None）。
    pub fn published_value(&self, rev: u64, level: u8) -> Option<PartialValue> {
        self.published_value_with_wcs(rev, level).map(|(v, _)| v)
    }

    /// 表示した今か直前の表示のうち、rev と段が同じものの値と作業色空間（PNG タイル `iCCP` フォールバック用。M26 段 3）。
    pub(super) fn published_value_with_wcs(
        &self,
        rev: u64,
        level: u8,
    ) -> Option<(PartialValue, Option<WorkingColorSpace>)> {
        let p = self.lock_published();
        [p.now.as_ref(), p.before.as_ref()]
            .into_iter()
            .flatten()
            .find(|s| s.rev == rev && s.level == level)
            .map(|s| (s.view.value().clone(), s.working_color_space))
    }

    fn publish(
        &self,
        rev: u64,
        level: u8,
        view: View,
        working_color_space: Option<WorkingColorSpace>,
    ) {
        let mut p = self.lock_published();
        p.before = p.now.take();
        p.now = Some(Shown {
            rev,
            level,
            view,
            samples_id: None,
            working_color_space,
        });
    }

    /// 音声の表示を公開する（段は 0）。
    fn publish_audio(&self, rev: u64, view: View, samples_id: String) {
        let mut p = self.lock_published();
        p.before = p.now.take();
        p.now = Some(Shown {
            rev,
            level: 0,
            view,
            samples_id: Some(samples_id),
            working_color_space: None,
        });
    }

    /// 波形の段を世代 `generation` で公開する（今のものは直前になる。世代は公開のたびに新しい番号）。
    fn publish_peaks(
        &self,
        generation: u64,
        peaks: Arc<kura_engine::analysis::audio::peaks::Peaks>,
    ) {
        let mut p = self.lock_published();
        p.peaks_before = p.peaks_now.take();
        p.peaks_now = Some((generation, peaks));
    }

    /// 公開した今か直前の波形の段のうち、段の世代（表示の情報の `peaks.rev`）が同じもの（配信用。なければ None）。
    pub fn published_peaks(
        &self,
        generation: u64,
    ) -> Option<Arc<kura_engine::analysis::audio::peaks::Peaks>> {
        let p = self.lock_published();
        [p.peaks_now.as_ref(), p.peaks_before.as_ref()]
            .into_iter()
            .flatten()
            .find(|(g, _)| *g == generation)
            .map(|(_, peaks)| peaks.clone())
    }

    /// 音声の元（文書の入力の値と、読んだデコーダの識別子。配信用。音声でなければ None）。
    pub fn published_input(&self) -> Option<(kura_engine::Value, String)> {
        self.lock_published().input.clone()
    }

    /// 公開した今か直前の音声の表示のうち、rev が同じものの値と `samplesId`（今を先に。配信用。なければ None）。
    pub fn published_audio(&self, rev: u64) -> Option<(PartialValue, String)> {
        self.published_audio_where(rev, |_| true)
    }

    /// 公開した今か直前の音声の表示のうち、rev が同じで区間 `area` を有効なチャンクで覆うものの値と `samplesId`（今 → 直前の
    /// 順に探す。同じ rev のまま区間を替えて描き直しても、直前の表示が覆う区間は配る。なければ None）。
    pub fn published_audio_covering(
        &self,
        rev: u64,
        area: &kura_engine::render::region::Area,
    ) -> Option<(PartialValue, String)> {
        self.published_audio_where(rev, |v| v.covers(area))
    }

    fn published_audio_where(
        &self,
        rev: u64,
        accept: impl Fn(&PartialValue) -> bool,
    ) -> Option<(PartialValue, String)> {
        let p = self.lock_published();
        [p.now.as_ref(), p.before.as_ref()]
            .into_iter()
            .flatten()
            .filter(|s| s.rev == rev)
            .find_map(|s| {
                let id = s.samples_id.clone()?;
                accept(s.view.value()).then(|| (s.view.value().clone(), id))
            })
    }

    /// 試聴の値を公開する（今のものは直前になる）。
    fn publish_audition(&self, id: String, view: View) {
        let mut p = self.lock_published();
        p.audition_before = p.audition_now.take();
        p.audition_now = Some((id, view));
    }

    /// 公開した試聴の値を片付ける（試聴をやめた）。
    fn clear_audition(&self) {
        let mut p = self.lock_published();
        p.audition_now = None;
        p.audition_before = None;
    }

    /// 公開した今か直前の試聴の値のうち、`auditionId` が同じで区間 `area` を有効なチャンクで覆うもの（今を先に。配信用。
    /// なければ None）。
    pub fn published_audition_covering(
        &self,
        id: &str,
        area: &kura_engine::render::region::Area,
    ) -> Option<PartialValue> {
        let p = self.lock_published();
        [p.audition_now.as_ref(), p.audition_before.as_ref()]
            .into_iter()
            .flatten()
            .filter(|(i, _)| i == id)
            .map(|(_, v)| v.value())
            .find(|v| v.covers(area))
            .cloned()
    }

    /// 比較表示を公開する（今のものは直前になる。通常の `now`/`before` には触らない）。
    fn publish_compare(
        &self,
        key: String,
        level: u8,
        view: View,
        working_color_space: Option<WorkingColorSpace>,
    ) {
        let mut p = self.lock_published();
        p.compare_before = p.compare_now.take();
        p.compare_now = Some((key, level, view, working_color_space));
    }

    /// 公開した今か直前の比較表示のうち、`(key, level)` が一致し指定タイル `(frame, tx, ty)` が有効な値（M1：パン中の 404 を防ぐ）。
    pub fn published_compare_tile(
        &self,
        key: &str,
        level: u8,
        frame: u32,
        tx: u32,
        ty: u32,
    ) -> Option<PartialValue> {
        self.published_compare_tile_with_wcs(key, level, frame, tx, ty)
            .map(|(v, _)| v)
    }

    /// 公開した今か直前の比較表示のうち、`(key, level)` が一致し指定タイルが有効な値と作業色空間（M26 段 3）。
    pub(super) fn published_compare_tile_with_wcs(
        &self,
        key: &str,
        level: u8,
        frame: u32,
        tx: u32,
        ty: u32,
    ) -> Option<(PartialValue, Option<WorkingColorSpace>)> {
        let p = self.lock_published();
        [p.compare_now.as_ref(), p.compare_before.as_ref()]
            .into_iter()
            .flatten()
            .filter(|(k, l, _, _)| k == key && *l == level)
            .find(|(_, _, v, _)| v.value().valid(frame).is_some_and(|t| t.contains(tx, ty)))
            .map(|(_, _, v, wcs)| (v.value().clone(), *wcs))
    }

    /// 公開中の選択範囲・確定マスクのうち `Origin::Scaled`（`exact()` が None）の常駐バイトを `lease.extra` へ反映する（画像のみ）。
    fn sync_published_mask_extra(&self, st: &mut State) {
        if st.audio.is_some() {
            return;
        }
        let extra = {
            let p = self.lock_published();
            let sel = [p.selection_now.as_ref(), p.selection_before.as_ref()]
                .into_iter()
                .flatten()
                .filter(|s| s.value.exact().is_none())
                .map(|s| s.value.resident_bytes())
                .fold(0u64, u64::saturating_add);
            let masks = p
                .masks
                .iter()
                .filter(|m| m.value.exact().is_none())
                .map(|m| m.bytes)
                .fold(0u64, u64::saturating_add);
            let layer_thumbs = p
                .layer_thumbs
                .iter()
                .filter(|t| t.value.exact().is_none())
                .map(|t| t.bytes)
                .fold(0u64, u64::saturating_add);
            sel.saturating_add(masks).saturating_add(layer_thumbs)
        };
        st.lease.set_extra(extra);
    }

    /// 選択範囲マスクを公開する（今のものは直前になる。通常の `now`/`before` には触らない）。
    /// `exact()` 値は `st.cache.register_external` / `unregister_external`、`Scaled` 値は `lease.extra` で対話予算へ計上する。
    fn publish_selection(&self, st: &mut State, next: selection::PublishedSelection) {
        let next_exact = next.value.exact().cloned();
        let evicted = {
            let mut p = self.lock_published();
            let old_before = p.selection_before.take();
            p.selection_before = p.selection_now.take();
            p.selection_now = Some(next);
            old_before
        };
        if let Some(v) = next_exact.as_ref() {
            st.cache.register_external(v);
        }
        if let Some(old) = evicted
            && let Some(v) = old.value.exact()
        {
            st.cache.unregister_external(v);
        }
        self.sync_published_mask_extra(st);
        settle(st);
    }

    /// 公開した選択範囲マスクを片付ける（選択解除・寸法変更・適用後）。
    fn clear_published_selection(&self, st: &mut State) {
        let (now, before) = {
            let mut p = self.lock_published();
            (p.selection_now.take(), p.selection_before.take())
        };
        for item in [now, before].into_iter().flatten() {
            if let Some(v) = item.value.exact() {
                st.cache.unregister_external(v);
            }
        }
        self.sync_published_mask_extra(st);
        settle(st);
    }

    /// 公開した今か直前の選択範囲マスクのうち `(generation, level)` が一致する値（配信用。描画の錠を待たない）。
    pub fn published_selection_value(&self, generation: u64, level: u8) -> Option<PartialValue> {
        let p = self.lock_published();
        [p.selection_now.as_ref(), p.selection_before.as_ref()]
            .into_iter()
            .flatten()
            .find(|s| s.generation == generation && s.level == level)
            .map(|s| s.value.clone())
    }

    /// 確定済みマスク枝プレビューを公開 LRU へ追加する（段 6 用。同一 `(node, level)` は置換し、件数・32 MiB 上限で古いものから追い出す）。
    fn publish_mask(&self, st: &mut State, item: selection::PublishedMask) {
        let new_exact = item.value.exact().cloned();
        let mut evicted: Vec<PartialValue> = Vec::new();
        {
            let mut p = self.lock_published();
            let mut i = 0;
            while i < p.masks.len() {
                let m = &p.masks[i];
                if (m.key == item.key && m.level == item.level)
                    || (m.node == item.node && m.level == item.level)
                {
                    evicted.push(p.masks.remove(i).value);
                } else {
                    i += 1;
                }
            }
            p.masks.push(item);
            let mut total_bytes: u64 = p
                .masks
                .iter()
                .map(|m| m.bytes)
                .fold(0u64, u64::saturating_add);
            while p.masks.len() > selection::PUBLISHED_MASK_LRU
                || (p.masks.len() > 1 && total_bytes > selection::PUBLISHED_MASK_MAX_BYTES)
            {
                let removed = p.masks.remove(0);
                total_bytes = total_bytes.saturating_sub(removed.bytes);
                evicted.push(removed.value);
            }
        }
        if let Some(v) = new_exact.as_ref() {
            st.cache.register_external(v);
        }
        for old in evicted {
            if let Some(v) = old.exact() {
                st.cache.unregister_external(v);
            }
        }
        self.sync_published_mask_extra(st);
        settle(st);
    }

    /// 公開した確定済みマスク枝プレビューのうち `(key, level)` が一致する値（配信用。描画の錠を待たない）。
    pub fn published_mask_value(&self, key: &str, level: u8) -> Option<PartialValue> {
        let p = self.lock_published();
        p.masks
            .iter()
            .rev()
            .find(|m| m.key == key && m.level == level)
            .map(|m| m.value.clone())
    }

    /// レイヤーサムネイルを公開 LRU へ追加する（M22 段 2。同一 `(node, level)` は置換し、件数・32 MiB 上限で追い出す）。
    fn publish_layer_thumb(&self, st: &mut State, item: layers::PublishedLayerThumb) {
        let new_exact = item.value.exact().cloned();
        let mut evicted: Vec<PartialValue> = Vec::new();
        {
            let mut p = self.lock_published();
            let mut i = 0;
            while i < p.layer_thumbs.len() {
                let t = &p.layer_thumbs[i];
                if (t.key == item.key && t.level == item.level)
                    || (t.node == item.node && t.level == item.level)
                {
                    evicted.push(p.layer_thumbs.remove(i).value);
                } else {
                    i += 1;
                }
            }
            p.layer_thumbs.push(item);
            let mut total_bytes: u64 = p
                .layer_thumbs
                .iter()
                .map(|t| t.bytes)
                .fold(0u64, u64::saturating_add);
            while p.layer_thumbs.len() > layers::PUBLISHED_LAYER_THUMB_LRU
                || (p.layer_thumbs.len() > 1
                    && total_bytes > layers::PUBLISHED_LAYER_THUMB_MAX_BYTES)
            {
                let removed = p.layer_thumbs.remove(0);
                total_bytes = total_bytes.saturating_sub(removed.bytes);
                evicted.push(removed.value);
            }
        }
        if let Some(v) = new_exact.as_ref() {
            st.cache.register_external(v);
        }
        for old in evicted {
            if let Some(v) = old.exact() {
                st.cache.unregister_external(v);
            }
        }
        self.sync_published_mask_extra(st);
        settle(st);
    }

    /// 公開したレイヤーサムネイルのうち `(key, level)` が一致する値（配信用。描画の錠を待たない）。
    pub fn published_layer_thumb_value(&self, key: &str, level: u8) -> Option<PartialValue> {
        let p = self.lock_published();
        p.layer_thumbs
            .iter()
            .rev()
            .find(|t| t.key == key && t.level == level)
            .map(|t| t.value.clone())
    }

    /// 閉じる：中止 → 保存に貸していた入力を引き上げる → キャッシュを空に → 確保を落とす → 取り置きを 0（このエディタが取り
    /// 置きの持ち主のときだけ。閉じ終わる前に開いた次のエディタの取り置きは消さない）。待っている下書きを置いてから下書きの
    /// スレッドを止め、未参照の一時固定ブロブを解放する。2 回目からは何もしない。
    pub(crate) fn shutdown(&self) {
        self.cancel.cancel();
        if let Some(flag) = self
            .ml_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            flag.cancel();
        }
        // State 錠を即解放してから下の掃除へ進む（BlobPin 解放を絶対に State 錠内で行わない）
        let state = self.lock_state().take();
        // 貸すのは開き終える状態の錠の中（`finish_open`）なので、錠を取ったあとに引き上げれば貸し残さない。保存が借りている
        // 写し（作業用のファイルの参照を含む）はそのまま使える
        if let Some(services) = self.services.upgrade() {
            services.withdraw_input(&self.id);
        }
        let (ephemeral_hashes, ml_pins, had_ml_activity): (
            Vec<Digest>,
            BTreeMap<[u8; 32], crate::library::BlobPin>,
            bool,
        ) = if let Some(st) = state {
            let State {
                mut cache,
                lease,
                ephemeral_fixed_blobs,
                ml_pins,
                had_ml_activity,
                ..
            } = st;
            cache.clear();
            drop(lease);
            let had_ml = had_ml_activity || !ml_pins.is_empty();
            (ephemeral_fixed_blobs.into_keys().collect(), ml_pins, had_ml)
        } else {
            (Vec::new(), BTreeMap::new(), false)
        };
        self.reservation.release(self.runtime.budget(), &self.id);
        *self.lock_published() = Published::default();
        // 下書きスレッド終了（最終 Put/Discard 完了）まで ml_pins を保ってから drop し、その後で未参照掃き出しを行う
        self.autosave.close();
        drop(ml_pins);
        // 下書きスレッド終了後（最終 Put/Discard 完了後）に未参照の一時固定ブロブだけを厳密解放する（unreferenced == 0）
        layers::merge::release_ephemeral_blobs(&self.library, &ephemeral_hashes);
        if had_ml_activity
            && let Err(err) = crate::edit::ml_assets::sweep_unreferenced(&self.library)
        {
            tracing::warn!(%err, "セッション終了時の未参照 ML 固定素材を回収できませんでした");
        }
        tracing::debug!(
            session = self.id,
            item_id = self.item_id,
            "エディタを閉じました"
        );
    }

    /// 状態から結果の状態を作る。
    fn status(st: &State) -> Status {
        Status {
            rev: st.session.rev().0,
            head: st.session.head_rev().0,
            provisional: st.session.is_provisional(),
            can_undo: st.session.can_undo(),
            can_redo: st.session.can_redo(),
            dirty: st.session.is_dirty(),
            saving: st.saving.map(|s| s.job),
            needs_reopen: st.needs_reopen,
        }
    }

    /// 前に返した文書からの差分を作り、返したことにする。
    fn report_doc(st: &mut State) -> DocDelta {
        let now = st.session.current().clone();
        let rev = st.session.rev();
        let delta = doc_delta(Some((&st.reported.0, st.reported.1.0)), &now);
        st.reported = (now, rev);
        delta
    }

    /// 頭が変わった：下書きを頼む（保存していない頭か、保存のジョブが動いていれば置く。保存した頭に戻ったら捨てる）。
    fn schedule_draft(&self, st: &State) {
        let saving = st
            .saving
            .filter(|s| s.kind != SaveKind::Revert)
            .map(|s| s.job);
        if st.session.is_dirty() || saving.is_some() {
            self.autosave.request(DraftJob::Put {
                snapshot: st.session.head().clone(),
                base: st.base,
                after_job: saving,
            });
        } else {
            self.autosave.request(DraftJob::Discard);
        }
    }

    /// 間引きを待たずに下書きを即時反映する（一時固定ブロブの `edit_draft_blobs` 保護・解放のクラッシュ窓ゼロ化。M22 段 2）。
    fn schedule_draft_immediate(&self, st: &State) {
        let saving = st
            .saving
            .filter(|s| s.kind != SaveKind::Revert)
            .map(|s| s.job);
        if st.session.is_dirty() || saving.is_some() {
            self.autosave.request_immediate(DraftJob::Put {
                snapshot: st.session.head().clone(),
                base: st.base,
                after_job: saving,
            });
        } else {
            self.autosave.request_immediate(DraftJob::Discard);
        }
    }

    /// 動いている保存のジョブを見る：終わっていれば土台・保存の印を更新し、予算を待って駐車していればキャッシュを空にする。
    fn sync_save(&self, env: &EditorEnv<'_>, st: &mut State, notices: &mut Vec<String>) {
        let Some(saving) = st.saving else {
            return;
        };
        let record = match env.jobs.get(saving.job) {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(%err, job = saving.job, "保存のジョブを読めません");
                return;
            }
        };
        match record.state {
            JobState::Queued | JobState::Running | JobState::Paused => {
                self.relieve(st, notices);
                return;
            }
            JobState::Done => {
                let result: Json = record
                    .result_json
                    .as_deref()
                    .and_then(|r| serde_json::from_str(r).ok())
                    .unwrap_or(Json::Null);
                self.saved(env, st, saving, &result);
                notices.push("保存しました".into());
            }
            JobState::Failed => {
                notices.push(format!(
                    "保存できませんでした（{}）",
                    record.message.as_deref().unwrap_or("理由は不明です")
                ));
            }
            // 利用者が止めた（ボタンの ▾・カプセル）：失敗の言葉にしない
            JobState::Canceled => notices.push("保存を中止しました".into()),
        }
        st.saving = None;
    }

    /// 保存のジョブが終わった：上書きは結果の版・中身で土台を更新し、積んだときの手に保存の印。別名も保存の印（作業は新しい
    /// アイテムに残った）。版に戻したなら開き直す。
    fn saved(&self, env: &EditorEnv<'_>, st: &mut State, saving: Saving, result: &Json) {
        let outcome = result.get("outcome").and_then(Json::as_str).unwrap_or("");
        match saving.kind {
            SaveKind::Overwrite => {
                let from_result = (result.get("itemId").and_then(Json::as_i64)
                    == Some(self.item_id))
                .then(|| {
                    let hash = result
                        .get("hash")
                        .and_then(Json::as_str)
                        .and_then(parse_hex32)?;
                    let version = result.get("version").and_then(Json::as_i64)?;
                    Some(Base { hash, version })
                })
                .flatten();
                let base = from_result.or_else(|| {
                    env.library
                        .db()
                        .read(|c| versions::head(c, self.item_id))
                        .ok()
                        .flatten()
                        .map(|h| Base {
                            hash: h.hash,
                            version: h.version,
                        })
                });
                if let Some(base) = base {
                    st.base = base;
                }
                st.session.mark_saved_at(saving.rev);
            }
            SaveKind::SaveAs => {
                if matches!(outcome, "saved" | "unchanged" | "existing") {
                    st.session.mark_saved_at(saving.rev);
                }
            }
            SaveKind::Revert => st.needs_reopen = true,
        }
    }

    /// 保存が予算を待って駐車している：キャッシュを空にして確保を戻す（入力は数え直す。取り置きは外さない。M12 の決定）。
    /// 駐車の条件は「予算 − max(取り置き, 持ち続ける対話)」なので、効くのは固定した値と入力でキャッシュの確保が取り置きを
    /// 超えているとき（取り置きのほうで超えるなら、エディタを閉じるまで通らない。docs/editing.md §12.10）。入力だけに
    /// なっていれば何もしない（駐車している間、手ごとに空にし直さない）。入力（遅延の値）には触らない：音声の入力は保存に
    /// 貸していることがある（`EngineServices::lend_input`。M13 段 3。保存は貸りた入力の源の LRU を自分でも数える）。
    fn relieve(&self, st: &mut State, notices: &mut Vec<String>) {
        let parked = self
            .runtime
            .budget()
            .usage()
            .map(|u| u.parked > 0)
            .unwrap_or(false);
        if !parked {
            return;
        }
        self.evict_reclaimable_caches(st, Some(notices), false);
    }

    /// 追い出し可能なキャッシュ（公開マスク LRU・レイヤーサムネイル LRU・直前選択マスク・非外部 `NodeCache`）
    /// を解放して予算へ返す（`primary_pool`・`fixed_pool`・`inputs`・アクティブ選択 `selection_now`・
    /// 音声保持表は維持）。`shrink_capacity == true` のときは空キャッシュ上限分も `shrink_to_used` で返却する。
    fn evict_reclaimable_caches(
        &self,
        st: &mut State,
        notices: Option<&mut Vec<String>>,
        shrink_capacity: bool,
    ) {
        // まずキャッシュ本体が空でも保持されている公開マスク LRU・レイヤーサムネイル LRU・直前選択マスクを解放して予算へ返す（C2）
        let (evicted_masks, evicted_thumbs, evicted_sel_before, sel_now_exact) = {
            let mut p = self.lock_published();
            let masks = std::mem::take(&mut p.masks);
            let thumbs = std::mem::take(&mut p.layer_thumbs);
            let sel_before = p.selection_before.take();
            let sel_now = p
                .selection_now
                .as_ref()
                .and_then(|s| s.value.exact().cloned());
            (masks, thumbs, sel_before, sel_now)
        };
        let freed_pub_masks =
            !evicted_masks.is_empty() || !evicted_thumbs.is_empty() || evicted_sel_before.is_some();
        for m in &evicted_masks {
            if let Some(v) = m.value.exact() {
                st.cache.unregister_external(v);
            }
        }
        for t in &evicted_thumbs {
            if let Some(v) = t.value.exact() {
                st.cache.unregister_external(v);
            }
        }
        if let Some(sel) = &evicted_sel_before
            && let Some(v) = sel.value.exact()
        {
            st.cache.unregister_external(v);
        }
        if freed_pub_masks {
            self.sync_published_mask_extra(st);
            if !shrink_capacity {
                settle(st);
            }
        }
        let mut inputs_only = NodeCache::new(u64::MAX);
        st.register_all_externals(&mut inputs_only);
        if let Some(v) = sel_now_exact.as_ref() {
            inputs_only.register_external(v);
        }
        // 握る計画の結果（古い計画の道。M17 段 3。空にしても入れ直す）も、空にしたあとに残る分に数える（駐車している間、
        // 手ごとに空にし直さない）
        if let Some(h) = st.audio.as_ref().and_then(|a| a.held.as_ref()) {
            for (k, out, bytes) in &h.tables {
                inputs_only.register_external_analysis(*k, out.clone(), *bytes);
            }
        }
        // 試聴の計画が握る結果（M17 段 6）も同じ
        if let Some(a) = st.audio.as_ref() {
            for (k, out, bytes) in &a.audition.tables {
                inputs_only.register_external_analysis(*k, out.clone(), *bytes);
            }
        }
        let before = st.cache.bytes();
        if st.cache.bytes() > inputs_only.bytes() {
            st.cache.clear();
            st.reregister_cache_externals();
            if let Some(v) = sel_now_exact.as_ref() {
                st.cache.register_external(v);
            }
            // 握る計画の結果（古い計画の道。M17 段 3）と試聴が握る結果（M17 段 6）は入れ直す
            self.rehold(st);
            self.rehold_audition(st);
            self.sync_published_mask_extra(st);
            if shrink_capacity {
                if let Err(err) = st.lease.shrink_to_used(&mut st.cache) {
                    tracing::warn!(%err, "エディタの確保を縮められませんでした");
                }
            } else if let Err(err) = st.lease.settle(&mut st.cache) {
                tracing::warn!(%err, "エディタの確保を戻せませんでした");
            }
            if let Some(list) = notices {
                tracing::info!(
                    before,
                    after = st.cache.bytes(),
                    "保存が予算を待っているので、エディタのキャッシュを空にしました"
                );
                list.push("保存のためにエディタのキャッシュを空にしました".into());
            } else {
                tracing::debug!(
                    before,
                    after = st.cache.bytes(),
                    lease = st.lease.bytes(),
                    "PSD 書き出し前にエディタの追い出し可能キャッシュを解放しました"
                );
            }
        } else if shrink_capacity && let Err(err) = st.lease.shrink_to_used(&mut st.cache) {
            tracing::warn!(%err, "エディタの確保を縮められませんでした");
        }
    }

    /// 手を当てて表示する（[`step`] の本体）。
    fn run(
        &self,
        env: &EditorEnv<'_>,
        steps: Vec<Step>,
        vp: &Viewport,
    ) -> Result<StepOutcome, EditorError> {
        let ticket = self.latest.issue(self.cancel.clone());
        self.latest.supersede(ticket.generation());
        let (res, evicted_pins) = {
            let mut guard = self.lock_state();
            let st = guard.as_mut().ok_or(EditorError::NoSession)?;
            let res = self.run_locked(env, st, steps, vp, &ticket);
            let evicted = sync_ml_pins(st);
            (res, evicted)
        };
        drop_ml_pins_outside_lock(&self.library, evicted_pins);
        res
    }

    fn run_locked(
        &self,
        env: &EditorEnv<'_>,
        st: &mut State,
        steps: Vec<Step>,
        vp: &Viewport,
        ticket: &Ticket,
    ) -> Result<StepOutcome, EditorError> {
        let mut notices = Vec::new();
        self.sync_save(env, st, &mut notices);
        if st.needs_reopen && !steps.is_empty() {
            return Err(EditorError::Conflict(
                "版に戻したので、エディタを開き直してください".into(),
            ));
        }
        let head = st.session.head_rev();
        let ivp = vp.image();
        let had_ephemeral = !st.ephemeral_fixed_blobs.is_empty();
        let step_res = self.apply_steps(env, st, steps, &ivp);
        layers::merge::reap_stale_ephemeral_blobs(env.library, st);
        let draft_wants_head = !self.autosave.is_off()
            && (st.session.is_dirty() || st.saving.is_some_and(|s| s.kind != SaveKind::Revert));
        let mut ensure_res: Result<(), EditorError> = Ok(());
        let mut head_protected_by_draft = false;
        let immediate_draft =
            had_ephemeral || !st.ephemeral_fixed_blobs.is_empty() || st.had_ml_activity;
        if st.session.head_rev() != head {
            if draft_wants_head {
                match layers::merge::ensure_head_ephemeral_blobs_in_db(
                    env.library,
                    &self.codecs,
                    st,
                    true,
                ) {
                    Ok(out) => {
                        if !out.missing_in_db {
                            if immediate_draft {
                                self.schedule_draft_immediate(st);
                            } else {
                                self.schedule_draft(st);
                            }
                            head_protected_by_draft = true;
                        }
                    }
                    Err(err) => {
                        ensure_res = Err(err);
                    }
                }
            } else if immediate_draft {
                self.schedule_draft_immediate(st);
            } else {
                self.schedule_draft(st);
            }
        } else {
            head_protected_by_draft = draft_wants_head;
        }
        // 早期 `?` を行わず無条件に未参照一時ブロブを解放し、単一バッチ `[MergeDown, Undo]`・
        // レシピ見本モード・下書き未書込／失敗時でも `blobs` に未参照行を残さない（`unreferenced == 0`）。
        layers::merge::release_unreferenced_ephemeral_blobs(
            env.library,
            st,
            !head_protected_by_draft,
        );
        let (created, rejected) = step_res?;
        ensure_res?;
        let view = self.render(st, vp, ticket)?;
        let selection = selection::sync_after_step(self, st, &ivp);
        Ok(StepOutcome {
            status: Self::status(st),
            created,
            rejected,
            doc: Self::report_doc(st),
            view,
            notices,
            selection,
        })
    }

    /// 手を順に当てる（断った手で止める。それより前の手は残る）。`Step::AutoAdjust`・`Step::WhiteBalancePick`・
    /// `Step::ApplyPreset`・選択適用系はプール外での予算確保・DB 読込が必要なためプール外で制御し、ほかの手はプレビューのプールの中で当てる。
    /// プール外の手には `Latest` の `ticket` ではなく `self.cancel` を渡し、新しい要求による `supersede` で
    /// 手自体が消えることを防ぐ（表示の描画だけ `self.render` で `Superseded` になる）。
    fn apply_steps(
        &self,
        env: &EditorEnv<'_>,
        st: &mut State,
        steps: Vec<Step>,
        ivp: &ImageViewport,
    ) -> Result<(Vec<NodeId>, Option<Rejected>), EditorError> {
        let mut created = Vec::new();
        for (index, step) in steps.into_iter().enumerate() {
            let before_head = st.session.head_rev();
            enum TrackKind {
                None,
                DirectUndo,
                DirectRedo,
            }
            let (r, track): (Result<Vec<NodeId>, EditorError>, TrackKind) = match step {
                Step::AutoAdjust { node } => (
                    histogram::auto_adjust_step(self, st, node, self.cancel.as_ref())
                        .map(|opt| opt.into_iter().collect()),
                    TrackKind::None,
                ),
                Step::WhiteBalancePick {
                    node,
                    frame,
                    x,
                    y,
                    in_node_space,
                } => (
                    image_tools::white_balance_pick_step(
                        self,
                        st,
                        node,
                        frame,
                        x,
                        y,
                        in_node_space,
                        self.cancel.as_ref(),
                    ),
                    TrackKind::None,
                ),
                Step::ApplyPreset { recipe_id, at } => (
                    image_tools::apply_preset_step(env, self, st, recipe_id, at),
                    TrackKind::None,
                ),
                Step::ApplySelectionAdjust { op, v, params, at } => (
                    selection::apply_selection_adjust(self, st, op, v, params, at),
                    TrackKind::None,
                ),
                Step::ApplySelectionFill {
                    color,
                    opacity,
                    blend,
                    at,
                } => (
                    selection::apply_selection_fill(self, st, color, opacity, blend, at),
                    TrackKind::None,
                ),
                Step::ApplySelectionErase { opacity, at } => (
                    selection::apply_selection_erase(self, st, opacity, at),
                    TrackKind::None,
                ),
                Step::ApplySelectionCrop => (
                    selection::apply_selection_crop(self, st, self.cancel.as_ref()),
                    TrackKind::None,
                ),
                Step::PaintNodeMask { node, actions } => (
                    selection::paint_node_mask(self, st, node, actions),
                    TrackKind::None,
                ),
                Step::RemoveNodeMask { node } => {
                    (selection::remove_node_mask(self, st, node), TrackKind::None)
                }
                Step::UnifiedUndo => (selection::unified_undo(self, st, ivp), TrackKind::None),
                Step::UnifiedRedo => (selection::unified_redo(self, st, ivp), TrackKind::None),
                Step::Paint { actions, target } => (
                    layers::ops::paint_target(
                        self,
                        st,
                        target,
                        actions,
                        layers::ops::PaintExecMode::Commit,
                    ),
                    TrackKind::None,
                ),
                Step::PaintStream { actions, target } => (
                    layers::ops::paint_target(
                        self,
                        st,
                        target,
                        actions,
                        layers::ops::PaintExecMode::Stream,
                    ),
                    TrackKind::None,
                ),
                Step::AddPixelLayer { target, at, name } => (
                    layers::ops::add_pixel_layer(self, st, target, at, name),
                    TrackKind::None,
                ),
                Step::AddImageLayer {
                    item_id,
                    target,
                    at,
                    name,
                    offset,
                } => (
                    layers::ops::add_image_layer(
                        env,
                        self,
                        st,
                        item_id,
                        target,
                        at,
                        offset.unwrap_or(kura_engine::geom::IPoint { x: 0, y: 0 }),
                        name,
                    ),
                    TrackKind::None,
                ),
                Step::AddAdjustmentLayer {
                    op,
                    v,
                    params,
                    target,
                    at,
                    name,
                    attach_selection,
                } => (
                    layers::ops::add_adjustment_layer(
                        self,
                        st,
                        op,
                        v,
                        params,
                        target,
                        at,
                        name,
                        attach_selection,
                    ),
                    TrackKind::None,
                ),
                Step::AddGroupLayer {
                    target,
                    at,
                    pass_through,
                    name,
                } => (
                    layers::ops::add_group_layer(self, st, target, at, pass_through, name),
                    TrackKind::None,
                ),
                Step::RemoveLayer { layer } => {
                    (layers::ops::remove_layer(self, st, layer), TrackKind::None)
                }
                Step::DuplicateLayer { layer } => (
                    layers::ops::duplicate_layer(self, st, layer),
                    TrackKind::None,
                ),
                Step::MoveLayer { layer, target, at } => (
                    layers::ops::move_layer(self, st, layer, target, at),
                    TrackKind::None,
                ),
                Step::GroupLayers {
                    layers: layer_ids,
                    pass_through,
                    name,
                } => (
                    layers::ops::group_layers(self, st, layer_ids, pass_through, name),
                    TrackKind::None,
                ),
                Step::UngroupLayer { layer } => {
                    (layers::ops::ungroup_layer(self, st, layer), TrackKind::None)
                }
                Step::SetLayerClipped { layer, clipped } => (
                    layers::ops::set_layer_clipped(self, st, layer, clipped),
                    TrackKind::None,
                ),
                Step::SetLayerMeta {
                    layer,
                    name,
                    locked,
                } => (
                    layers::ops::set_layer_meta(self, st, layer, name, locked),
                    TrackKind::None,
                ),
                Step::SetLayerVisible { layer, visible } => (
                    layers::ops::set_layer_visible(self, st, layer, visible),
                    TrackKind::None,
                ),
                Step::SetLayerBlend {
                    layer,
                    mode,
                    opacity,
                    commit_mode,
                } => (
                    layers::ops::set_layer_blend(self, st, layer, mode, opacity, commit_mode),
                    TrackKind::None,
                ),
                Step::AddLayerMask { layer, init } => (
                    layers::ops::add_layer_mask(self, st, layer, init),
                    TrackKind::None,
                ),
                Step::RemoveLayerMask { layer } => (
                    layers::ops::remove_layer_mask(self, st, layer),
                    TrackKind::None,
                ),
                Step::SetLayerTransform {
                    layer,
                    offset,
                    delta,
                    resize,
                    commit_mode,
                } => (
                    layers::ops::set_layer_transform(
                        self,
                        st,
                        layer,
                        offset,
                        delta,
                        resize,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::MergeDown { layer } => (
                    layers::merge::merge_down(env, self, st, layer, self.cancel.as_ref()),
                    TrackKind::None,
                ),
                Step::MergeLayers { layers: layer_ids } => (
                    layers::merge::merge_layers(env, self, st, layer_ids, self.cancel.as_ref()),
                    TrackKind::None,
                ),
                Step::FlattenLayers => (
                    layers::merge::flatten_layers(env, self, st, self.cancel.as_ref()),
                    TrackKind::None,
                ),
                Step::SetLayerFreeTransform {
                    target,
                    corners,
                    canvas,
                    outside,
                    filter,
                    commit_mode,
                } => (
                    layers::ops::set_layer_free_transform(
                        self,
                        st,
                        target,
                        corners,
                        canvas,
                        outside,
                        filter,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::SetLayerWarp {
                    target,
                    cols,
                    rows,
                    points,
                    canvas,
                    outside,
                    filter,
                    commit_mode,
                } => (
                    layers::ops::set_layer_warp(
                        self,
                        st,
                        target,
                        cols,
                        rows,
                        points,
                        canvas,
                        outside,
                        filter,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::ApplyPerspective {
                    mode,
                    vertical,
                    horizontal,
                    aspect,
                    quad,
                    canvas,
                    filter,
                    node,
                    commit_mode,
                } => (
                    layers::ops::apply_perspective(
                        self,
                        st,
                        mode,
                        vertical,
                        horizontal,
                        aspect,
                        quad,
                        canvas,
                        filter,
                        node,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::LiquifyStream {
                    target,
                    strokes,
                    filter,
                    edge,
                    stream,
                } => (
                    layers::ops::liquify_target(
                        self,
                        st,
                        target,
                        strokes,
                        filter,
                        edge,
                        if stream {
                            layers::ops::PaintExecMode::Stream
                        } else {
                            layers::ops::PaintExecMode::Commit
                        },
                    ),
                    TrackKind::None,
                ),
                Step::TransformNodeMask {
                    node,
                    corners,
                    filter,
                    commit_mode,
                } => (
                    selection::transform_node_mask(self, st, node, corners, filter, commit_mode),
                    TrackKind::None,
                ),
                Step::WarpNodeMask {
                    node,
                    cols,
                    rows,
                    points,
                    filter,
                    commit_mode,
                } => (
                    selection::warp_node_mask(
                        self,
                        st,
                        node,
                        cols,
                        rows,
                        points,
                        filter,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::TransformSelectedPixels {
                    target,
                    corners,
                    filter,
                    commit_mode,
                } => (
                    selection::transform_selected_pixels(
                        self,
                        st,
                        target,
                        corners,
                        filter,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::AddTextLayer {
                    font_item_id,
                    fallback_font_item_ids,
                    params,
                    anchor,
                    target,
                    at,
                    name,
                } => (
                    layers::ops::add_text_layer(
                        env,
                        self,
                        st,
                        font_item_id,
                        fallback_font_item_ids,
                        params,
                        anchor,
                        target,
                        at,
                        name,
                    ),
                    TrackKind::None,
                ),
                Step::UpdateTextLayer {
                    layer,
                    params,
                    font_item_ids,
                    commit_mode,
                } => (
                    layers::ops::update_text_layer(
                        env,
                        self,
                        st,
                        layer,
                        params,
                        font_item_ids,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::AddShapeLayer {
                    params,
                    anchor,
                    target,
                    at,
                    name,
                } => (
                    layers::ops::add_shape_layer(self, st, params, anchor, target, at, name),
                    TrackKind::None,
                ),
                Step::UpdateShapeLayer {
                    layer,
                    params,
                    anchor_delta,
                    commit_mode,
                } => (
                    layers::ops::update_shape_layer(
                        self,
                        st,
                        layer,
                        params,
                        anchor_delta,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::ConvertShapeToPath { layer } => (
                    layers::ops::convert_shape_to_path(self, st, layer),
                    TrackKind::None,
                ),
                Step::SetLayerEffects {
                    layer,
                    params,
                    commit_mode,
                } => (
                    layers::ops::set_layer_effects(self, st, layer, params, commit_mode),
                    TrackKind::None,
                ),
                Step::RemoveLayerEffects { layer } => (
                    layers::ops::remove_layer_effects(self, st, layer),
                    TrackKind::None,
                ),
                other => {
                    let kind = match &other {
                        Step::Undo => TrackKind::DirectUndo,
                        Step::Redo => TrackKind::DirectRedo,
                        _ => TrackKind::None,
                    };
                    (
                        self.runtime
                            .preview(|e| apply_one_step(e, st, other))
                            .map(|opt| opt.into_iter().collect())
                            .map_err(|err| EditorError::from_engine("手を当てられません", err)),
                        kind,
                    )
                }
            };
            match r {
                Ok(ids) => {
                    match track {
                        TrackKind::None => {}
                        TrackKind::DirectUndo => {
                            selection::on_direct_doc_undo(self, st, before_head, ivp);
                        }
                        TrackKind::DirectRedo => {
                            selection::on_direct_doc_redo(self, st, before_head);
                        }
                    }
                    created.extend(ids);
                }
                Err(EditorError::Canceled) => return Err(EditorError::Canceled),
                Err(err) => {
                    if let Err(issues) = self.runtime.preview(|e| ensure_plan(e, st)) {
                        tracing::warn!(?issues, "断った手のあと、今の文書の計画を作れません");
                    }
                    return Ok((
                        created,
                        Some(Rejected {
                            index,
                            problem: err.problem(),
                        }),
                    ));
                }
            }
        }
        Ok((created, None))
    }

    /// 今の文書を表示の経路で描く（段は Rust が決める）。描けなければ `Failed`、新しい要求に取って代わられたら `Superseded`、
    /// 閉じたら Canceled。
    fn render(
        &self,
        st: &mut State,
        vp: &Viewport,
        ticket: &Ticket,
    ) -> Result<ViewOutcome, EditorError> {
        if st.plan_rev != st.session.rev() {
            return Ok(ViewOutcome::Failed(Problem {
                code: ProblemCode::Invalid,
                message: "今の文書の計画を作れません（取り消すか、引数を直してください）".into(),
                issues: Vec::new(),
            }));
        }
        let started = Instant::now();
        let Some(full) = st
            .plan
            .output_shapes()
            .into_iter()
            .find(|(id, _)| *id == st.output)
            .map(|(_, s)| s)
        else {
            return Ok(ViewOutcome::Failed(Problem {
                code: ProblemCode::Invalid,
                message: "文書に出力がありません".into(),
                issues: Vec::new(),
            }));
        };
        let ivp = vp.image();
        if matches!(full, Shape::Audio { .. }) {
            return self.render_audio(st, vp, ticket, full, started);
        }
        let want = view_level(&full, ivp.scale, ivp.interacting, st.pixel_art);
        let lp = match self.runtime.preview(|e| e.plan_level(&st.plan, want)) {
            Ok(lp) => lp,
            Err(e) => return failed(EditorError::from_engine("段の計画を作れません", e)),
        };
        let level = lp.plan.level();
        let area = view_area(&full, &ivp, level);
        let lp_inputs = st.plan_inputs(&lp.plan);
        let spec = EstimateSpec::new(0).all_inputs(&lp.plan, Source::Held);
        if let Err(e) = self.runtime.admit_preview(
            &lp.plan,
            spec.clone(),
            &lp_inputs,
            &mut st.cache,
            &mut st.lease,
        ) {
            let problem = self.admit_problem(&lp.plan, spec, st, e);
            settle(st);
            return Ok(ViewOutcome::Failed(problem));
        }
        let req = ViewRequest {
            output: st.output,
            area,
            focus: ivp.focus,
        };
        let (cache, prev) = (&mut st.cache, st.view.as_ref());
        let r = self
            .runtime
            .preview(|e| e.render_view(&lp.plan, &lp_inputs, cache, &req, prev, ticket));
        settle(st);
        match r {
            Ok(vr) => {
                let rev = st.session.rev().0;
                let value = vr.view.value();
                let icc = value.image_meta().and_then(|m| m.icc.as_deref());
                let icc_slice = icc.map(Vec::as_slice);
                let wcs = st.session.current().working_color_space();
                let limits = self.runtime.preview(|e| e.limits().clone());
                let info = ImageViewInfo {
                    rev,
                    level: vr.level(),
                    fallback: lp.fallback.as_ref().map(view::fallback_name),
                    full: shape_size(&full),
                    canvas: shape_size(&value.shape()),
                    frames: frames_of(value),
                    format: format_name(value),
                    color_space: display_color_space_with_working(value.format(), icc_slice, wcs),
                    unmanaged_color_profile: unmanaged_color_profile(icc_slice),
                    nodes: image_tools::build_node_infos(&st.plan, st.session.current(), st.output),
                    layers: layers::tree::build_layer_tree(
                        &st.plan,
                        &st.shapes,
                        &st.inputs,
                        &limits,
                        st.session.current(),
                        st.output,
                        Some(layers::tree::MlLayerMetaCtx {
                            runtime: &self.runtime,
                            db: self.library.db(),
                            remembered_generators: &st.ml_remembered_generators,
                            remembered_hash_generators: &st.ml_remembered_hash_generators,
                            meta_cache: &mut st.ml_meta_cache,
                        }),
                    ),
                    space_reset: st.plan.has_space_reset(st.output),
                    tile: TILE,
                    changed: changed_tiles(&vr.changed),
                    meta_changed: vr.meta_changed,
                    warnings: vr.warnings.clone(),
                    drawn_nodes: vr.drawn_nodes(),
                    ms: started.elapsed().as_secs_f64() * 1000.0,
                };
                self.publish(rev, info.level, vr.view.clone(), wcs);
                if info.level == 0
                    && let Some(r) = vr.view.value().frame_rect(0)
                {
                    st.remember_resolved_size(st.session.rev(), (u64::from(r.w), u64::from(r.h)));
                }
                st.view = Some(vr.view);
                st.view_rev = Some(st.session.rev());
                Ok(ViewOutcome::Shown(ViewInfo::Image(Box::new(info))))
            }
            Err(e) if matches!(e.root(), EngineError::Canceled) => {
                if self.cancel.canceled() {
                    Err(EditorError::Canceled)
                } else {
                    Ok(ViewOutcome::Superseded)
                }
            }
            Err(e) => failed(EditorError::from_engine("表示を描けません", e)),
        }
    }

    /// 確保できなかった理由：キャッシュの当たりを引いた見積もりが予算の全体を超えれば TooLarge（やり直しても同じ）、ほかは
    /// Busy（一括が使っている・キャッシュの固定した値で埋まっている）。
    fn admit_problem(
        &self,
        plan: &Plan,
        spec: EstimateSpec<'_>,
        st: &State,
        e: EngineError,
    ) -> Problem {
        if !matches!(e.root(), EngineError::Limit(_)) {
            return EditorError::from_engine("メモリを確保できません", e).problem();
        }
        let total = self.runtime.budget().total();
        let spec = spec.tasks(self.runtime.preview_threads() as u64);
        let p_inputs = histogram::plan_inputs(plan, &st.inputs);
        let probe = CacheProbe {
            cache: &st.cache,
            inputs: &p_inputs,
        };
        let peak = self
            .runtime
            .preview(|eng| eng.estimate(plan, &spec, Some(probe)))
            .map(|est| est.peak)
            .unwrap_or(u64::MAX);
        let err = if peak > total {
            EditorError::TooLarge(e.to_string())
        } else {
            EditorError::Busy(e.to_string())
        };
        err.problem()
    }
}

/// 描けなかった結果。
fn failed(err: EditorError) -> Result<ViewOutcome, EditorError> {
    match err {
        EditorError::Canceled => Err(err),
        other => Ok(ViewOutcome::Failed(other.problem())),
    }
}

/// 描いたあと：確保をキャッシュの分に戻す。
fn settle(st: &mut State) {
    if let Err(err) = st.lease.settle(&mut st.cache) {
        tracing::warn!(%err, "エディタの確保を戻せませんでした");
    }
}

/// 版ごとの計画から `rev` のものを取り出す。
fn take_plan(plans: &mut Vec<(Rev, Plan)>, rev: Rev) -> Option<Plan> {
    let at = plans.iter().position(|(r, _)| *r == rev)?;
    Some(plans.remove(at).1)
}

/// 版ごとの計画に覚える（いちばん新しいものとして。古いものから捨てる）。
fn remember(plans: &mut Vec<(Rev, Plan)>, rev: Rev, plan: Plan) {
    plans.retain(|(r, _)| *r != rev);
    plans.push((rev, plan));
    while plans.len() > PLAN_LRU {
        plans.remove(0);
    }
}

/// 今の文書（仮の値を含む）の計画を用意する（覚えていればそれ、なければ今の計画から差分で作る）。
fn ensure_plan(e: &Engine, st: &mut State) -> Result<(), Issues> {
    st.sync_inputs_for_current();
    let rev = st.session.rev();
    if rev == st.plan_rev {
        return Ok(());
    }
    let plan = match take_plan(&mut st.plans, rev) {
        Some(plan) => plan,
        None => e.compile_snapshot(st.session.current(), &st.shapes, Some(&st.plan))?,
    };
    remember(&mut st.plans, rev, plan.clone());
    st.plan = plan;
    st.plan_rev = rev;
    Ok(())
}

/// 頭に手を当てた文書で計画を作れるか確かめてから、仮の値にする（`EditSession::preview_if`）。作れなければ断り、状態を
/// 変えない（前の仮の値・その計画・表示もそのまま）。作った計画は版ごとの計画に覚える。
fn preview_checked(e: &Engine, st: &mut State, edit: Edit) -> Result<(), EngineError> {
    let (primary_pool, fixed_pool, shapes, prev) =
        (&st.primary_pool, &st.fixed_pool, &st.shapes, &st.plan);
    let (rev, plan) = st.session.preview_if(e, edit, |snap| {
        let snap_shapes = shapes_for_snapshot(primary_pool, fixed_pool, shapes, snap);
        e.compile_snapshot(snap, &snap_shapes, Some(prev))
            .map_err(EngineError::Invalid)
    })?;
    st.paint_stream = None;
    st.sync_inputs_for_current();
    remember(&mut st.plans, rev, plan.clone());
    st.plan = plan;
    st.plan_rev = rev;
    Ok(())
}

/// 今の文書（仮の値があればその続き、なければ確定した頭）に手を積み重ねて計画を作れるか確かめてから、
/// 仮の値を更新する（`EditSession::preview_continue_if`、M23 段 4）。作れなければ断り、状態は一切変えない。
fn preview_continue_checked(e: &Engine, st: &mut State, edit: Edit) -> Result<(), EngineError> {
    let (primary_pool, fixed_pool, shapes, prev) =
        (&st.primary_pool, &st.fixed_pool, &st.shapes, &st.plan);
    let (rev, plan) = st.session.preview_continue_if(e, edit, |snap| {
        let snap_shapes = shapes_for_snapshot(primary_pool, fixed_pool, shapes, snap);
        e.compile_snapshot(snap, &snap_shapes, Some(prev))
            .map_err(EngineError::Invalid)
    })?;
    st.sync_inputs_for_current();
    remember(&mut st.plans, rev, plan.clone());
    st.plan = plan;
    st.plan_rev = rev;
    Ok(())
}

/// 確かめてから確定する（仮の値で計画を作れたら、その仮の値を確定する。`commit` と同じ手・同じまとめ方）。
/// 統合タイムラインの記録は呼び出し側で行う（通常の文書変更は [`commit_doc_checked`] を使う）。
fn commit_checked(
    e: &Engine,
    st: &mut State,
    edit: Edit,
    mode: CommitMode,
) -> Result<Committed, EngineError> {
    preview_checked(e, st, edit)?;
    let c = st.session.commit_preview(mode)?;
    // まとめて前の手に戻ったときは、その手の計画（覚えていなければ作る）
    ensure_plan(e, st).map_err(EngineError::Invalid)?;
    Ok(c)
}

/// 確かめてから確定し、`Committed` の正確な結果（`merged` / `noop` / 消滅）を統合タイムラインへ記録する。
fn commit_doc_checked(
    e: &Engine,
    st: &mut State,
    edit: Edit,
    mode: CommitMode,
) -> Result<Committed, EngineError> {
    let before_head = st.session.head_rev();
    let c = commit_checked(e, st, edit, mode)?;
    selection::record_doc_commit(st, before_head, c);
    Ok(c)
}

/// 描画の動作を 1 手またはストリーム仮追記にする手（[`Step::Paint`] / [`Step::PaintStream`] の `BackboneTail` 共用）：
/// 背骨末尾が有効な `paint.actions` ならそこへ追記、ほかなら背骨末尾に足す。
pub fn paint_edit(e: &Engine, head: &Snapshot, actions: Vec<Json>) -> Result<Edit, EngineError> {
    const OP: &str = "paint.actions";
    let chain = head.backbone_chain()?;
    if let Some(&last_id) = chain.last()
        && let Some(last) = head.node(last_id)
        && last.op == OP
        && last.enabled
    {
        return Ok(Edit::AppendItems {
            node: last.id,
            field: "actions".into(),
            items: actions,
        });
    }
    let v = e
        .registry()
        .current_version(OP)
        .ok_or_else(|| EngineError::Internal(format!("{OP} がありません")))?;
    Ok(Edit::AddNode {
        at: chain.len(),
        op: OP.into(),
        v,
        params: serde_json::json!({ "actions": actions }),
        seed: None,
        extra_inputs: Vec::new(),
    })
}

/// プール内で完結する手 1 つを当てる（[`Step::AutoAdjust`] はプール外で予算確保を伴うため呼び出し側で処理する）。
fn apply_one_step(e: &Engine, st: &mut State, step: Step) -> Result<Option<NodeId>, EngineError> {
    match step {
        Step::Commit { edit, mode } => {
            let explicit_cs = matches!(edit, Edit::SetWorkingColorSpace { .. });
            let edit =
                match layers::ops::compensate_effects_edit(st.session.head(), st.output, &edit)? {
                    Some(rewritten) => rewritten,
                    None => edit,
                };
            let c = commit_doc_checked(e, st, edit, mode)?;
            if explicit_cs {
                st.explicit_color_space = true;
            }
            Ok(c.created)
        }
        Step::Preview { edit } => {
            let edit =
                match layers::ops::compensate_effects_edit(st.session.head(), st.output, &edit)? {
                    Some(rewritten) => rewritten,
                    None => edit,
                };
            preview_checked(e, st, edit).map(|()| None)
        }
        Step::CommitPreview { mode } => {
            let before_head = st.session.head_rev();
            let stream_created = st
                .paint_stream
                .take()
                .filter(|s| st.session.is_provisional() && s.rev == st.session.rev())
                .and_then(|s| s.created);
            st.session.commit_preview(mode).and_then(|c| {
                ensure_plan(e, st).map_err(EngineError::Invalid)?;
                selection::record_doc_commit(st, before_head, c);
                let created = if c.noop {
                    None
                } else {
                    c.created.or(stream_created)
                };
                Ok(created)
            })
        }
        Step::CancelPreview => {
            st.paint_stream = None;
            st.session.cancel_preview();
            ensure_plan(e, st)
                .map_err(EngineError::Invalid)
                .map(|()| None)
        }
        Step::Undo => {
            st.paint_stream = None;
            st.session.undo();
            ensure_plan(e, st)
                .map_err(EngineError::Invalid)
                .map(|()| None)
        }
        Step::Redo => {
            st.paint_stream = None;
            st.session.redo();
            ensure_plan(e, st)
                .map_err(EngineError::Invalid)
                .map(|()| None)
        }
        Step::Seal => {
            st.paint_stream = None;
            st.session.seal();
            Ok(None)
        }
        Step::Handle { handle, node, mode } => {
            let chain = handle_chain(e, st, &handle, node);
            if let Some(err) = audio::solve::handle_blocked(st, &chain) {
                Err(err)
            } else {
                let output = st
                    .plan
                    .output_shapes()
                    .into_iter()
                    .find(|(id, _)| *id == st.output)
                    .map(|(_, s)| s);
                output
                    .ok_or_else(|| EngineError::Internal("文書に出力がありません".into()))
                    .and_then(|output| {
                        audio::handles::handle_edit(
                            e,
                            &chain,
                            &output,
                            st.session.head(),
                            &handle,
                            node,
                        )
                    })
                    .and_then(|edit| {
                        // 外したノードを直す手（引数と有効を 1 手で替える Replace）は、続く同じノードの引数の手（SetParams）
                        // と同じまとめの鍵にする（数の欄からの merge の手が 1 手にまとまり、⌘Z 1 回で外す前に戻る）
                        let replace = matches!(edit, Edit::Replace { .. });
                        preview_checked(e, st, edit)?;
                        if let (true, Some(id)) = (replace, node) {
                            st.session.merge_preview_as_params(id);
                        }
                        match mode {
                            audio::handles::HandleMode::Preview => Ok(None),
                            audio::handles::HandleMode::Commit(m) => {
                                let before_head = st.session.head_rev();
                                let c = st.session.commit_preview(m)?;
                                ensure_plan(e, st).map_err(EngineError::Invalid)?;
                                selection::record_doc_commit(st, before_head, c);
                                Ok(c.created)
                            }
                        }
                    })
            }
        }
        Step::AutoAdjust { .. }
        | Step::WhiteBalancePick { .. }
        | Step::ApplyPreset { .. }
        | Step::ApplySelectionAdjust { .. }
        | Step::ApplySelectionFill { .. }
        | Step::ApplySelectionErase { .. }
        | Step::ApplySelectionCrop
        | Step::PaintNodeMask { .. }
        | Step::RemoveNodeMask { .. }
        | Step::UnifiedUndo
        | Step::UnifiedRedo
        | Step::Paint { .. }
        | Step::PaintStream { .. }
        | Step::AddPixelLayer { .. }
        | Step::AddImageLayer { .. }
        | Step::AddAdjustmentLayer { .. }
        | Step::AddGroupLayer { .. }
        | Step::RemoveLayer { .. }
        | Step::DuplicateLayer { .. }
        | Step::MoveLayer { .. }
        | Step::GroupLayers { .. }
        | Step::UngroupLayer { .. }
        | Step::SetLayerClipped { .. }
        | Step::SetLayerMeta { .. }
        | Step::SetLayerVisible { .. }
        | Step::SetLayerBlend { .. }
        | Step::AddLayerMask { .. }
        | Step::RemoveLayerMask { .. }
        | Step::SetLayerTransform { .. }
        | Step::MergeDown { .. }
        | Step::MergeLayers { .. }
        | Step::FlattenLayers
        | Step::SetLayerFreeTransform { .. }
        | Step::SetLayerWarp { .. }
        | Step::ApplyPerspective { .. }
        | Step::LiquifyStream { .. }
        | Step::TransformNodeMask { .. }
        | Step::WarpNodeMask { .. }
        | Step::TransformSelectedPixels { .. }
        | Step::AddTextLayer { .. }
        | Step::UpdateTextLayer { .. }
        | Step::AddShapeLayer { .. }
        | Step::UpdateShapeLayer { .. }
        | Step::ConvertShapeToPath { .. }
        | Step::SetLayerEffects { .. }
        | Step::RemoveLayerEffects { .. } => {
            Err(EngineError::Internal("この手はプール外で処理します".into()))
        }
    }
}

/// ハンドルの手の下流の写しに使う時間の写しの連鎖。切り詰めは、今の文書（仮の値を含む）で対象のノードを外した計画の連鎖
/// （ハンドルの座標は対象を外した表示のもの：切り詰めの道具は対象を仮に外して入力を出している間に枠を出す。確定が
/// `[cancelPreview, handle]` でも `handle` だけでも同じに写す。後ろに `end: null` の trim があると、対象の有無で下流の写しが
/// 変わる）。ほかのハンドルは今の計画の連鎖。
fn handle_chain(
    e: &Engine,
    st: &State,
    handle: &audio::handles::Handle,
    node: Option<NodeId>,
) -> Vec<kura_engine::render::TimeLink> {
    let now = || st.plan.time_chain(st.output).unwrap_or_default();
    let (audio::handles::Handle::Trim { .. }, Some(id)) = (handle, node) else {
        return now();
    };
    // 外している（道具の途中）・ない（handle_edit が断る）なら今の計画
    match compile_without(e, st.session.current(), &st.shapes, id) {
        None => now(),
        Some(Ok(plan)) => plan.time_chain(st.output).unwrap_or_default(),
        Some(Err(issues)) => {
            // 外すと計画を作れない文書では道具を開けない（仮に外す手が断られる）。今の計画で写す
            tracing::debug!(?issues, "対象を外した文書の計画を作れません");
            now()
        }
    }
}

/// 文書 `doc` の写しでノード `id` を外した（`enabled = false`）計画（文書は変えない。切り詰めの道具の写し・試聴の計画。
/// M17 段 6）。ノードがない・もう外してあれば None。
pub(crate) fn compile_without(
    e: &Engine,
    doc: &Snapshot,
    shapes: &BTreeMap<InputId, Shape>,
    id: NodeId,
) -> Option<Result<Plan, Issues>> {
    let mut g = doc.to_graph();
    match g.nodes.iter_mut().find(|n| n.id == id) {
        Some(n) if n.enabled => n.enabled = false,
        _ => return None,
    }
    Some(e.compile(&g, shapes))
}

/// 開いているエディタ（セッションが違えば NoSession）。
fn editor_of(env: &EditorEnv<'_>, session: &str) -> Result<Arc<Editor>, EditorError> {
    env.engine.editor_for(session).ok_or(EditorError::NoSession)
}

/// エディタの頭の文書（確定した手まで。レシピとして保存…・見本で編集の保存が使う。M14 段 3）。
pub fn head_graph(env: &EditorEnv<'_>, session: &str) -> Result<kura_engine::Graph, EditorError> {
    let editor = editor_of(env, session)?;
    let guard = editor.lock_state();
    let st = guard.as_ref().ok_or(EditorError::NoSession)?;
    Ok(st.session.head().to_graph())
}

/// 手を当てて表示する（モジュールの説明）。`steps` が空なら表示だけ（[`view`]）。
pub fn step(
    env: &EditorEnv<'_>,
    session: &str,
    steps: Vec<Step>,
    viewport: &Viewport,
) -> Result<StepOutcome, EditorError> {
    editor_of(env, session)?.run(env, steps, viewport)
}

/// 表示だけ（パン・ズーム・段の変更。保存の終わりもここで拾う）。
pub fn view(
    env: &EditorEnv<'_>,
    session: &str,
    viewport: &Viewport,
) -> Result<StepOutcome, EditorError> {
    step(env, session, Vec::new(), viewport)
}

/// スポイト：今の rev の等倍の計画の出力の 1 画素（キャンバスの座標）。画像の外は None。表示の要求ではないので、描いている
/// 途中の表示（手・表示の要求）を止めず（`Latest` の世代を払い出さない。止めると、止めた要求の代わりの表示がどこからも
/// 返らない）、錠を待ってから拾う。止まるのはエディタを閉じたときだけ（等倍の 1 画素なので軽い）。
pub fn sample(
    env: &EditorEnv<'_>,
    session: &str,
    frame: u32,
    x: i64,
    y: i64,
) -> Result<Option<Sampled>, EditorError> {
    let editor = editor_of(env, session)?;
    let mut guard = editor.lock_state();
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    if st.plan_rev != st.session.rev() {
        return Err(EditorError::Invalid {
            message: "今の文書の計画を作れません".into(),
            issues: Vec::new(),
        });
    }
    let spec = EstimateSpec::new(0).all_inputs(&st.plan, Source::Held);
    let plan = st.plan.clone();
    let p_inputs = st.plan_inputs(&plan);
    if let Err(e) =
        editor
            .runtime
            .admit_preview(&plan, spec.clone(), &p_inputs, &mut st.cache, &mut st.lease)
    {
        let problem = editor.admit_problem(&plan, spec, st, e);
        settle(st);
        return Err(match problem.code {
            ProblemCode::TooLarge => EditorError::TooLarge(problem.message),
            _ => EditorError::Busy(problem.message),
        });
    }
    let at = SpoitAt {
        output: st.output,
        frame,
        x,
        y,
    };
    let (cache, mon) = (&mut st.cache, editor.cancel.as_ref());
    let r = editor
        .runtime
        .preview(|e| e.spoit(&plan, &p_inputs, cache, &at, mon));
    settle(st);
    match r {
        Ok(s) => Ok(s.map(|s| Sampled {
            rgba: s.rgba,
            index: s.index,
        })),
        Err(e) => Err(EditorError::from_engine("色を拾えません", e)),
    }
}

/// エディタを閉じる（セッションが今のものでなければ何もしない）。
pub fn close(engine: &EngineServices, session: &str) {
    if let Some(editor) = engine.take_editor(Some(session)) {
        editor.shutdown();
    }
}

/// 開く途中のエディタを止める（フロントが「開いています…」の間に閉じたとき。セッションは `open` が返るまで分からないので
/// アイテムで指す）。置き場のエディタがアイテム `item_id` を開いている途中なら、置き場から外して閉じる（ほかを開くときと
/// 同じ道：中止 → 取り置き・確保を外す）。止められた `open` は `Canceled` で返り、作業用のファイルの書きかけは消える。開き
/// 終えたエディタ・別のアイテムには何もしない。止めたら真。
pub fn cancel_open(engine: &EngineServices, item_id: i64) -> bool {
    match engine.take_opening(item_id) {
        Some(editor) => {
            editor.shutdown();
            tracing::debug!(item_id, "開く途中のエディタを止めました");
            true
        }
        None => false,
    }
}

/// 開いているエディタの確定頭（未保存編集を含む）をレイヤー付き PSD として `path` へ原子的に書き出す
/// （M22 段 4。docs/editing.md §22.5）。セッションの `rev`・`dirty`・履歴・下書きは一切変更しない。
pub fn export_psd(
    env: &EditorEnv<'_>,
    session: &str,
    path: &std::path::Path,
) -> Result<PsdExportResult, EditorError> {
    let dest = check_export_path(env.library, path)?;
    let editor = editor_of(env, session)?;
    if editor.recipe.is_some() {
        return Err(EditorError::Invalid {
            message: "レシピの見本からは PSD を書き出せません".into(),
            issues: Vec::new(),
        });
    }

    // 同一セッションでの二重書き出しを防ぎつつ、中止口（cancel_export_psd）とエディタ閉鎖の両方で止められるようにする
    let export_cancel = Arc::new(CancelFlag::default());
    {
        let mut slot = editor
            .psd_export_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if slot.is_some() {
            return Err(EditorError::Busy("PSD の書き出しを実行中です".into()));
        }
        *slot = Some(Arc::clone(&export_cancel));
    }
    struct ExportCancelGuard<'a>(&'a Editor);
    impl Drop for ExportCancelGuard<'_> {
        fn drop(&mut self) {
            {
                let mut slot = self
                    .0
                    .psd_export_cancel
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                *slot = None;
            }
            // 書き出し前に一時縮小したキャッシュ上限を通常の望む上限へ戻す
            let mut guard = self.0.lock_state();
            if let Some(st) = guard.as_mut() {
                settle(st);
            }
        }
    }
    let _guard = ExportCancelGuard(&editor);

    // 錠を短時間だけ握って追い出し可能キャッシュと空上限分を解放・予算返却し（監査 C1(b)）、
    // 確定頭のスナップショット（Arc 共有なので画素コピー 0 B）を取り出して即解放する
    let (graph, output, inputs, shapes) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        editor.evict_reclaimable_caches(st, None, true);
        let head = st.session.head();
        (
            head.to_graph(),
            st.output,
            st.inputs_for_head(),
            st.shapes_for(head),
        )
    };

    struct PairMonitor<'a> {
        a: &'a CancelFlag,
        b: &'a CancelFlag,
    }
    impl kura_engine::Monitor for PairMonitor<'_> {
        fn canceled(&self) -> bool {
            self.a.canceled() || self.b.canceled()
        }
    }
    let mon = PairMonitor {
        a: editor.cancel.as_ref(),
        b: export_cancel.as_ref(),
    };
    export_graph_to_psd_file(
        &editor.runtime,
        &graph,
        output,
        &inputs,
        &shapes,
        &dest,
        kura_engine::budget::Class::Interactive,
        0,
        &mon,
    )
    .map_err(|e| EditorError::from_engine("レイヤー付き PSD を書き出せません", e))
}

/// 実行中のエディタ PSD 書き出しを中止する（実行中でなければ何もしない）。
pub fn cancel_export_psd(env: &EditorEnv<'_>, session: &str) -> bool {
    let Ok(editor) = editor_of(env, session) else {
        return false;
    };
    let slot = editor
        .psd_export_cancel
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(flag) = slot.as_ref() {
        flag.cancel();
        true
    } else {
        false
    }
}

/// 保存を積む（モジュールの説明）。`format` を渡すと、先に出力の形式を変える手を確定する（取り消せる）。
pub fn save(
    env: &EditorEnv<'_>,
    session: &str,
    mode: SaveMode,
    format: Option<FormatChoice>,
) -> Result<SaveStarted, EditorError> {
    let editor = editor_of(env, session)?;
    if editor.recipe.is_some() {
        return Err(EditorError::Invalid {
            message: "レシピの見本はアイテムに保存できません（レシピを保存してください）".into(),
            issues: Vec::new(),
        });
    }
    let mut guard = editor.lock_state();
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    let mut notices = Vec::new();
    editor.sync_save(env, st, &mut notices);
    if st.needs_reopen {
        return Err(EditorError::Conflict(
            "版に戻したので、エディタを開き直してください".into(),
        ));
    }
    if let Some(s) = st.saving {
        return Err(EditorError::Busy(format!(
            "前の保存（ジョブ {}）が終わるまで待ってください",
            s.job
        )));
    }
    // このエディタを開く前に積んだ同じアイテムの保存（閉じて開き直したとき）も、形式を変える手を確定する前に断る（積むときにも
    // 同じトランザクションで確かめ直す）
    if let Some(job) = env.library.db().read(|c| pending_save(c, editor.item_id))? {
        return Err(EditorError::Busy(format!(
            "前の保存（ジョブ {job}）が終わるまで待ってください"
        )));
    }
    let revert = matches!(mode, SaveMode::Revert { .. });
    if let Some(format) = format.filter(|_| !revert) {
        let out = st
            .session
            .head()
            .outputs()
            .first()
            .cloned()
            .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?;
        if out.format != format {
            let edit = Edit::SetOutput {
                output: out.id,
                format,
                quantize: out.quantize,
                expand: out.expand,
            };
            editor
                .runtime
                .preview(|e| commit_doc_checked(e, st, edit, CommitMode::Step))
                .map_err(|e| EditorError::from_engine("出力の形式を変えられません", e))?;
        }
    }
    if !revert {
        // 文書の出力の形式をこの環境で書けるか（MP3 で ffmpeg がない、など）を積む前に確かめる（M13 段 3）。確かめるのは保存の
        // ジョブと同じ今の組（開いたあとに外部ツールの場所が変わっても効く。読むための `editor.codecs` とは分ける）
        let codecs = env.engine.codecs();
        let graph = st.session.head().to_graph();
        let source = env
            .library
            .db()
            .read(|c| crate::edit::versions::original(c, editor.item_id))?
            .and_then(|o| format_id(&o.ext));
        let head_shapes = st.shapes_for(st.session.head());
        let plan = editor.runtime.preview(|e| e.compile(&graph, &head_shapes));
        if let (Some(source), Ok(plan), Some(out)) = (
            source,
            plan,
            graph.outputs.first().map(|o| o.format.clone()),
        ) && let Some((_, shape)) = plan.output_shapes().first()
            && let Err(crate::edit::save::FormatProblem::Unavailable { format, fallback }) =
                crate::edit::save::save_format(&codecs, &out, source, shape)
        {
            return Err(EditorError::FormatUnavailable { format, fallback });
        }
    }
    let lengths = save_lengths(env, &editor, st, &mode);
    let space_reset = save_space_reset(env, &editor, st, &mode);
    let restored = if !revert {
        // 一時固定ブロブが Undo→下書き破棄・下書き再開後の削除→Undo・別名保存後の片付け等で DB から解放されていても、
        // 保存ジョブ登録前に固定素材プールから決定的に再登録する（M22 段 2）
        layers::merge::ensure_head_ephemeral_blobs_in_db(env.library, &editor.codecs, st, false)?
            .restored
    } else {
        Vec::new()
    };
    let rev = st.session.head_rev();
    let (action, kind) = match mode {
        SaveMode::Overwrite => (
            SaveAction::Overwrite {
                graph: st.session.head().to_graph(),
            },
            SaveKind::Overwrite,
        ),
        SaveMode::SaveAs { title, stem } => (
            SaveAction::SaveAs {
                graph: st.session.head().to_graph(),
                title,
                stem,
            },
            SaveKind::SaveAs,
        ),
        SaveMode::Revert { to } => (SaveAction::Revert { to }, SaveKind::Revert),
    };
    // 同じアイテムの保存が DB で待っていれば（このエディタを開く前に積んだものを含む）Busy。
    // 失敗時は今回新規に再登録した一時ブロブを即ロールバックして `unreferenced == 0` を死守する。
    let job = match start_save(
        env.library.db(),
        env.jobs,
        &SaveRequest {
            item_id: editor.item_id,
            base: st.base,
            action,
        },
    ) {
        Ok(job) => job,
        Err(e) => {
            layers::merge::release_ephemeral_blobs(env.library, &restored);
            return Err(match e {
                CoreError::Busy(message) => EditorError::Busy(message),
                other => other.into(),
            });
        }
    };
    st.saving = Some(Saving { job, rev, kind });
    if !revert {
        // 保存を積んだあとも編集を続けるので、下書きは `after_job` 付きで置く（保存した文書と同じなら保存のジョブが消す）
        if !st.ephemeral_fixed_blobs.is_empty() {
            editor.schedule_draft_immediate(st);
        } else {
            editor.schedule_draft(st);
        }
    }
    Ok(SaveStarted {
        job,
        status: Editor::status(st),
        doc: Editor::report_doc(st),
        lengths,
        space_reset,
    })
}

/// 版 `version` の文書（版の行がない・文書のない版は空の文書）。
/// レシピ `id` を見本のモードの文書にする：元（空の文書）にレシピを継ぎ足し、結び付けのノードをずらした ID に付け替える。
fn recipe_sample(
    env: &EditorEnv<'_>,
    runtime: &EngineRuntime,
    id: i64,
) -> Result<(RecipeSample, Graph), EditorError> {
    let stored = super::recipes::get(env.library.db(), runtime, id).map_err(|e| match e {
        CoreError::NotFound(m) => EditorError::NotFound(m),
        e => e.into(),
    })?;
    let invalid = |message: String| EditorError::Invalid {
        message,
        issues: Vec::new(),
    };
    if let Some(problem) = stored.problem {
        return Err(invalid(problem));
    }
    let recipe = stored.recipe;
    if recipe.kind != kura_engine::recipe::RecipeKind::Each {
        return Err(invalid(
            "まとめて 1 つにするレシピは見本で編集できません".into(),
        ));
    }
    let base = Graph::new_single();
    let offset = base.next_id;
    let graph = kura_engine::doc::compose(&base, &recipe.graph)
        .map_err(|e| EditorError::from_engine("レシピを見本につなげません", e))?;
    let bindings = recipe
        .bindings
        .into_iter()
        .map(|mut b| {
            b.node = NodeId(
                b.node
                    .0
                    .checked_add(offset)
                    .ok_or_else(|| invalid("レシピのノードの ID を使い切りました".into()))?,
            );
            Ok(b)
        })
        .collect::<Result<Vec<_>, EditorError>>()?;
    let with_format = recipe
        .graph
        .outputs
        .first()
        .is_some_and(|o| o.format != FormatChoice::Keep);
    Ok((
        RecipeSample {
            id,
            name: recipe.name,
            description: recipe.description,
            bindings,
            with_format,
        },
        graph,
    ))
}

fn version_graph_fresh(
    env: &EditorEnv<'_>,
    runtime: &EngineRuntime,
    item_id: i64,
    version: i64,
) -> Result<(Graph, bool), EditorError> {
    let db = env.library.db();
    let v = db.read(|c| versions::get(c, item_id, version))?;
    match v.and_then(|v| v.doc_id) {
        Some(doc_id) => {
            let bytes = db.read(|c| store::load_doc_bytes(c, doc_id))?;
            let g = runtime
                .preview(|e| e.load(&bytes))
                .map_err(|e| EditorError::from_engine("版の文書を読めません", e))?;
            Ok((g, false))
        }
        None => Ok((Graph::new_single(), true)),
    }
}

fn version_graph(
    env: &EditorEnv<'_>,
    runtime: &EngineRuntime,
    item_id: i64,
    version: i64,
) -> Result<Graph, EditorError> {
    version_graph_fresh(env, runtime, item_id, version).map(|(g, _)| g)
}

/// 文書 `graph` の最初の出力の音声の長さ（音声でない・描けなければ None）。
fn audio_length(editor: &Editor, st: &State, graph: &Graph) -> Option<AudioLength> {
    let plan = editor
        .runtime
        .preview(|e| e.compile(graph, &st.shapes))
        .ok()?;
    match plan.output_shapes().first()?.1 {
        Shape::Audio { rate, frames, .. } => Some(AudioLength {
            frames: frames.max(),
            rate,
        }),
        Shape::Image { .. } | Shape::Frames { .. } | Shape::Font { .. } => None,
    }
}

/// 音声の上書き・版に戻すの前（土台の版）と後（確定した頭・戻す先の版）の長さ（[`SaveStarted::lengths`]）。アイテムの概要の
/// `duration_ms` では比べられない（レート変換・1 ms 未満の切り詰めで同じになる）。素材の欄の `kura.read` の長さは解析の
/// あとにしか新しくならないので、前の値にも使えない。どちらも文書を今の入力の形で compile して求める（描かない）。
fn save_lengths(
    env: &EditorEnv<'_>,
    editor: &Editor,
    st: &State,
    mode: &SaveMode,
) -> Option<AudioLengths> {
    st.audio.as_ref()?;
    let of_version = |version: i64| {
        let graph = version_graph(env, &editor.runtime, editor.item_id, version)
            .map_err(|err| tracing::warn!(%err, version, "版の長さを求められません"))
            .ok()?;
        audio_length(editor, st, &graph)
    };
    let after = match mode {
        SaveMode::Overwrite => audio_length(editor, st, &st.session.head().to_graph())?,
        SaveMode::Revert { to } => of_version(*to)?,
        SaveMode::SaveAs { .. } => return None,
    };
    Some(AudioLengths {
        before: of_version(st.base.version)?,
        after,
    })
}

/// 文書 `graph` の最初の出力の親背骨が `SpaceMap::Reset` を含むか（描かずに compile のみで判定）。
/// 過去版に現セッション未読の `Fixed` 素材や `Primary(Mask)` スロットが含まれる場合でも
/// 親背骨判定用のフォールバック `Shape` を補って `compile` 失敗による黙殺を防ぐ（M24 段 4）。
fn graph_space_reset(editor: &Editor, st: &State, graph: &Graph) -> Option<bool> {
    use kura_engine::shape::Dim;
    use kura_engine::value::PixelFormat;

    let fallback_primary = st.shapes.get(&InputId(0)).copied().unwrap_or(Shape::Image {
        w: Dim::Exact(64),
        h: Dim::Exact(64),
        fmt: PixelFormat::Rgba8,
    });
    let (fb_w, fb_h) = match fallback_primary {
        Shape::Image { w, h, .. } | Shape::Frames { w, h, .. } => (w, h),
        Shape::Audio { .. } | Shape::Font { .. } => (Dim::Exact(64), Dim::Exact(64)),
    };
    let fallback_mask = Shape::Image {
        w: fb_w,
        h: fb_h,
        fmt: PixelFormat::Gray8,
    };
    let fallback_rgba = Shape::Image {
        w: fb_w,
        h: fb_h,
        fmt: PixelFormat::Rgba8,
    };
    let mut shapes = BTreeMap::new();
    for slot in &graph.inputs {
        let is_mask_slot = slot
            .decode
            .layer
            .is_some_and(|l| l.channel == kura_engine::doc::LayerChannel::Mask);
        match slot.role {
            DocRole::Primary => {
                let from_pool = anchors::options_digest(&slot.decode)
                    .ok()
                    .and_then(|d| st.primary_pool.get(&d))
                    .map(|p| p.shape);
                let sh = from_pool
                    .or_else(|| {
                        if slot.id == InputId(0) && !is_mask_slot {
                            st.shapes.get(&InputId(0)).copied()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(if is_mask_slot {
                        fallback_mask
                    } else {
                        fallback_primary
                    });
                shapes.insert(slot.id, sh);
            }
            DocRole::Fixed { hash } => {
                let from_pool = anchors::options_digest(&slot.decode)
                    .ok()
                    .and_then(|d| st.fixed_pool.get(&(hash, d)))
                    .map(|f| f.shape);
                let sh = from_pool.unwrap_or(if is_mask_slot {
                    fallback_mask
                } else {
                    fallback_rgba
                });
                shapes.insert(slot.id, sh);
            }
            DocRole::Selection => {}
        }
    }
    let plan = editor.runtime.preview(|e| e.compile(graph, &shapes)).ok()?;
    let out_id = graph.outputs.first().map_or(st.output, |o| o.id);
    Some(plan.has_space_reset(out_id))
}

/// 画像の上書き・版に戻す保存で、出力寸法が変わらない非可逆変形（ワープ・ゆがみ・`keep` 変形等）による
/// 素材設定（格子・ピボット）への影響通知が必要か（M24 段 4。docs/editing.md §24.5）。
fn save_space_reset(env: &EditorEnv<'_>, editor: &Editor, st: &State, mode: &SaveMode) -> bool {
    if st.audio.is_some() {
        return false;
    }
    let of_version = |version: i64| -> bool {
        if version <= 0 {
            return false;
        }
        version_graph(env, &editor.runtime, editor.item_id, version)
            .ok()
            .and_then(|g| graph_space_reset(editor, st, &g))
            .unwrap_or(false)
    };
    match mode {
        SaveMode::SaveAs { .. } => false,
        SaveMode::Overwrite => {
            let head_reset = if st.plan_rev == st.session.head_rev() {
                st.plan.has_space_reset(st.output)
            } else {
                graph_space_reset(editor, st, &st.session.head().to_graph()).unwrap_or(false)
            };
            head_reset || of_version(st.base.version)
        }
        SaveMode::Revert { to } => of_version(st.base.version) || of_version(*to),
    }
}

/// アイテムの下書きを捨てる（あったら真）。そのアイテムのエディタが開いていれば、待っている下書きも取り消す。
/// この下書きだけが参照していた固定素材ブロブがあれば台帳の門の中で解放・実ファイル削除する。
pub fn discard_draft(env: &EditorEnv<'_>, item_id: i64) -> Result<bool, EditorError> {
    if let Some(editor) = env.engine.current_editor()
        && editor.item_id == item_id
    {
        editor.autosave.cancel_pending();
    }
    Ok(drafts::discard_in(env.library, item_id)?)
}

/// 台帳のハッシュ `hash` が指す固定の素材（画像・フレーム列）をエディタの固定素材プールへ読み込み、
/// 文書へ `InputRole::Fixed` スロットを追加する（M20 段 7。同一 `(hash, decode)` が既に文書にあれば再利用する）。
/// 作業色空間が自動選定の `Srgb` かつ追加した素材が広色域（Display P3 / Adobe RGB / ProPhoto 等）なら `DisplayP3` へ引き上げる。
pub fn add_fixed_input(
    env: &EditorEnv<'_>,
    session: &str,
    hash: [u8; 32],
    decode: DecodeOptions,
) -> Result<FixedInputAdded, EditorError> {
    let editor = editor_of(env, session)?;
    let db = env.library.db();
    let layout = env.library.layout();
    let (blob_id, ext, _) = db
        .read(|c| ledger::blob_of(c, &hash))?
        .ok_or_else(|| EditorError::NotFound(format!("固定の素材（{}）", hex(&hash))))?;
    let format = format_id(&ext).ok_or_else(|| EditorError::Invalid {
        message: format!("固定の素材の形式（{ext}）を読めません"),
        issues: Vec::new(),
    })?;
    let options_digest = anchors::options_digest(&decode)?;
    let key = (Digest(hash), options_digest);

    // 既にプールにあるか軽く確認（なければ錠の外で読む）。音声セッションは即座に拒否する
    let already_pooled = {
        let guard = editor.lock_state();
        let st = guard.as_ref().ok_or(EditorError::NoSession)?;
        if st.needs_reopen {
            return Err(EditorError::Conflict(
                "版に戻したので、エディタを開き直してください".into(),
            ));
        }
        if st.audio.is_some() {
            return Err(EditorError::Invalid {
                message: "音声のエディタには固定の素材を足せません".into(),
                issues: Vec::new(),
            });
        }
        st.fixed_pool.contains_key(&key)
    };
    let freshly_loaded = if already_pooled {
        None
    } else {
        let anchor = db
            .read(|c| anchors::find(c, &hash, &options_digest))?
            .map(|a| {
                let path = layout.content_path(&a.hash, &a.ext);
                (a, path)
            });
        let limits = editor.runtime.preview(|e| e.limits().clone());
        let original_path = layout.content_path(&hash, &ext);
        let read = source::read(&source::SourceCx {
            runtime: &editor.runtime,
            codecs: &editor.codecs,
            original: &original_path,
            source: Digest(hash),
            format,
            opts: &decode,
            anchor,
            limits: &limits,
            mon: editor.cancel.as_ref(),
            shape: None,
            check_whole: false,
        })?;
        if !matches!(
            read.value,
            Value::Image(_) | Value::Frames(_) | Value::Font(_)
        ) {
            return Err(EditorError::Invalid {
                message: "固定の素材として足せるのは画像・フレーム列・フォントだけです".into(),
                issues: Vec::new(),
            });
        }
        let shape = read.value.shape();
        let input = FingerprintedInput::decoded(read.value, Digest(hash), &read.decoded);
        Some(LoadedFixed {
            input,
            shape,
            blob_id,
            format,
        })
    };

    let mut guard = editor.lock_state();
    if editor.cancel.canceled() {
        return Err(EditorError::Canceled);
    }
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    if st.needs_reopen {
        return Err(EditorError::Conflict(
            "版に戻したので、エディタを開き直してください".into(),
        ));
    }
    if st.audio.is_some() {
        return Err(EditorError::Invalid {
            message: "音声のエディタには固定の素材を足せません".into(),
            issues: Vec::new(),
        });
    }
    let inserted_into_pool = if let Some(loaded) = freshly_loaded
        && !st.fixed_pool.contains_key(&key)
    {
        register_fixed_external(st, &editor.runtime, &loaded.input.value)?;
        st.fixed_pool.insert(key, loaded);
        true
    } else {
        false
    };
    let shape = st
        .fixed_pool
        .get(&key)
        .map(|f| f.shape)
        .ok_or_else(|| EditorError::Failed("固定の素材プールに値がありません".into()))?;
    // §20.6：作業色空間が自動選定の Srgb で、追加する固定素材が広色域なら同じ 1 Undo 手の中で DisplayP3 へ自動引き上げする
    let promote_working_color_space = if !st.explicit_color_space
        && st.session.head().working_color_space() == Some(WorkingColorSpace::Srgb)
        && let Some(loaded) = st.fixed_pool.get(&key)
        && kura_engine::imaging::color::default_working_color_space(std::iter::once(
            &loaded.input.value,
        )) == WorkingColorSpace::DisplayP3
    {
        Some(WorkingColorSpace::DisplayP3)
    } else {
        None
    };
    let role = DocRole::Fixed { hash: Digest(hash) };
    let edit = Edit::AddInput {
        role: role.clone(),
        decode: decode.clone(),
        reuse_existing: true,
        promote_working_color_space,
    };
    let head_before = st.session.head_rev();
    let commit_res = editor
        .runtime
        .preview(|e| commit_doc_checked(e, st, edit, CommitMode::Step));
    if let Err(err) = commit_res {
        if inserted_into_pool && let Some(removed) = st.fixed_pool.remove(&key) {
            st.cache.unregister_external(&removed.input.value);
            let _ = st.lease.settle(&mut st.cache);
        }
        return Err(EditorError::from_engine("固定の素材を足せません", err));
    }
    let input_id = st
        .session
        .head()
        .find_input(&role, &decode)
        .ok_or_else(|| EditorError::Failed("追加した固定の素材スロットが見つかりません".into()))?;
    let draft_wants_head = !editor.autosave.is_off()
        && (st.session.is_dirty() || st.saving.is_some_and(|s| s.kind != SaveKind::Revert));
    let mut ensure_res: Result<(), EditorError> = Ok(());
    let mut head_protected_by_draft = false;
    if st.session.head_rev() != head_before {
        if draft_wants_head {
            match layers::merge::ensure_head_ephemeral_blobs_in_db(
                env.library,
                &editor.codecs,
                st,
                true,
            ) {
                Ok(out) => {
                    if !out.missing_in_db {
                        if !st.ephemeral_fixed_blobs.is_empty() {
                            editor.schedule_draft_immediate(st);
                        } else {
                            editor.schedule_draft(st);
                        }
                        head_protected_by_draft = true;
                    }
                }
                Err(err) => {
                    ensure_res = Err(err);
                }
            }
        } else if !st.ephemeral_fixed_blobs.is_empty() {
            editor.schedule_draft_immediate(st);
        } else {
            editor.schedule_draft(st);
        }
    } else {
        head_protected_by_draft = draft_wants_head;
    }
    layers::merge::release_unreferenced_ephemeral_blobs(env.library, st, !head_protected_by_draft);
    ensure_res?;
    Ok(FixedInputAdded {
        input_id,
        hash,
        shape,
        status: Editor::status(st),
        doc: Editor::report_doc(st),
    })
}

/// アイテム `item_id` の今の中身を固定の素材としてエディタへ足す（[`add_fixed_input`] のアイテム版）。
pub fn add_fixed_item(
    env: &EditorEnv<'_>,
    session: &str,
    item_id: i64,
    decode: DecodeOptions,
) -> Result<FixedInputAdded, EditorError> {
    let head = env
        .library
        .db()
        .read(|c| versions::head(c, item_id))?
        .ok_or_else(|| EditorError::NotFound(format!("アイテム {item_id}")))?;
    if head.trashed {
        return Err(EditorError::Conflict(
            "ゴミ箱のアイテムは固定の素材として使えません".into(),
        ));
    }
    add_fixed_input(env, session, head.hash, decode)
}

/// 主入力・固定素材プールへ足す外部値をキャッシュへ登録し、予算確保を精算する。
/// 失敗時は登録を取り消す前に総予算超過か（`TooLarge`）一時不足か（`Busy`）を判定してから巻き戻す。
fn register_fixed_external(
    st: &mut State,
    runtime: &EngineRuntime,
    value: &Value,
) -> Result<(), EditorError> {
    st.cache.register_external(value);
    if let Err(err) = st.lease.settle(&mut st.cache) {
        let over_total = st.cache.bytes() > runtime.budget().total();
        st.cache.unregister_external(value);
        let _ = st.lease.settle(&mut st.cache);
        return Err(if over_total {
            EditorError::TooLarge(err.to_string())
        } else {
            EditorError::Busy(err.to_string())
        });
    }
    Ok(())
}

/// セッション履歴（`session.referenced_inputs()`）および選択範囲（`selection.referenced_fixed_hashes()`）
/// のいずれからも参照されなくなった ML 固定素材の `BlobPin` を外して返す（解放は必ず `State` 錠の外で行う）。
/// 当該ハッシュが `fixed_pool` に残っていれば同時に `unregister_external` ＋精算して RAM も回収する（M26 段 3）。
fn sync_ml_pins(st: &mut State) -> Vec<crate::library::BlobPin> {
    if st.ml_pins.is_empty() {
        return Vec::new();
    }
    let mut live: std::collections::BTreeSet<[u8; 32]> = st.selection.referenced_fixed_hashes();
    for slot in st.session.referenced_inputs() {
        if let DocRole::Fixed { hash } = slot.role {
            live.insert(hash.0);
        }
    }
    let stale_hashes: Vec<[u8; 32]> = st
        .ml_pins
        .keys()
        .filter(|h| !live.contains(*h))
        .copied()
        .collect();
    if stale_hashes.is_empty() {
        return Vec::new();
    }
    let mut evicted = Vec::with_capacity(stale_hashes.len());
    let mut pool_removed = false;
    for h in stale_hashes {
        if let Some(pin) = st.ml_pins.remove(&h) {
            evicted.push(pin);
        }
        let digest = Digest(h);
        let keys: Vec<(Digest, [u8; 32])> = st
            .fixed_pool
            .keys()
            .filter(|(d, _)| *d == digest)
            .copied()
            .collect();
        for k in keys {
            if let Some(removed) = st.fixed_pool.remove(&k) {
                st.cache.unregister_external(&removed.input.value);
                pool_removed = true;
            }
        }
    }
    if pool_removed {
        settle(st);
    }
    evicted
}

/// `State` 錠を解放した**外**で退避済み `BlobPin` を drop し、1 件以上外れた場合は未参照 ML 固定素材を即回収する（M26 段 3）。
fn drop_ml_pins_outside_lock(library: &Library, pins: Vec<crate::library::BlobPin>) {
    if pins.is_empty() {
        return;
    }
    drop(pins);
    if let Err(err) = crate::edit::ml_assets::sweep_unreferenced(library) {
        tracing::warn!(%err, "未参照の ML 固定素材を回収できませんでした");
    }
}

/// 履歴全体（Undo・現在・Redo・仮の値）および選択範囲履歴のどこからも参照されていない固定素材プール項目を
/// 明示的に解放する（`unregister_external` ＋確保精算）。解放した件数を返す。
pub fn prune_fixed_pool(env: &EditorEnv<'_>, session: &str) -> Result<usize, EditorError> {
    let editor = editor_of(env, session)?;
    let (count, evicted_pins) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        let mut used = std::collections::BTreeSet::new();
        for slot in st.session.referenced_inputs() {
            if let DocRole::Fixed { hash } = slot.role
                && let Ok(d) = anchors::options_digest(&slot.decode)
            {
                used.insert((hash, d));
            }
        }
        if let Ok(default_opt) = anchors::options_digest(&DecodeOptions::default()) {
            for h in st.selection.referenced_fixed_hashes() {
                used.insert((Digest(h), default_opt));
            }
        }
        let stale: Vec<(Digest, [u8; 32])> = st
            .fixed_pool
            .keys()
            .filter(|k| !used.contains(*k))
            .copied()
            .collect();
        let count = stale.len();
        for key in stale {
            if let Some(removed) = st.fixed_pool.remove(&key) {
                st.cache.unregister_external(&removed.input.value);
            }
        }
        if count > 0 {
            settle(st);
        }
        let evicted = sync_ml_pins(st);
        (count, evicted)
    };
    drop_ml_pins_outside_lock(&editor.library, evicted_pins);
    Ok(count)
}

/// アイテムの版の一覧（版の順。まだ保存していなければ空）。
pub fn version_list(conn: &Connection, item_id: i64) -> crate::Result<Vec<VersionSummary>> {
    let kind = |k: VersionKind| match k {
        VersionKind::Original => "original",
        VersionKind::Edit => "edit",
        VersionKind::Revert => "revert",
    };
    let state = |s: FileState| match s {
        FileState::Hold => "hold",
        FileState::Waiting => "waiting",
        FileState::Kept => "kept",
        FileState::Released => "released",
    };
    Ok(versions::list(conn, item_id)?
        .into_iter()
        .map(|v| VersionSummary {
            version: v.version,
            kind: kind(v.kind),
            revert_to: v.revert_to,
            ext: v.ext,
            format: v.format,
            size_bytes: v.size_bytes,
            width: v.width,
            height: v.height,
            duration_ms: v.duration_ms,
            file_state: state(v.file_state),
            created_at: v.created_at,
        })
        .collect())
}

/// 下書きを置く間隔（テストは間引かない）。
fn draft_interval() -> Duration {
    if cfg!(test) {
        Duration::ZERO
    } else {
        autosave::INTERVAL
    }
}

/// エディタを開く（モジュールの説明）。前のエディタは閉じる。
pub fn open(env: &EditorEnv<'_>, req: &OpenRequest) -> Result<Opened, EditorError> {
    open_inner(env, req, None)
}

/// レシピ `recipe` の見本のモードで、アイテム `req.item_id` を開く（M14 段 7。docs/editing.md §4.3「見本で編集」）：アイテムの
/// 元（版 0 の空の文書）にレシピを継ぎ足した文書で開き、下書きは置かず・開かず（`req.from_draft` は見ない）、保存は断る。
/// N → 1 のレシピ・今の Kura で当てられないレシピは Invalid。前の保存が終わっていないアイテムは開かない（SavePending）。
pub fn open_recipe(
    env: &EditorEnv<'_>,
    req: &OpenRequest,
    recipe: i64,
) -> Result<Opened, EditorError> {
    open_inner(env, req, Some(recipe))
}

fn open_inner(
    env: &EditorEnv<'_>,
    req: &OpenRequest,
    recipe_id: Option<i64>,
) -> Result<Opened, EditorError> {
    let db = env.library.db();
    let item_id = req.item_id;
    let runtime = env
        .engine
        .runtime()
        .map_err(|e| EditorError::Unavailable(e.to_string()))?
        .clone();
    // 前のエディタを閉じる（取り置き・キャッシュを外してから開く）
    if let Some(old) = env.engine.take_editor(None) {
        old.shutdown();
    }
    let head = db
        .read(|c| versions::head(c, item_id))?
        .ok_or_else(|| EditorError::NotFound(format!("アイテム {item_id}")))?;
    if head.trashed {
        return Err(EditorError::Conflict(
            "ゴミ箱のアイテムは編集できません".into(),
        ));
    }
    if !matches!(head.kind, MediaKind::Image | MediaKind::Audio) {
        return Err(EditorError::Invalid {
            message: format!("{} は編集できません（画像と音声だけ）", head.kind.as_str()),
            issues: Vec::new(),
        });
    }
    // 同じアイテムの前の保存が終わっていなければ開かない（ADR-189）。開くと、その保存で古くなる土台の上で手を受け、下書きを
    // 置き換えてしまう。セッションを作らないので手は Rust に届かない（下書きは残り、終わったあとに開き直すと付け替わっている）
    if let Some(job) = db.read(|c| pending_save(c, item_id))? {
        return Err(EditorError::SavePending { job });
    }
    let recipe = match recipe_id {
        Some(id) => Some(recipe_sample(env, &runtime, id)?),
        None => None,
    };
    let draft = recipe
        .is_none()
        .then(|| {
            db.read(|c| {
                let Some(d) = drafts::get(c, item_id)? else {
                    return Ok(None);
                };
                let fresh = drafts::is_fresh(c, &d)?;
                Ok(Some((d, fresh)))
            })
        })
        .transpose()?
        .flatten();
    let mut info = DraftInfo {
        exists: draft.is_some(),
        fresh: draft.as_ref().is_some_and(|(_, f)| *f),
        updated_at: draft.as_ref().map(|(d, _)| d.updated_at),
        opened: false,
    };
    let (mut graph, base, fresh_doc) = match (&recipe, req.from_draft, &draft) {
        (Some((_, graph)), _, _) => (
            graph.clone(),
            Base {
                hash: head.hash,
                version: head.version,
            },
            false,
        ),
        (None, true, Some(_)) => {
            let opened = drafts::open(db, &runtime, item_id)?
                .ok_or_else(|| EditorError::NotFound(format!("アイテム {item_id} の下書き")))?;
            info.opened = true;
            info.fresh = opened.fresh;
            (opened.graph, opened.base, false)
        }
        (None, _, _) => {
            let (graph, fresh) = version_graph_fresh(env, &runtime, item_id, head.version)?;
            (
                graph,
                Base {
                    hash: head.hash,
                    version: head.version,
                },
                fresh,
            )
        }
    };
    let original = db
        .read(|c| versions::original(c, item_id))?
        .ok_or_else(|| EditorError::NotFound(format!("アイテム {item_id}")))?;
    let format = format_id(&original.ext).ok_or_else(|| EditorError::Invalid {
        message: format!("元の形式（{}）を読めません", original.ext),
        issues: Vec::new(),
    })?;
    let layout = env.library.layout();
    let original_path = layout.content_path(&original.hash, &original.ext);

    // 未編集（版 0・下書きなし・レシピなし）の PSD / 1 コマ Aseprite をレイヤー展開する（M22 段 3。初回 dirty = false）
    let mut layers_unfolded = false;
    let mut layer_import_warnings: Vec<LayerImportWarning> = Vec::new();
    if fresh_doc
        && head.kind == MediaKind::Image
        && recipe.is_none()
        && !req.flatten_layers
        && matches!(format, "psd" | "aseprite")
    {
        let limits = runtime.preview(|e| e.limits().clone());
        let open_codecs = env.engine.codecs();
        let shape_lease = source::admit_shape_work(
            &runtime,
            &open_codecs,
            &original_path,
            format,
            "レイヤー構造を読む",
        )?;
        let unfolded = layers::import::unfold_initial_layers(&original_path, format, &limits);
        drop(shape_lease);
        if let Some(unfolded) = unfolded? {
            graph = unfolded.graph;
            layer_import_warnings = unfolded.warnings;
            layers_unfolded = true;
        }
    } else if graph
        .inputs
        .iter()
        .any(|s| s.role == DocRole::Primary && s.decode.layer.is_some())
    {
        layers_unfolded = true;
    }

    check_doc(&graph)?;
    let output = graph
        .outputs
        .first()
        .map(|o| o.id)
        .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?;
    let opts = graph
        .inputs
        .iter()
        .find(|s| s.role == DocRole::Primary)
        .map(|slot| slot.decode.clone())
        .unwrap_or_default();
    // 試聴の置き場が持つ作業用のファイルは、同じ元（エディタと同じ鍵）なら開き終えるまで握って使い回す。違う元のものは
    // 握らず、置き場を空にして手放す（開く間にディスクを二重に使わない。M13 段 4B・その検証の直し）
    let _pcm_work = (head.kind == MediaKind::Audio)
        .then(|| env.engine.pcm_cache().work())
        .flatten()
        .filter(|w| {
            w.is_for(&audio::source::work_key(
                Digest(original.hash),
                format,
                &opts,
            ))
        });
    if head.kind == MediaKind::Audio {
        // M11 の試聴の置き場が丸ごと読んだ値とその予算を返す（エディタと二重に持たない）
        env.engine.pcm_cache().clear();
    }
    let options_digest = anchors::options_digest(&opts)?;
    let anchor = db.read(|c| anchors::find(c, &original.hash, &options_digest))?;
    // すべての主入力スロット（複数 Primary / DecodeOptions::layer 対応。M22 段 3）を重複排除して解決する
    let mut primary_parts: Vec<OpenPrimaryPart> = Vec::new();
    let mut seen_primary = std::collections::BTreeSet::new();
    for slot in &graph.inputs {
        if slot.role != DocRole::Primary {
            continue;
        }
        let opt_digest = anchors::options_digest(&slot.decode)?;
        if !seen_primary.insert(opt_digest) {
            continue;
        }
        let p_anchor = if opt_digest == options_digest {
            anchor.clone()
        } else {
            db.read(|c| anchors::find(c, &original.hash, &opt_digest))?
        };
        primary_parts.push(OpenPrimaryPart {
            opts: slot.decode.clone(),
            options_digest: opt_digest,
            anchor: p_anchor.map(|a| {
                let path = layout.content_path(&a.hash, &a.ext);
                (a, path)
            }),
        });
    }
    let facts = if head.kind == MediaKind::Audio {
        db.read(|c| Ok(audio::source::read_facts_stamp(c, &original.hash)?))?
    } else {
        None
    };
    // 既存の保存版・下書きに含まれる固定素材（InputRole::Fixed）をすべて解決しておく（M20 段 7）
    let mut fixed_parts: Vec<OpenFixedPart> = Vec::new();
    let mut seen_fixed = std::collections::BTreeSet::new();
    for slot in &graph.inputs {
        if let DocRole::Fixed { hash } = slot.role {
            let opt_digest = anchors::options_digest(&slot.decode)?;
            if !seen_fixed.insert((hash, opt_digest)) {
                continue;
            }
            let (blob_id, ext, _) = db
                .read(|c| ledger::blob_of(c, &hash.0))?
                .ok_or_else(|| EditorError::NotFound(format!("固定の素材（{}）", hex(&hash.0))))?;
            let fmt = format_id(&ext).ok_or_else(|| EditorError::Invalid {
                message: format!("固定の素材の形式（{ext}）を読めません"),
                issues: Vec::new(),
            })?;
            let f_anchor = db
                .read(|c| anchors::find(c, &hash.0, &opt_digest))?
                .map(|a| {
                    let path = layout.content_path(&a.hash, &a.ext);
                    (a, path)
                });
            // 下書き再開時、`edit_draft_blobs` のみから参照される PNG ブロブ（結合・平坦化で生成された
            // 一時固定ブロブ等）を識別し、再開後の削除→Undo→保存でも再登録・即時下書き保護が効くようにする。
            let ephemeral = info.opened
                && fmt == "png"
                && db.read(|c| is_draft_only_blob(c, blob_id, &hash.0))?;
            fixed_parts.push(OpenFixedPart {
                source: hash,
                blob_id,
                original_path: layout.content_path(&hash.0, &ext),
                format: fmt,
                opts: slot.decode.clone(),
                options_digest: opt_digest,
                anchor: f_anchor,
                ephemeral,
            });
        }
    }
    let pixel_art = db
        .read(|c| crate::asset::get(c, item_id))
        .map(|a| a.effective.pixel_art)
        .unwrap_or_else(|err| {
            tracing::warn!(%err, item_id, "ドット絵の判定を読めません（ドット絵でないとして開きます）");
            false
        });

    // ここからは閉じる・ほかを開く・開く途中の中止（`cancel_open`）で止まる（エディタを置き場に入れてから読む）
    let codecs = env.engine.codecs();
    let editor = Arc::new(Editor {
        id: session_id(),
        item_id,
        original_path: original_path.clone(),
        original_format: format,
        original_hash: Digest(original.hash),
        library: env.library.clone(),
        runtime: runtime.clone(),
        codecs: codecs.clone(),
        reservation: env.engine.reservation(),
        services: Arc::downgrade(env.engine),
        latest: Latest::new(),
        compare_latest: Latest::new(),
        selection_latest: Latest::new(),
        mask_latest: Latest::new(),
        layer_thumb_latest: Latest::new(),
        psd_export_cancel: Mutex::new(None),
        ml_cancel: Mutex::new(None),
        cancel: Arc::new(CancelFlag::default()),
        state: Mutex::new(None),
        opened: AtomicBool::new(false),
        published: Mutex::new(Published::default()),
        autosave: if recipe.is_some() {
            Autosave::off(env.library.clone(), item_id)
        } else {
            Autosave::start(env.library.clone(), item_id, draft_interval())
        },
        recipe: recipe_id,
    });
    env.engine.install_editor(editor.clone());
    // 置いたあとに確かめ直す（上の確かめと置くまでの間に、このアイテムを含む一括が積まれたら開かない。一括を積む口は置き場の
    // 錠を持ったまま開いているアイテムを読んで行を入れるので、置く前に積んだ一括はここで見え、置いたあとに積む一括は Open で
    // 飛ばす。M14 段 4 の検証の直し）
    let pending = db
        .read(|c| pending_save(c, item_id))
        .map_err(EditorError::from)
        .and_then(|found| match found {
            Some(job) => Err(EditorError::SavePending { job }),
            None => Ok(()),
        });
    if let Err(err) = pending {
        if let Some(e) = env.engine.take_editor(Some(&editor.id)) {
            e.shutdown();
        } else {
            editor.shutdown();
        }
        return Err(err);
    }
    let result = finish_open(
        &editor,
        OpenParts {
            graph,
            base,
            output,
            original_path,
            source: Digest(original.hash),
            format,
            opts,
            options_digest,
            anchor: anchor.map(|a| {
                let path = layout.content_path(&a.hash, &a.ext);
                (a, path)
            }),
            primary_inputs: primary_parts,
            layers_unfolded,
            pixel_art,
            from_draft: info.opened,
            fresh_image_doc: fresh_doc && head.kind == MediaKind::Image,
            audio: head.kind == MediaKind::Audio,
            facts,
            peaks_path: (head.kind == MediaKind::Audio)
                .then(|| layout.peaks_path(&crate::library::hex(&original.hash))),
            work_pcm: (head.kind == MediaKind::Audio).then(|| env.engine.work_pcm().clone()),
            fixed_inputs: fixed_parts,
        },
        &req.viewport,
    );
    match result {
        Ok((source, outcome)) => Ok(Opened {
            session: editor.id.clone(),
            item_id,
            base_version: base.version,
            source,
            original_format: format.to_string(),
            pixel_art,
            draft: info,
            outcome,
            recipe: recipe.map(|(sample, _)| sample),
            layers_unfolded,
            layer_import_warnings,
        }),
        Err(err) => {
            if let Some(e) = env.engine.take_editor(Some(&editor.id)) {
                e.shutdown();
            } else {
                editor.shutdown();
            }
            Err(err)
        }
    }
}

/// 開くときに読み込む主入力 1 件分（複数 `Primary` スロット対応。M22 段 3）。
struct OpenPrimaryPart {
    opts: DecodeOptions,
    options_digest: [u8; 32],
    anchor: Option<(anchors::Anchor, std::path::PathBuf)>,
}

/// 開くのに読んだもの。
struct OpenParts {
    graph: Graph,
    base: Base,
    output: OutputId,
    original_path: std::path::PathBuf,
    source: Digest,
    format: &'static str,
    opts: kura_engine::doc::DecodeOptions,
    /// 読み方の設定のダイジェスト（`anchors::options_digest`。保存に貸す入力の鍵）。
    options_digest: [u8; 32],
    anchor: Option<(anchors::Anchor, std::path::PathBuf)>,
    /// 文書内のユニークな主入力スロット一覧（M22 段 3）。
    primary_inputs: Vec<OpenPrimaryPart>,
    /// PSD / 1 コマ Aseprite をレイヤー展開した文書か。
    layers_unfolded: bool,
    pixel_art: bool,
    from_draft: bool,
    /// 未編集の元画像から新規に開く文書（M20 段 6：既定の作業色空間を割り当てる）。
    fresh_image_doc: bool,
    /// 音声のアイテム。
    audio: bool,
    /// 元の中身の事実の行の読み取りの記録（音声だけ）。
    facts: Option<audio::source::FactsStamp>,
    /// ライブラリの解析の波形の段のファイル（音声だけ）。
    peaks_path: Option<std::path::PathBuf>,
    /// 作業用の PCM の置き場（音声だけ。直接読めない形式の長い音声を作業用のファイルから開く）。
    work_pcm: Option<Arc<crate::edit::work_pcm::WorkPcmStore>>,
    /// 既存の文書（保存版・下書き）に含まれる固定の素材（M20 段 7）。
    fixed_inputs: Vec<OpenFixedPart>,
}

/// 開くときに読み込む固定の素材 1 件分。
struct OpenFixedPart {
    source: Digest,
    blob_id: i64,
    original_path: std::path::PathBuf,
    format: &'static str,
    opts: DecodeOptions,
    options_digest: [u8; 32],
    anchor: Option<(anchors::Anchor, std::path::PathBuf)>,
    /// 下書き再開時点で `edit_draft_blobs` 専有の一時固定 PNG ブロブか。
    ephemeral: bool,
}

/// ブロブが `edit_draft_blobs` 以外の永続・ジョブ参照元（`items`・`item_versions`・`item_version_inputs`・
/// `edit_anchors`・`edit_job_blobs`）を 1 件も持たないか判定する。
fn is_draft_only_blob(
    conn: &rusqlite::Connection,
    blob_id: i64,
    hash: &[u8; 32],
) -> crate::Result<bool> {
    let other_refs: i64 = conn.query_row(
        "SELECT
            (SELECT EXISTS(SELECT 1 FROM items WHERE hash = ?1))
          + (SELECT EXISTS(SELECT 1 FROM item_versions WHERE file_blob_id = ?2))
          + (SELECT EXISTS(SELECT 1 FROM item_version_inputs WHERE blob_id = ?2))
          + (SELECT EXISTS(SELECT 1 FROM edit_anchors WHERE blob_id = ?2))
          + (SELECT EXISTS(SELECT 1 FROM edit_job_blobs WHERE blob_id = ?2))",
        rusqlite::params![hash.as_slice(), blob_id],
        |r| r.get(0),
    )?;
    Ok(other_refs == 0)
}

/// 元を読み、状態を作って最初の表示を描く。
fn finish_open(
    editor: &Editor,
    parts: OpenParts,
    vp: &Viewport,
) -> Result<(SourceInfo, StepOutcome), EditorError> {
    let runtime = &editor.runtime;
    let limits = runtime.preview(|e| e.limits().clone());
    let started = Instant::now();
    let mut primary_pool: BTreeMap<[u8; 32], LoadedPrimary> = BTreeMap::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut audio_info: Option<audio::source::InputInfo> = None;
    let mut first_primary_value: Option<kura_engine::Value> = None;

    let single_standard = parts.audio
        || (parts.primary_inputs.len() == 1 && parts.primary_inputs[0].opts.layer.is_none());
    if single_standard {
        let read = read_input(editor, &parts, &limits)?;
        warnings.extend(read.warnings);
        audio_info = read.audio;
        let sh = read.input.value.shape();
        first_primary_value = Some(read.input.value.clone());
        let key = parts
            .primary_inputs
            .first()
            .map_or(parts.options_digest, |p| p.options_digest);
        primary_pool.insert(
            key,
            LoadedPrimary {
                input: read.input,
                shape: sh,
            },
        );
    } else {
        // 複数 Primary（展開レイヤー群）：アンカーなし分を 1 パス一括デコード、アンカーあり分は個別アンカー読み
        let mut batch_parts: Vec<&OpenPrimaryPart> = Vec::new();
        for pp in &parts.primary_inputs {
            if pp.anchor.is_some() {
                let p_read = source::read(&source::SourceCx {
                    runtime,
                    codecs: &editor.codecs,
                    original: &parts.original_path,
                    source: parts.source,
                    format: parts.format,
                    opts: &pp.opts,
                    anchor: pp.anchor.clone(),
                    limits: &limits,
                    mon: editor.cancel.as_ref(),
                    shape: None,
                    check_whole: false,
                })?;
                warnings.extend(p_read.warnings);
                let sh = p_read.value.shape();
                if first_primary_value.is_none() {
                    first_primary_value = Some(p_read.value.clone());
                }
                let p_input =
                    FingerprintedInput::decoded(p_read.value, parts.source, &p_read.decoded);
                primary_pool.insert(
                    pp.options_digest,
                    LoadedPrimary {
                        input: p_input,
                        shape: sh,
                    },
                );
            } else {
                batch_parts.push(pp);
            }
        }
        if !batch_parts.is_empty() {
            let opts_list: Vec<DecodeOptions> =
                batch_parts.iter().map(|p| p.opts.clone()).collect();
            let decoded_batch = source::read_batch(
                runtime,
                &editor.codecs,
                &parts.original_path,
                parts.format,
                &opts_list,
                &limits,
                editor.cancel.as_ref(),
            )?;
            for (pp, (val, stamp)) in batch_parts.into_iter().zip(decoded_batch) {
                let sh = val.shape();
                if first_primary_value.is_none() {
                    first_primary_value = Some(val.clone());
                }
                let p_input = FingerprintedInput::decoded(val, parts.source, &stamp);
                primary_pool.insert(
                    pp.options_digest,
                    LoadedPrimary {
                        input: p_input,
                        shape: sh,
                    },
                );
            }
        }
    }

    let mut fixed_pool: BTreeMap<(Digest, [u8; 32]), LoadedFixed> = BTreeMap::new();
    for fp in &parts.fixed_inputs {
        let f_read = source::read(&source::SourceCx {
            runtime,
            codecs: &editor.codecs,
            original: &fp.original_path,
            source: fp.source,
            format: fp.format,
            opts: &fp.opts,
            anchor: fp.anchor.clone(),
            limits: &limits,
            mon: editor.cancel.as_ref(),
            shape: None,
            check_whole: false,
        })?;
        warnings.extend(f_read.warnings);
        let f_shape = f_read.value.shape();
        let f_input = FingerprintedInput::decoded(f_read.value, fp.source, &f_read.decoded);
        fixed_pool.insert(
            (fp.source, fp.options_digest),
            LoadedFixed {
                input: f_input,
                shape: f_shape,
                blob_id: fp.blob_id,
                format: fp.format,
            },
        );
    }
    let mut graph = parts.graph.clone();
    let default_wcs = kura_engine::imaging::color::default_working_color_space(
        primary_pool
            .values()
            .map(|p| &p.input.value)
            .chain(fixed_pool.values().map(|f| &f.input.value)),
    );
    if parts.fresh_image_doc && graph.working_color_space.is_none() {
        graph.working_color_space = Some(default_wcs);
    }
    // 既存の保存版・下書きで、広色域入力を含むのに明示的に Srgb が保存されていた場合は自動昇格を抑制する
    let explicit_color_space = !parts.fresh_image_doc
        && graph.working_color_space == Some(WorkingColorSpace::Srgb)
        && default_wcs == WorkingColorSpace::DisplayP3;
    let mut inputs = BTreeMap::new();
    let mut shapes = BTreeMap::new();
    for slot in &graph.inputs {
        match slot.role {
            DocRole::Primary => {
                let opt_digest = anchors::options_digest(&slot.decode)?;
                if let Some(loaded) = primary_pool.get(&opt_digest) {
                    inputs.insert(slot.id, loaded.input.clone());
                    shapes.insert(slot.id, loaded.shape);
                }
            }
            DocRole::Fixed { hash } => {
                let opt_digest = anchors::options_digest(&slot.decode)?;
                if let Some(loaded) = fixed_pool.get(&(hash, opt_digest)) {
                    inputs.insert(slot.id, loaded.input.clone());
                    shapes.insert(slot.id, loaded.shape);
                }
            }
            DocRole::Selection => {}
        }
    }
    let (session, plan) = runtime.preview(|e| {
        let mut session =
            EditSession::open(e, &graph, Digest(parts.base.hash), HistoryLimits::default())
                .map_err(|err| EditorError::from_engine("文書を開けません", err))?;
        if parts.from_draft {
            // 下書きはまだ保存していない文書
            session.clear_saved();
        }
        let plan = e
            .compile_snapshot(session.current(), &shapes, None)
            .map_err(|issues| {
                EditorError::from_engine("文書を描けません", EngineError::Invalid(issues))
            })?;
        Ok::<_, EditorError>((session, plan))
    })?;
    let source_info = if parts.layers_unfolded || parts.primary_inputs.len() > 1 {
        let canvas_shape = plan
            .output_shapes()
            .into_iter()
            .find(|(id, _)| *id == parts.output)
            .map(|(_, s)| s)
            .or_else(|| shapes.values().next().copied())
            .ok_or_else(|| EditorError::Failed("文書の出力形がありません".into()))?;
        source_info_from_shape(&canvas_shape)
    } else {
        let v = first_primary_value
            .ok_or_else(|| EditorError::Failed("主入力の値がありません".into()))?;
        let sh = v.shape();
        source_info(&sh, v, audio_info.as_ref())
    };
    let rev = session.rev();
    let reported = (session.current().clone(), rev);
    let audio_state = audio_info.map(|info| {
        let base = audio_base(editor, &parts, &info, &plan, &shapes, &inputs);
        audio::AudioState {
            input: info,
            peaks: audio::peaks::PeaksJob::new(base),
            measure: audio::measure::MeasureJob::default(),
            last_area: Default::default(),
            held: None,
            solve: None,
            stale: false,
            solve_failed: None,
            spec: Default::default(),
            dynamics: Default::default(),
            audition: Default::default(),
            #[cfg(test)]
            script: None,
        }
    });
    // 開く文書が参照している ML 固定素材を `State` 錠取得前にピン保護する（ロック順: ingest_guard → BlobPin → Db）。
    // `ml_pins` を `guard` より前に宣言し、早期 Err リターン時も必ず `guard` が先に drop される順序を保つ（M26 段 3）。
    let mut ml_pins: BTreeMap<[u8; 32], crate::library::BlobPin> = BTreeMap::new();
    if !parts.fixed_inputs.is_empty() {
        let _ingest = editor.library.ingest_guard();
        let db = editor.library.db();
        for fp in &parts.fixed_inputs {
            if ml_pins.contains_key(&fp.source.0) {
                continue;
            }
            if db
                .read(|c| crate::edit::ml_assets::has_asset_for_hash(c, &fp.source.0))
                .unwrap_or(false)
            {
                let pin = editor.library.pin_blob(fp.source.0);
                ml_pins.insert(fp.source.0, pin);
            }
        }
    }
    let had_ml_activity = !ml_pins.is_empty();
    // 閉じる・ほかを開くのと競らないよう、錠の中で中止を確かめてから取り置き・確保を立てる
    let mut guard = editor.lock_state();
    if editor.cancel.canceled() {
        return Err(EditorError::Canceled);
    }
    let budget = runtime.budget();
    let mut cache = NodeCache::new(0);
    for loaded in primary_pool.values() {
        cache.register_external(&loaded.input.value);
    }
    for loaded in fixed_pool.values() {
        cache.register_external(&loaded.input.value);
    }
    let reserved = default_reserved(budget.total());
    editor
        .reservation
        .hold(budget, &editor.id, reserved)
        .map_err(|e| EditorError::from_engine("取り置きを立てられません", e))?;
    let lease = match runtime.open_cache(&mut cache, reserved) {
        Ok(lease) => lease,
        Err(e) => {
            editor.reservation.release(budget, &editor.id);
            return Err(if cache.bytes() > budget.total() {
                EditorError::TooLarge(e.to_string())
            } else {
                EditorError::Busy(e.to_string())
            });
        }
    };
    let mut ephemeral_fixed_blobs = BTreeMap::new();
    for fp in &parts.fixed_inputs {
        if fp.ephemeral {
            ephemeral_fixed_blobs.insert(
                fp.source,
                EphemeralBlobOrigin {
                    created_in_session: false,
                },
            );
        }
    }
    let mut st = State {
        session,
        inputs,
        shapes,
        primary_pool,
        fixed_pool,
        ephemeral_fixed_blobs,
        ml_pins,
        ml_remembered_generators: BTreeMap::new(),
        ml_remembered_hash_generators: BTreeMap::new(),
        ml_meta_cache: BTreeMap::new(),
        had_ml_activity,
        cache,
        lease,
        output: parts.output,
        plans: vec![(rev, plan.clone())],
        plan,
        plan_rev: rev,
        view: None,
        view_rev: None,
        resolved_sizes: Vec::new(),
        compare_view: None,
        selection: selection::SelectionState::new(),
        paint_stream: None,
        reported,
        base: parts.base,
        pixel_art: parts.pixel_art,
        explicit_color_space,
        saving: None,
        needs_reopen: false,
        audio: audio_state,
        histograms: Vec::new(),
    };
    if let (Some(a), Some(input)) = (&st.audio, st.inputs.get(&InputId(0))) {
        editor.lock_published().input = Some((input.value.clone(), a.input.decoder.clone()));
        // 土台は最初の世代（下書きから開いて手があれば、直し終えるまでの仮の段）
        if let Some((generation, base)) = a.peaks.shown() {
            editor.publish_peaks(generation, base);
        }
    }
    let ticket = editor.latest.issue(editor.cancel.clone());
    let view = editor.render(&mut st, vp, &ticket);
    let selection = selection::sync_after_step(editor, &mut st, &vp.image());
    let full = doc_delta(None, st.session.current());
    let status = Editor::status(&st);
    lend_audio_input(editor, &parts, &st);
    *guard = Some(st);
    editor.opened.store(true, Ordering::Release);
    drop(guard);
    let view = view?;
    tracing::info!(
        session = editor.id,
        item_id = editor.item_id,
        ms = started.elapsed().as_secs_f64() * 1000.0,
        "エディタを開きました"
    );
    Ok((
        source_info,
        StepOutcome {
            status,
            created: Vec::new(),
            rejected: None,
            doc: full,
            view,
            notices: warnings,
            selection,
        },
    ))
}

/// 開いた音声の入力を保存に貸す（M13 段 4C。`EngineServices::lend_input`。貸す形と貸すものは `audio::source::lent_input`）。
/// `finish_open` が状態の錠の中で、中止を確かめたあとに呼ぶ（閉じるのが引き上げるのは錠を取ったあとなので、貸し残さない）。
fn lend_audio_input(editor: &Editor, parts: &OpenParts, st: &State) {
    let (Some(a), Some(input)) = (&st.audio, st.inputs.get(&InputId(0))) else {
        return;
    };
    let cx = audio::source::LendCx {
        item_id: editor.item_id,
        source: parts.source,
        format: parts.format,
        options_digest: parts.options_digest,
        anchor: parts.anchor.as_ref().map(|(anchor, _)| anchor),
    };
    let Some(lent) = audio::source::lent_input(&cx, input, &a.input) else {
        return;
    };
    if let Some(services) = editor.services.upgrade() {
        services.lend_input(&editor.id, lent);
    }
}

/// 波形の段の土台（ライブラリの解析の段）：頭が元（版 0）・入力の記録の値のダイジェストが事実の行と同じ・出力に量子化が
/// ない、をすべて満たせば、段のファイル（長い音声は粗い段だけのことがある。`audio::peaks::read_base`）と、空の文書から
/// 今の文書までに変わった区間（`Engine::delta`）。ほかは None。
fn audio_base(
    editor: &Editor,
    parts: &OpenParts,
    info: &audio::source::InputInfo,
    plan: &Plan,
    shapes: &BTreeMap<InputId, Shape>,
    inputs: &BTreeMap<InputId, FingerprintedInput>,
) -> Option<(
    Arc<kura_engine::analysis::audio::peaks::Peaks>,
    audio::peaks::Dirty,
)> {
    let facts = parts.facts.as_ref()?;
    let decoded = info.decoded.as_ref()?;
    if parts.base.version != 0 || decoded.value_digest.0 != facts.value_digest {
        return None;
    }
    let path = parts.peaks_path.as_ref()?;
    let peaks = audio::peaks::read_base(path, info.rate, info.channels, info.frames)?;
    let empty = Graph::new_single();
    let dirty = editor
        .runtime
        .preview(|e| {
            let p0 = e.compile(&empty, shapes).ok()?;
            let delta = e.delta(&p0, inputs, plan, inputs).ok()?;
            delta.outputs.into_iter().find(|(o, _)| *o == parts.output)
        })
        .map(|(_, area)| audio::peaks::Dirty::of_area(&area))?;
    Some((peaks, dirty))
}

/// 読んだ入力（音声なら元の要約も）。
struct ReadInput {
    input: FingerprintedInput,
    audio: Option<audio::source::InputInfo>,
    warnings: Vec<String>,
}

/// 元を読む：音声は遅延の源で開けるならそれ（[`audio::source::open_lazy`]）、アンカーのない長い音声は作業用のファイル
/// （[`read_work`]）、ほかは今の道（丸ごと読む。`source::read`）。アンカーのない短い音声は、境の判定で段ごとに確保して読んだ
/// 形を今の道に渡して読み直さない（段 7）。音声は今の道が、試す読み方の形（アンカーの見出し・確保して読んだ元の形）で
/// 丸ごと読む上限を確かめる（アンカーが遅延で使えなかった長い音声は TooLarge。元の形を先に読まない）。
fn read_input(
    editor: &Editor,
    parts: &OpenParts,
    limits: &kura_engine::Limits,
) -> Result<ReadInput, EditorError> {
    let runtime = &editor.runtime;
    // 確保の中で読んだ元の形（あれば今の道で読み直さない）
    let mut known: Option<Shape> = None;
    if parts.audio {
        let lazy = runtime.preview(|_| {
            audio::source::open_lazy(&audio::source::LazyCx {
                codecs: &editor.codecs,
                original: &parts.original_path,
                source: parts.source,
                format: parts.format,
                opts: &parts.opts,
                anchor: parts.anchor.as_ref(),
                facts: parts.facts.as_ref(),
                limits,
                threads: runtime.preview_threads(),
                budget_total: runtime.budget().total(),
                mon: editor.cancel.as_ref(),
            })
        })?;
        if let Some(o) = lazy {
            return Ok(ReadInput {
                input: o.input,
                audio: Some(o.info),
                warnings: Vec::new(),
            });
        }
        // アンカーのないものは作業用のファイルの道を試す。短い（か音声でない）なら、段ごとに確保して読んだ形を今の道に渡す
        if parts.anchor.is_none()
            && let Some(store) = &parts.work_pcm
        {
            match read_work(editor, parts, store, limits)? {
                WorkRead::Opened(o) => {
                    let o = *o;
                    return Ok(ReadInput {
                        input: o.input,
                        audio: Some(o.info),
                        warnings: Vec::new(),
                    });
                }
                WorkRead::Short(shape) => known = Some(shape),
            }
        }
    }
    let read = source::read(&source::SourceCx {
        runtime,
        codecs: &editor.codecs,
        original: &parts.original_path,
        source: parts.source,
        format: parts.format,
        opts: &parts.opts,
        anchor: parts.anchor.clone(),
        limits,
        mon: editor.cancel.as_ref(),
        shape: known,
        check_whole: parts.audio,
    })?;
    if parts.audio != matches!(read.value, kura_engine::Value::Audio(_)) {
        return Err(EditorError::Invalid {
            message: "アイテムの種類と元の中身（音声か）が合いません".into(),
            issues: Vec::new(),
        });
    }
    let audio = match &read.value {
        kura_engine::Value::Audio(a) if parts.audio => Some(audio::source::InputInfo {
            rate: a.rate(),
            channels: u16::try_from(a.channels()).unwrap_or(u16::MAX),
            frames: a.frames() as u64,
            decoder: read.decoded.codec.clone(),
            lazy: false,
            decoded: Some(read.decoded.clone()),
            work: None,
        }),
        _ => None,
    };
    Ok(ReadInput {
        input: FingerprintedInput::decoded(read.value, parts.source, &read.decoded),
        audio,
        warnings: read.warnings,
    })
}

/// [`read_work`] の結果。
enum WorkRead {
    /// 作業用のファイルから遅延で開いた。
    Opened(Box<audio::source::OpenedAudio>),
    /// 短い（値が境以下）か音声でない：段ごとに確保して読んだ形（呼び手が今の道に渡して丸ごと読む。読み直さない）。
    Short(Shape),
}

/// 直接読めない形式（アンカーなし）の音声：値が `work_threshold` を超えれば作業用のファイルにして遅延の源で開く（同じ鍵の
/// ものがあれば使い回す）。短ければ、読んだ形（呼び手が丸ごと読む）。作る間の予算は対話の枠で待たずに確保し、閉じる・ほかを
/// 開くと止まる（`editor.cancel`）。
fn read_work(
    editor: &Editor,
    parts: &OpenParts,
    store: &crate::edit::work_pcm::WorkPcmStore,
    limits: &kura_engine::Limits,
) -> Result<WorkRead, EditorError> {
    let runtime = &editor.runtime;
    let started = Instant::now();
    let total = runtime.budget().total();
    let threads = runtime.preview_threads();
    let cx = audio::source::WorkCx {
        runtime,
        codecs: &editor.codecs,
        store,
        path: &parts.original_path,
        source: parts.source,
        format: parts.format,
        opts: &parts.opts,
        limits,
        mon: editor.cancel.as_ref(),
    };
    let handle = match store.find(&cx.key()) {
        // 試聴の /pcm が作ったもの（作られるのは長いものだけ）
        Some(h) => h,
        None => {
            let (shape, stage) = audio::source::read_shape_staged(&cx, None)?
                .map_err(|e| EditorError::from_engine("元の大きさを読めません", e))?;
            // 短い・音声でない（種類が合わない）ものは今の道へ（丸ごと読み、種類は読んだ値で確かめる。形は読み直さない）
            if !matches!(shape, Shape::Audio { .. })
                || shape.value_bytes() <= audio::source::work_threshold(total)
            {
                return Ok(WorkRead::Short(shape));
            }
            audio::source::make_work(&cx, shape, stage)?
        }
    };
    let opened = audio::source::open_work(handle, limits, threads, total)?;
    tracing::debug!(
        path = %opened.work.path().display(),
        ms = started.elapsed().as_secs_f64() * 1000.0,
        "元を作業用のファイルから開きました"
    );
    audio::source::work_input(opened, parts.source).map(|o| WorkRead::Opened(Box::new(o)))
}

/// 展開済み多レイヤー文書の出力形からキャンバス基準の `SourceInfo` を組む（M22 段 3）。
fn source_info_from_shape(shape: &Shape) -> SourceInfo {
    let (width, height) = shape_size(shape);
    let fmt_str = |fmt: kura_engine::value::PixelFormat| -> String {
        use kura_engine::value::PixelFormat::*;
        match fmt {
            Gray8 => "gray8",
            GrayA8 => "grayA8",
            Rgb8 => "rgb8",
            Rgba8 => "rgba8",
            Gray16 => "gray16",
            GrayA16 => "grayA16",
            Rgb16 => "rgb16",
            Rgba16 => "rgba16",
            Indexed8 => "indexed8",
        }
        .to_string()
    };
    match *shape {
        Shape::Image { fmt, .. } => SourceInfo {
            kind: "image",
            width,
            height,
            frames: None,
            format: Some(fmt_str(fmt)),
            audio: None,
        },
        Shape::Frames { count, fmt, .. } => SourceInfo {
            kind: "frames",
            width,
            height,
            frames: Some(count.max()),
            format: Some(fmt_str(fmt)),
            audio: None,
        },
        Shape::Audio { .. } => SourceInfo {
            kind: "audio",
            width: 0,
            height: 0,
            frames: None,
            format: None,
            audio: None,
        },
        Shape::Font { .. } => SourceInfo {
            kind: "font",
            width: 0,
            height: 0,
            frames: None,
            format: None,
            audio: None,
        },
    }
}

/// 元の形の要約。
fn source_info(
    shape: &Shape,
    value: kura_engine::Value,
    audio: Option<&audio::source::InputInfo>,
) -> SourceInfo {
    let (width, height) = shape_size(shape);
    let meta = match &value {
        kura_engine::Value::Audio(a) => Some(a.meta.clone()),
        _ => None,
    };
    let format = PartialValue::full(value);
    match shape {
        Shape::Image { .. } => SourceInfo {
            kind: "image",
            width,
            height,
            frames: None,
            format: format_name(&format),
            audio: None,
        },
        Shape::Frames { count, .. } => SourceInfo {
            kind: "frames",
            width,
            height,
            frames: Some(count.max()),
            format: format_name(&format),
            audio: None,
        },
        Shape::Audio { .. } => {
            let meta = meta.unwrap_or_default();
            SourceInfo {
                kind: "audio",
                width,
                height,
                frames: None,
                format: None,
                audio: audio.map(|a| AudioSourceInfo {
                    rate: a.rate,
                    channels: a.channels,
                    frames: a.frames,
                    bits: meta.source.map(|s| s.bits),
                    float: meta.source.is_some_and(|s| s.float),
                    loop_range: meta.loop_range.map(|l| (l.start, l.end)),
                    decoder: a.decoder.clone(),
                    lazy: a.lazy,
                }),
            }
        }
        Shape::Font { .. } => SourceInfo {
            kind: "font",
            width: 0,
            height: 0,
            frames: None,
            format: None,
            audio: None,
        },
    }
}

/// テストの補助（描画の動作の JSON）。
#[cfg(test)]
pub(crate) mod tests_support {
    use kura_engine::geom::IPoint;
    use kura_engine::paint::stroke::{Brush, BrushShape};
    use kura_engine::paint::{Blend, PaintAction, PaintColor, PointList, Tool};

    /// ペンのストローク（1px・置き換え）。
    pub fn stroke(points: &[(i64, i64)], rgba: [u8; 4]) -> serde_json::Value {
        serde_json::to_value(PaintAction::Stroke {
            tool: Tool::Pen,
            color: Some(PaintColor::Rgba(rgba)),
            blend: Blend::Replace,
            brush: Brush {
                shape: BrushShape::Square,
                size: 1,
            },
            pixel_perfect: false,
            frame: 0,
            points: PointList(points.iter().map(|&(x, y)| IPoint { x, y }).collect()),
        })
        .unwrap()
    }
}

#[cfg(test)]
mod fixed_budget_tests {
    use super::*;
    use crate::edit::services::fake::FakeEngineFactory;
    use kura_engine::budget::Class;
    use kura_engine::testgen::InputGen;
    use kura_engine::value::PixelFormat;

    /// `register_fixed_external` が `unregister_external` より前に総予算超過を判定し、
    /// 総予算超えで `TooLarge`・一時不足で `Busy` を返してキャッシュ計上を綺麗に巻き戻す（M20 段 7）。
    #[test]
    fn register_fixed_external_distinguishes_too_large_and_busy_and_rolls_back() {
        let huge = InputGen::PixelSprite {
            w: 1024,
            h: 768,
            fmt: PixelFormat::Rgba8,
            seed: 2,
        }
        .generate()
        .unwrap(); // 3 MiB > 2 MiB 総予算
        let mid = InputGen::PixelSprite {
            w: 512,
            h: 512,
            fmt: PixelFormat::Rgba8,
            seed: 3,
        }
        .generate()
        .unwrap(); // 1 MiB <= 2 MiB 総予算

        let env = crate::edit::save_tests::Env::with(
            FakeEngineFactory::default().with_budget(2 << 20),
            None,
        );
        let (a, _, _) = env.png(1);
        let eenv = EditorEnv {
            library: &env.lib,
            jobs: &env.jobs,
            engine: &env.engine,
        };
        let vp = Viewport::Image(ImageViewport {
            scale: 1.0,
            interacting: false,
            rect: None,
            frame: 0,
            focus: None,
        });
        let opened = open(
            &eenv,
            &OpenRequest {
                item_id: a,
                from_draft: false,
                flatten_layers: false,
                viewport: vp,
            },
        )
        .unwrap();
        let ed = editor_of(&eenv, &opened.session).unwrap();
        {
            let mut g = ed.lock_state();
            let st = g.as_mut().unwrap();
            let before = st.cache.bytes();
            // 1. 総予算超過（3 MiB > 2 MiB）→ TooLarge かつキャッシュ巻き戻し
            let err = register_fixed_external(st, &ed.runtime, &huge).unwrap_err();
            assert!(matches!(err, EditorError::TooLarge(_)), "{err:?}");
            assert_eq!(st.cache.bytes(), before);

            // 2. 別の一括確保で残量が足りないだけ（1 MiB <= 2 MiB 総予算）→ Busy かつキャッシュ巻き戻し
            let bulk_hold = ed
                .runtime
                .budget()
                .try_acquire(1 << 20, Class::Bulk)
                .unwrap();
            let err_busy = register_fixed_external(st, &ed.runtime, &mid).unwrap_err();
            assert!(matches!(err_busy, EditorError::Busy(_)), "{err_busy:?}");
            assert_eq!(st.cache.bytes(), before);
            drop(bulk_hold);
        }
        close(&env.engine, &opened.session);
    }
}
