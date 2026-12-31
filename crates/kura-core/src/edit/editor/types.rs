//! エディタの公開型（エラー・編集操作・状態・表示結果・開く/保存のリクエストと応答）。

use std::sync::Arc;

use kura_engine::doc::NodeId;
use kura_engine::session::{CommitMode, Edit};
use kura_engine::{EngineError, Issue};
use serde_json::Value as Json;

use super::super::EngineServices;
use super::audio;
use super::layers::{
    ChainTarget, LayerImportWarning, LayerMaskInit, LayerMode, LayerResizeSpec, PaintTarget,
};
use super::selection::SelectionSummary;
use super::view::{DocDelta, ViewInfo, Viewport};
use crate::CoreError;
use crate::jobs::{JobId, JobManager};
use crate::library::{Library, LibrarySession};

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

/// エディタのエラー（src-tauri が `AppError` の code に変換する）。
#[derive(Debug, thiserror::Error)]
pub enum EditorError {
    /// エディタがない（閉じた・別のアイテムを開いた・開いている途中）。
    #[error("エディタがありません（閉じたか、別のアイテムを開きました）")]
    NoSession,
    /// エンジンを使えない。
    #[error("エンジンを使えません: {0}")]
    Unavailable(String),
    /// 必要な Core ML モデルが未導入または破損している（UI が設定画面「AIモデル」へ誘導する）。
    #[error("{message}")]
    ModelUnavailable {
        model_id: String,
        corrupt: bool,
        message: String,
    },
    #[error("見つかりません: {0}")]
    NotFound(String),
    /// 編集操作・文書・入力が正しくない（指摘はノード・引数つき）。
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
    /// Ogg Vorbis）。保存を投入前に拒否する（保存する形式を選び直す）。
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

    /// 結果に入れる形（編集操作の拒否・表示の失敗）。
    pub fn problem(&self) -> Problem {
        let code = match self {
            Self::Invalid { .. } | Self::NotFound(_) | Self::Failed(_) => ProblemCode::Invalid,
            Self::TooLarge(_) => ProblemCode::TooLarge,
            Self::Busy(_) | Self::SavePending { .. } => ProblemCode::Busy,
            Self::ToolMissing(_) => ProblemCode::ToolMissing,
            Self::ModelUnavailable { .. } => ProblemCode::ModelUnavailable,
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

/// 拒否・失敗の種類（src-tauri の `AppErrorCode` に変換する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemCode {
    Invalid,
    TooLarge,
    Busy,
    ToolMissing,
    ModelUnavailable,
    Conflict,
    Failed,
}

/// 結果に入れる拒否・失敗（指摘はノード・引数つき）。
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    pub code: ProblemCode,
    pub message: String,
    pub issues: Vec<Issue>,
}

/// エディタの編集操作 1 つ（`Edit` に、仮の値・取り消し・描画の便宜を足したもの）。
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// 確定する（`Merge` は同じ引数を続けて変える編集操作を 1 操作にまとめる）。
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
    /// まとめている途中の編集操作を閉じる（blur・Enter）。
    Seal,
    /// 描画・修正の動作（`paint.actions` の要素の JSON）を 1 操作で確定する（M12・M22 段 2・M23 段 4）：
    /// - `PaintTarget::BackboneTail`：非レイヤー平坦文書互換（メインチェーン末尾の有効な `paint.actions` へ追記、ほかは末尾に足す）。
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
    /// 音声のハンドル（表示している出力のフレーム）を、対象のノードの引数にする編集操作（`Paint` の音声版。`node` がなければ末尾に
    /// 足す。M13 段 4）。
    Handle {
        handle: audio::handles::Handle,
        node: Option<NodeId>,
        mode: audio::handles::HandleMode,
    },
    /// EQ マッチの結果を既存 `audio.eq` ノードへ 1 Undo 単位で適用する（無効化されていた場合は同時に有効化する。M34a）。
    ApplyEqMatch {
        node: NodeId,
        bands: Json,
    },
    /// レベル・ホワイトバランスの［自動］（M19 段 5。docs/editing.md §19.3）：対象ノードの入力 0 を等倍で解析して
    /// 求めた引数を通常の `Edit::SetParams`（取り消し 1 操作）で書き込む。1 枚の画像のときだけ通る。
    AutoAdjust {
        node: NodeId,
    },
    /// ホワイトバランス［グレー点スポイト］（M19 段 7）：対象ノードの入力 0 の 1 画素を等倍で取得し、中立グレーにする
    /// `(temperature, tint)` を線形光から逆算して通常の `Edit::SetParams`（取り消し 1 操作）で書き込む。
    WhiteBalancePick {
        node: NodeId,
        frame: u32,
        x: i64,
        y: i64,
        /// 真のとき `(x, y)` はノード入力座標そのまま（下流逆写像不能時のフォールバック用）。
        in_node_space: bool,
    },
    /// プリセット（M14 レシピ）を指定位置 `at`（`0..=nodes.len()`）へ 1 操作で挿入する（M19 段 7。出力形式は常に現在を維持）。
    ApplyPreset {
        recipe_id: i64,
        at: usize,
    },
    /// 選択範囲へマスク付き調整・効果ダイヤモンドを `Edit::InsertSubgraph` 1 操作で適用する（M21 段 4）。
    ApplySelectionAdjust {
        op: String,
        v: u16,
        params: Json,
        at: Option<usize>,
    },
    /// 選択範囲を塗る（末尾 `mask.refine` ＋ `mask.fill` を 1 操作挿入。M21 段 4）。
    ApplySelectionFill {
        color: [u8; 4],
        opacity: f64,
        blend: kura_engine::ops::mask::fill::MaskFillBlend,
        at: Option<usize>,
    },
    /// 選択範囲を消す（末尾 `mask.refine` ＋ `mask.erase` を 1 操作挿入。M21 段 4）。
    ApplySelectionErase {
        opacity: f64,
        at: Option<usize>,
    },
    /// 選択範囲で切り抜く（単一整数矩形は `image.crop` 1 ノード、非矩形・ぼかし・反転ありは反転 `mask.erase` ＋ `image.crop` 1 操作。M21 段 4）。
    ApplySelectionCrop,
    /// 確定済みマスク付き操作（`layer.blend` / `mask.fill` / `mask.erase`）のマスクブランチへブラシを加筆する（M21 段 4・段 6）。
    PaintNodeMask {
        node: NodeId,
        actions: Vec<Json>,
    },
    /// マスク付き調整ダイヤモンド（`layer.blend`）からマスクと合成ノードを外し、調整ノードをメインチェーンへ昇格する（M21 段 4・段 6）。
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
    /// 指定レイヤー（グループ・クリップ基底なら子孫ごと）を 1 操作で削除する（M22 段 2）。
    RemoveLayer {
        layer: NodeId,
    },
    /// 指定レイヤーを直上へ 1 操作で複製する（`InputRole::Fixed` は 0 B 共有。M22 段 2）。
    DuplicateLayer {
        layer: NodeId,
    },
    /// 指定レイヤーを別位置・別階層へ 1 操作で移動する（M22 段 2）。
    MoveLayer {
        layer: NodeId,
        target: ChainTarget,
        at: usize,
    },
    /// 同一チェーン上の選択レイヤー群を 1 操作でグループ化する（`⌘G`。M22 段 2）。
    GroupLayers {
        layers: Vec<NodeId>,
        pass_through: bool,
        name: Option<String>,
    },
    /// 指定グループを 1 操作で解除し、子レイヤーを親チェーンへ展開する（`⇧⌘G`。M22 段 2）。
    UngroupLayer {
        layer: NodeId,
    },
    /// 指定レイヤーのクリッピング ON/OFF を 1 操作で切り替える（`⌥⌘G`。M22 段 2）。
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
    /// 指定レイヤーの合成モード（通過⇔分離 1 操作変換含む）・不透明度を変更する（M22 段 2）。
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
    /// 指定レイヤーを直下のレイヤーまたは背景と 1 操作で結合する（M22 段 2）。
    MergeDown {
        layer: NodeId,
    },
    /// 同一チェーン上の 2 つ以上の選択レイヤーを 1 枚の画素レイヤーへ 1 操作で結合する（M22 段 2）。
    MergeLayers {
        layers: Vec<NodeId>,
    },
    /// 画像全体を 1 枚に統合（平坦化）する（1 Undo 単位。M22 段 2）。
    FlattenLayers,
    /// 対象（平坦メインチェーン・背景・画素／画像／分離グループ）へ自由変形（`image.transform` v1）を適用・再編集する（M24 段 4）。
    SetLayerFreeTransform {
        target: PaintTarget,
        corners: [[f64; 2]; 4],
        canvas: kura_engine::imaging::warp::TransformCanvas,
        outside: kura_engine::imaging::warp::OutsideFill,
        filter: kura_engine::imaging::warp::WarpFilter,
        commit_mode: audio::handles::HandleMode,
    },
    /// 対象（平坦メインチェーン・背景・画素／画像／分離グループ）へ制御格子ワープ（`image.warp` v1）を適用・再編集する（M24 段 4）。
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
    /// メインチェーン末尾（または指定 `image.perspective` ノード）へ遠近の補正（`image.perspective` v1）を適用・再編集する（M24 段 4）。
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
    /// 対象（平坦メインチェーン・背景・画素／画像／分離グループ）へゆがみ（`image.liquify` v1）をストリーミング追記・確定する（M24 段 4）。
    LiquifyStream {
        target: PaintTarget,
        strokes: Vec<Json>,
        filter: kura_engine::imaging::warp::WarpFilter,
        edge: kura_engine::ops::image::liquify::LiquifyEdge,
        stream: bool,
    },
    /// 確定済みマスク付き操作・レイヤーマスクブランチ末尾を自由変形する（`canvas: Keep, outside: Mask`、`Gray8` 維持。M24 段 4）。
    TransformNodeMask {
        node: NodeId,
        corners: [[f64; 2]; 4],
        filter: kura_engine::imaging::warp::WarpFilter,
        commit_mode: audio::handles::HandleMode,
    },
    /// 確定済みマスク付き操作・レイヤーマスクブランチ末尾をワープする（`canvas: Keep, outside: Mask`、`Gray8` 維持。M24 段 4）。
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
    /// 図形レイヤーの基本図形を等価な 3 次ベジェパスへ 1 Undo 単位で変換する（M25 段 4）。
    ConvertShapeToPath {
        layer: NodeId,
    },
    /// レイヤー効果（`layer.effects` v1）を追加・更新する（`effects_pad` 差分を 1 操作原子補償。M25 段 4）。
    SetLayerEffects {
        layer: NodeId,
        params: Json,
        commit_mode: audio::handles::HandleMode,
    },
    /// レイヤー効果（`layer.effects` v1）を外し `blend.offset` を 1 操作で復元する（M25 段 4）。
    RemoveLayerEffects {
        layer: NodeId,
    },
    /// マスク付きレイヤーを 1 操作で分離グループへ包み、既存 `layer.effects`・合成モード・不透明度・可視状態を外殻へ移す（M27-2）。
    WrapMaskedLayerForEffects {
        layer: NodeId,
    },
}

/// エディタの状態（どの結果にも付ける）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// 今の文書の番号（仮の値があればその番号）。タイルはこの番号で取る。
    pub rev: u64,
    /// 確定したヘッドの番号。
    pub head: u64,
    /// 仮の値を出している。
    pub provisional: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    /// 確定したヘッドが保存したものと違う。
    pub dirty: bool,
    /// 動いている保存のジョブ。
    pub saving: Option<JobId>,
    /// バージョンに戻したので開き直す（編集操作・保存は Conflict）。
    pub needs_reopen: bool,
}

/// 表示の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum ViewOutcome {
    Shown(ViewInfo),
    /// 新しい表示の要求（編集操作・表示だけ）に取って代わられた（適用した編集操作は残る。取って代わった要求が表示を返すので、その結果を
    /// 待つ。スポイトは取って代わらない）。
    Superseded,
    /// 描けない（予算・文書のエラー）。編集操作は適用されている（取り消せる）。
    Failed(Problem),
}

/// 拒否した編集操作。
#[derive(Debug, Clone, PartialEq)]
pub struct Rejected {
    /// 何番目の編集操作か（それより前の編集操作は該当し、それより後の編集操作は適用していない）。
    pub index: usize,
    pub problem: Problem,
}

/// 編集操作（と表示）の結果。
#[derive(Debug, Clone, PartialEq)]
pub struct StepOutcome {
    pub status: Status,
    /// 足したノード（`AddNode`・最初の描画）。
    pub created: Vec<NodeId>,
    pub rejected: Option<Rejected>,
    /// 前に返した文書からの差分。
    pub doc: DocDelta,
    pub view: ViewOutcome,
    /// 通知（保存が終わった・失敗した・予算を待っている保存のためにキャッシュを空にした、など）。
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
    /// 元のファイルのサンプルの形式（分かれば。非可逆の形式は名乗った値）。
    pub bits: Option<u16>,
    pub float: bool,
    /// 元のループ点（終わりは含まない）。
    pub loop_range: Option<(u64, u64)>,
    /// 値を読んだデコーダの識別子。
    pub decoder: String,
    /// 遅延のソースで開いた（全体を読んでいない）。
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
    /// 下書きがあれば下書きの文書と土台で開く（なければヘッドの文書）。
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
    /// 土台のバージョン（保存はこのバージョンを土台にする）。
    pub base_version: i64,
    pub source: SourceInfo,
    /// 元のファイルの形式の ID（`versions::original` の拡張子の形式。出力の形式の `Keep` が書く形式で、アイテムの今の拡張子
    /// とは違うことがある：HEIC の元を PNG で保存したあとなど）。
    pub original_format: String,
    /// ドット絵として表示する（DB の実効値。レベルは 0、拡大は最近傍）。
    pub pixel_art: bool,
    pub draft: DraftInfo,
    /// 開いたときの状態・文書（全体）・表示。
    pub outcome: StepOutcome,
    /// レシピの見本のモードで開いた（[`super::open_recipe`]）。
    pub recipe: Option<RecipeSample>,
    /// PSD / 1 コマ Aseprite をレイヤー展開して開いたか（M22 段 3）。
    pub layers_unfolded: bool,
    /// レイヤー展開時に検出した未対応要素警告（M22 段 3。空なら問題なし）。
    pub layer_import_warnings: Vec<LayerImportWarning>,
}

/// レシピの見本のモード（M14 段 7。見本のアイテムの元にレシピを末尾に連結して開く。下書きを置かず、アイテムに保存しない。
/// 内容は `recipes::replace_from_editor` でレシピへ戻す）。
#[derive(Debug, Clone, PartialEq)]
pub struct RecipeSample {
    pub id: i64,
    pub name: String,
    pub description: String,
    /// レシピの結び付け（ノードはエディタの文書の ID に付け替えたもの）。
    pub bindings: Vec<kura_engine::recipe::Binding>,
    /// レシピが出力の形式を決めている（「元と同じ」でない）。
    pub with_format: bool,
    /// レシピの事前解析ステップ（M32a。見本で編集の保存時に引き継ぐ）。
    pub pre_steps: Vec<kura_engine::recipe::PreAnalysisStep>,
}

/// 保存の向き。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveMode {
    Overwrite,
    SaveAs {
        title: String,
        stem: String,
    },
    /// バージョン `to` に戻す（0 が元）。終わったら開き直す。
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

/// 保存を投入した結果。
#[derive(Debug, Clone, PartialEq)]
pub struct SaveStarted {
    pub job: JobId,
    pub status: Status,
    /// 出力の形式を変えたときの文書の差分（変えなければ空）。
    pub doc: DocDelta,
    /// 音声の上書き・バージョンに戻すの前後の長さ（画像・別名は None。文書を描けなくても None）。
    pub lengths: Option<AudioLengths>,
    /// 画像の上書き・バージョンに戻すで、親メインチェーン上の `SpaceMap::Reset` により素材設定（格子・ピボット）への影響通知が必要か（M24 段 4）。
    pub space_reset: bool,
}

/// スポイトで取得した 1 画素。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sampled {
    /// ストレートの RGBA8（16 ビットは四捨五入）。
    pub rgba: [u8; 4],
    /// パレットの番号（Indexed8）。
    pub index: Option<u8>,
}

/// バージョンの一覧の行（文字だけ。途中のバージョンは実ファイルがないので画像は出さない）。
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
