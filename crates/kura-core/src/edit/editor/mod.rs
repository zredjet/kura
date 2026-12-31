//! エディタのセッション（M12 の段 4。docs/editing.md §12.8・§12.10〜§12.13、ADR-141・154）。
//!
//! 開いているライブラリに 1 つだけ（`EngineServices` が持つ。M12 の決定）。エンジンの `EditSession`（履歴）・ノードのキャッシュ・
//! 予算の確保・入力・バージョンごとの計画・前回の表示を持ち、編集操作を適用して表示の経路（`render_view`）で描き、変わったタイルを返す。
//! タイルの内容は kura:// の `/edit/…`（[`tile`]）で配り、値を IPC で送らない。
//!
//! - **開く**（[`open()`]）：アイテムのヘッドの文書（下書きから開くなら下書きの文書と土台）と、元を読む（アンカーがあれば
//!   アンカー。[`source`]。読みも対話の予算で確保し、足りなければ Busy・TooLarge）。入力を `register_external` で数え、
//!   予約枠（`default_reserved`）を立て、キャッシュの確保（`CacheLease`）を開く。下書きの有無・このまま保存できるか
//!   （`fresh`）を返す。前のエディタは閉じる。
//! - **編集操作**（[`step()`]）：編集操作をまとめて適用し（確定する編集操作は仮の値で計画を作れることを確認してから確定する。作れなければ拒否し、
//!   前の仮の値を含めて状態を変えない）、描くのは最後に 1 回。レベルは Rust が決め（[`view::view_level`]。ドット絵は DB の実効値）、確保は
//!   プールの外、描くのはプレビューのプール。新しい要求が来たら前の描画を止め（`Latest::supersede`。適用した編集操作は残す）、止めた
//!   描画は `Superseded` で返す。バージョンごとの計画を小さな LRU で持つ（取り消しで描画のノードを読み直さない。§12.4）。
//! - **表示だけ**（[`view()`]）：編集操作のない [`step()`]。保存の終わり・予算の待機もここで取得する。
//! - **スポイト**（[`sample`]）：今の rev の等倍の計画で `spoit`（レベルの値からは取得しない）。描いている途中の表示は止めない。
//! - **保存**（[`save`]）：確定したヘッドを保存のジョブへ（`start_save`）。保存の間も編集を続けられ、同じアイテムの保存が待って
//!   いる間は次の保存を拒否する（Busy。このエディタが投入したものに加えて DB の保存のジョブで見るので、閉じて開き直しても効く）。ジョブが終わったら（次の要求で `jobs` を見る）、結果のバージョン・内容で土台を更新して
//!   `mark_saved_at(投入時の rev)`。バージョンに戻したあとは開き直す（`needs_reopen`）。保存が予算を待って待機しているときは、
//!   エディタのキャッシュを空にする（予約枠は外さない。M12 の決定）。
//! - **下書き**：ヘッドが変わるたびに、間引いて（[`autosave::INTERVAL`]）ヘッドの文書と土台を置く（`drafts::save`。保存のジョブが
//!   動いている間は `after_job`）。保存したヘッドに戻ったら捨てる。閉じるときは待っている部分を置いてから止める。
//! - **閉じる**（[`close`]・`EngineServices::close_editor`）：エディタを閉じる・ライブラリを閉じる・切り替える・終了のどれでも
//!   同じ：中止 → キャッシュを空に → 確保を落とす → 予約枠を 0（NFR-17・ADR-154。予約枠は持ち主のエディタだけが外す：
//!   `Reservation`）。

pub mod audio;
mod autosave;
mod fixed_pool;
pub mod formats;
pub mod histogram;
mod image_tools;
#[cfg(test)]
mod layer_io_tests;
#[cfg(test)]
mod layer_tests;
pub mod layers;
pub mod lut;
#[cfg(test)]
mod lut_tests;
pub mod ml;
#[cfg(test)]
mod ml_tests;
mod open;
#[cfg(test)]
mod paint_retouch_tests;
mod publish;
mod save_ops;
pub mod selection;
#[cfg(test)]
mod selection_tests;
mod source;
mod step;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod text_shapes_tests;
pub mod tile;
#[cfg(test)]
mod transform_tests;
mod types;
pub mod view;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(test)]
use kura_engine::Graph;
#[cfg(test)]
use kura_engine::doc::{DecodeOptions, FormatChoice};
use kura_engine::doc::{InputId, InputRole as DocRole, NodeId, OutputId, WorkingColorSpace};
#[cfg(test)]
use kura_engine::monitor::Monitor;
use kura_engine::monitor::{CancelFlag, Latest};
use kura_engine::render::cache::{FingerprintedInput, NodeCache};
use kura_engine::render::estimate::CacheLease;
#[cfg(test)]
use kura_engine::render::region::PartialValue;
use kura_engine::render::view::View;
#[cfg(test)]
use kura_engine::session::{CommitMode, Edit, HistoryLimits};
use kura_engine::session::{EditSession, Rev, Snapshot};
use kura_engine::{Digest, EngineError, Plan, Shape};
use rusqlite::Connection;
use serde_json::Value as Json;

pub use audio::auto_trim::{
    AutoTrimSilenceOutcome, AutoTrimSilenceParams, DEFAULT_AUTO_TRIM_THRESHOLD_DB,
    MAX_THRESHOLD_DB, MIN_THRESHOLD_DB, auto_trim_silence,
};
pub use audio::eq_match::{
    DEFAULT_MAX_BANDS, DEFAULT_MAX_GAIN_DB, DEFAULT_STRENGTH, EqMatchReference, EqMatchRequest,
    EqMatchResult, HARD_MAX_GAIN_DB, MAX_MAX_BANDS, MIN_MAX_BANDS, cancel_eq_match,
    compute_eq_match,
};
pub use audio::snap::{FoundLoopPoints, LOOP_SNAP_MAX_RADIUS, find_seamless_loop_points};
pub use audio::{AudioViewInfo, ChangedSpans};
pub use fixed_pool::{add_fixed_input, add_fixed_item, prune_fixed_pool};
pub use histogram::{DisplayHistogram, HistogramTarget, histogram, histogram_target};
pub use image_tools::{compare_view, detect_horizon};
pub use layers::{
    ChainTarget, LAYER_THUMB_LONG_EDGE, LayerImportWarning, LayerInterpolation, LayerKind,
    LayerMaskInit, LayerMode, LayerResizeSpec, LayerSummary, LayerThumbInfo, LayerThumbOutcome,
    LayerTree, MAX_LAYER_DEPTH, PaintTarget, layer_thumb,
};
pub use lut::{
    LutExportCheck, LutExportResult, attach_lut_3d, check_lut_exportable, export_lut_cube,
};
pub use ml::{
    MlRemoveBgTarget, MlSelectOutcome, MlStepOutcome, cancel_ml, cancel_ml_op, ml_inpaint,
    ml_inpaint_with_op, ml_regenerate_mask, ml_regenerate_mask_with_op, ml_regenerate_patch,
    ml_regenerate_patch_with_op, ml_remove_background, ml_remove_background_with_generator,
    ml_remove_background_with_generator_op, ml_sam_end, ml_sam_select, ml_sam_select_with_op,
    ml_select, ml_select_with_op,
};
pub use open::{open, open_recipe};
pub use save_ops::{cancel_export_psd, discard_draft, export_psd, save};
pub use selection::{
    MaskViewInfo, MaskViewOutcome, SELECTION_HISTORY_MAX, SelectionCombineMode, SelectionExpr,
    SelectionOp, SelectionOpOutcome, SelectionRefineSummary, SelectionSummary, mask_view,
    selection_op,
};
pub use step::{paint_edit, sample, step, view};
pub use tile::{
    CompareTileRequest, LayerTileRequest, MaskTileRequest, SelectionTileRequest, TileError,
    TileFormat, TileRequest,
};
pub use types::*;
pub use view::{
    AudioViewport, ChangedTiles, CompareViewOutcome, DisplayColorSpace, DocDelta, FrameInfo,
    ImageCompare, ImageCompareMapping, ImageCompareView, ImageNodeInfo, ImageViewInfo,
    ImageViewport, LogSummary, NodeSummary, TILE, UnmanagedColorProfile, ViewInfo, Viewport,
};

pub(in crate::edit::editor) use fixed_pool::{
    drop_ml_pins_outside_lock, register_fixed_external, sync_ml_pins,
};
pub(crate) use step::compile_without;
pub(in crate::edit::editor) use step::{
    commit_checked, commit_doc_checked, ensure_plan, failed, preview_checked,
    preview_continue_checked, settle,
};

use self::autosave::{Autosave, DraftJob};
use self::view::doc_delta;
#[cfg(test)]
use super::drafts;
use super::save::Base;
#[cfg(test)]
use super::save::{SaveAction, SaveRequest, start_save};
#[cfg(test)]
use super::store;
use super::versions::{self, FileState, VersionKind};
use super::{EngineRuntime, EngineServices, anchors};
#[cfg(test)]
use crate::CoreError;
pub use crate::edit::export_psd::PsdExportResult;
#[cfg(test)]
use crate::jobs::JobManager;
use crate::jobs::{JobId, JobState};
use crate::library::{Library, hex, parse_hex32};
use kura_engine::codec::CodecSet;

/// バージョンごとの計画を保持する数（取り消し・やり直しで描画のノードを読み直さない。docs/editing.md §12.4）。
const PLAN_LRU: usize = 8;

/// 動いている保存。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Saving {
    job: JobId,
    /// 投入時の確定したヘッド。
    rev: Rev,
    kind: SaveKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SaveKind {
    Overwrite,
    SaveAs,
    Revert,
}

/// 表示した今か直前の表示（配信はこれだけを読み、描いている途中のロックを待たない）。
struct Shown {
    rev: u64,
    level: u8,
    view: View,
    /// 音声の出力の指紋（`samplesId`。画像は None）。
    samples_id: Option<String>,
    /// 表示時点の文書作業色空間（`image.blank` ルートで `icc == None` の Display P3 PNG タイル配信フォールバック用。M26 段 3）。
    working_color_space: Option<WorkingColorSpace>,
}

#[derive(Default)]
struct Published {
    now: Option<Shown>,
    before: Option<Shown>,
    /// 音声の元（文書の入力の値と、読んだデコーダの識別子。`/edit/{s}/input/pcm` が読む）。
    input: Option<(kura_engine::Value, String)>,
    /// 公開した今と直前の波形のレベル（レベルの世代とレベル。`/edit/{s}/{世代}/peaks/…` が読む。同じ世代の内容は変わらない）。
    peaks_now: Option<(u64, Arc<kura_engine::analysis::audio::peaks::Peaks>)>,
    peaks_before: Option<(u64, Arc<kura_engine::analysis::audio::peaks::Peaks>)>,
    /// スペクトルのタイルのストア（M17 段 4。`/edit/{s}/spec/…` が読む。内容は変わらない）。
    spec: audio::spec::SpecStore,
    /// 圧縮量のレベルのストア（M18 段 5。`/edit/{s}/dyn/…` が読む。内容は変わらない）。
    dynamics: audio::dynamics::DynStore,
    /// 公開した今と直前の試聴の値（M17 段 6。`auditionId` と表示。`/edit/{s}/audition/{id}/pcm` が読む。id が同じなら内容も
    /// 同じ）。
    audition_now: Option<(String, View)>,
    audition_before: Option<(String, View)>,
    /// 公開した今と直前の比較表示の値（M19 段 7。`(key, level, view, working_color_space)`。`/edit/{s}/compare/{key}/{level}/…` が読む）。
    compare_now: Option<(String, u8, View, Option<WorkingColorSpace>)>,
    compare_before: Option<(String, u8, View, Option<WorkingColorSpace>)>,
    /// 公開した今と直前の選択範囲マスク（M21 段 4。`/edit/{s}/selection/{gen}/{level}/{tx}/{ty}` が読む）。
    selection_now: Option<selection::PublishedSelection>,
    selection_before: Option<selection::PublishedSelection>,
    /// 公開した確定済みマスクブランチプレビューの LRU（M21 段 4・段 6。`/edit/{s}/mask/{key}/{level}/{tx}/{ty}` が読む）。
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

/// 見本編集（[`open_recipe`]）でバインディングを実解決して差し替えた引数の記録（ADR-200 無編集ラウンドトリップ復元用）。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct SampleBoundLiteral {
    /// エディタ文書上のノード ID（`offset` 適用済み）。
    pub(super) node: NodeId,
    /// ノードの操作 ID（別ノード誤一致防止）。
    pub(super) op: String,
    /// 引数名。
    pub(super) param: String,
    /// 区間の片方（`start` / `end`）か引数全体（`None`）。
    pub(super) part: Option<kura_engine::recipe::RangePart>,
    /// レシピに元から入っていた見本リテラル値（未指定だった場合は `None`）。
    pub(super) original: Option<Json>,
    /// 見本アイテムへバインディング解決して書き込んだ値。
    pub(super) instantiated: Json,
}

/// ノードの `params` から `(param, part)` の値を読む。
pub(super) fn read_param_value<'a>(
    params: &'a Json,
    param: &str,
    part: Option<kura_engine::recipe::RangePart>,
) -> Option<&'a Json> {
    let v = params.get(param)?;
    match part {
        None => Some(v),
        Some(p) => v.get(p.key()),
    }
}

/// ノードの `params` の `(param, part)` を `value`（`None` ならキー削除）へ戻す。
fn restore_param_value(
    params: &mut Json,
    param: &str,
    part: Option<kura_engine::recipe::RangePart>,
    value: Option<Json>,
) {
    match part {
        None => {
            if let Some(obj) = params.as_object_mut() {
                match value {
                    Some(v) => {
                        obj.insert(param.to_string(), v);
                    }
                    None => {
                        obj.remove(param);
                    }
                }
            }
        }
        Some(p) => {
            if let Some(range) = params.get_mut(param).and_then(Json::as_object_mut) {
                match value {
                    Some(v) => {
                        range.insert(p.key().to_string(), v);
                    }
                    None => {
                        range.remove(p.key());
                    }
                }
            }
        }
    }
}

/// 見本編集でバインディング解決した引数のうち、保存後もそのバインディングが残っており
/// かつ利用者が手動変更していない（現在値が `instantiated` のまま）項目だけを元の見本リテラルへ復元する。
fn restore_untouched_sample_bindings(
    graph: &mut kura_engine::Graph,
    records: &[SampleBoundLiteral],
    bindings: &[kura_engine::recipe::Binding],
) {
    for rec in records {
        let still_bound = bindings
            .iter()
            .any(|b| b.node == rec.node && b.param == rec.param && b.part == rec.part);
        if !still_bound {
            continue;
        }
        let Some(node) = graph
            .nodes
            .iter_mut()
            .find(|n| n.id == rec.node && n.op == rec.op)
        else {
            continue;
        };
        if read_param_value(&node.params, &rec.param, rec.part) == Some(&rec.instantiated) {
            restore_param_value(&mut node.params, &rec.param, rec.part, rec.original.clone());
        }
    }
}

/// 直近の ML 対象出力 0 の画素ダイジェスト＋色空間メモ（M3：未変更文書での 2 回目以降 SAM クリックでゼロ描画）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MlHeadDigestMemo {
    port_fp: kura_engine::render::cache::Fingerprint,
    full: (u64, u64),
    digest: [u8; 32],
    color_space: crate::ml_worker::MlColorSpace,
}

/// 開いているエディタの状態（`Editor::state` のロックの中）。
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
    /// `State` ロックを保持したまま drop せず、必ずロックの外へ退避してから drop する（デッドロック防止ロック階層）。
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
    /// バージョンごとの計画（古い順。最後がいちばん新しい）。
    plans: Vec<(Rev, Plan)>,
    /// 前回の表示（`render_view` の前の値）。
    view: Option<View>,
    /// `view` を描いた時点の `rev`（`Dim::AtMost` の実寸判定で古い `view` を読まないため）。
    view_rev: Option<Rev>,
    /// レベル 0 描画で確定した出力 0 の実寸 LRU（`Dim::AtMost` 文書で Undo 後の選択復元や `Superseded` 保護に使う。M21 段 4）。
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
    /// レシピ見本編集でバインディング解決により差し替えた見本リテラルの記録（ADR-200 無編集ラウンドトリップ復元用）。
    sample_bound_literals: Vec<SampleBoundLiteral>,
    /// 表示用ヒストグラムのキャッシュ（出力指紋 × レベル × フレーム → 結果。古い順）。
    histograms: Vec<(
        (kura_engine::render::cache::Fingerprint, u8, u32),
        kura_engine::analysis::image::histogram::HistogramOutput,
    )>,
    /// 直近の ML 対象出力 0 の画素ダイジェスト＋色空間メモ（未変更文書での 2 回目以降 SAM 2.1 クリックで画素描画とダイジェスト計算を 0 回にする。M3）。
    last_ml_head_digest: Option<MlHeadDigestMemo>,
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

    /// レベル 0 描画で確定した `rev` の等倍出力寸法を保持する（最大 64 件 LRU）。
    pub(super) fn remember_resolved_size(&mut self, rev: Rev, size: (u64, u64)) {
        const RESOLVED_SIZE_LRU: usize = 64;
        self.resolved_sizes.retain(|(r, _)| *r != rev);
        self.resolved_sizes.push((rev, size));
        while self.resolved_sizes.len() > RESOLVED_SIZE_LRU {
            self.resolved_sizes.remove(0);
        }
    }

    /// `rev` でレベル 0 描画により確定した等倍出力寸法を引く。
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

/// エディタの予約枠（`default_reserved`）の持ち主（エディタのセッション。ライブラリに 1 つ。`EngineServices` が持つ）。
/// 立てる・外すはこのロックの中で行い、外すのは持ち主のときだけ（閉じ終わる前に別のアイテムを開いたとき、古いエディタの閉じ
/// 終わりが新しいエディタの予約枠を消さないように）。
#[derive(Debug, Default)]
pub(crate) struct Reservation(Mutex<Option<String>>);

impl Reservation {
    fn lock(&self) -> MutexGuard<'_, Option<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// エディタ `owner` の予約枠 `bytes` を立てる（持ち主を `owner` にする）。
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

    /// エディタ `owner` が持ち主なら、予約枠を 0 にして持ち主をなくす（ほかのエディタが持っていれば何もしない）。
    fn release(&self, budget: &kura_engine::budget::MemoryBudget, owner: &str) {
        let mut slot = self.lock();
        if slot.as_deref() != Some(owner) {
            return;
        }
        if let Err(err) = budget.set_reserved(0) {
            tracing::warn!(%err, "エディタの予約枠を外せませんでした");
        }
        *slot = None;
    }
}

/// 開いているエディタ（ライブラリに 1 つ。`EngineServices` が持つ）。
pub struct Editor {
    id: String,
    item_id: i64,
    /// 元ファイル（バージョン 0）の場所・形式・ハッシュ（展開済みレイヤー文書のオンデマンド平坦比較用。M22 段 3）。
    original_path: std::path::PathBuf,
    original_format: &'static str,
    original_hash: Digest,
    /// 終了時の一時固定ブロブ解放に使うライブラリ参照（M22 段 2）。
    library: Arc<Library>,
    runtime: Arc<EngineRuntime>,
    codecs: Arc<CodecSet>,
    /// 予約枠の持ち主（ライブラリの `EngineServices` と共有）。
    reservation: Arc<Reservation>,
    /// ライブラリのエンジンの部品（音声の入力を保存に貸す・閉じるときに引き上げる。部品がエディタを持つので弱い参照）。
    services: Weak<EngineServices>,
    latest: Arc<Latest>,
    /// 比較表示専用の世代管理（通常の `latest` を supersede せず、比較要求どうしだけ間引く。M19 段 7）。
    compare_latest: Arc<Latest>,
    /// 選択範囲操作専用の世代管理（通常の `latest` を supersede せず、選択プレビュー要求どうしだけ間引く。M21 段 4）。
    selection_latest: Arc<Latest>,
    /// 確定マスクブランチプレビュー用の世代管理（M21 段 4・段 6）。
    mask_latest: Arc<Latest>,
    /// レイヤーサムネイル用の世代管理（M22 段 2）。
    layer_thumb_latest: Arc<Latest>,
    /// レイヤー付き PSD 書き出しの中止フラグ（実行中のみ `Some`。M22 段 4）。
    psd_export_cancel: Mutex<Option<Arc<CancelFlag>>>,
    /// ML ワーカー推論の中止スロット（実行中 `(op_id, flag)` と先行中止 `op_id` の有界記録。M26 段 3・M32b-2）。
    ml_cancel: Mutex<ml::MlCancelSlot>,
    /// EQ マッチ要求ごとの中止フラグ（新規要求で先行要求を上書き中止し、ダイアログ閉鎖時にも即時中止する。M34a）。
    eq_match_cancel: Mutex<Option<Arc<AtomicBool>>>,
    /// EQ マッチの 1 スロット帯域パワーキャッシュ（ターゲット・リファレンス各 1 件、~4 KiB/件。M34a）。
    eq_match_cache: Mutex<audio::eq_match::EqMatchProfileCache>,
    cancel: Arc<CancelFlag>,
    /// None：開いている途中か閉じた。
    state: Mutex<Option<State>>,
    /// 開き終えた（`finish_open` が状態を置いた）。開く途中の中止（[`cancel_open`]）が、状態のロック（最初の表示を描く間は
    /// 保持したまま）を待たずに開いている途中かを見分ける。
    opened: AtomicBool,
    published: Mutex<Published>,
    autosave: Autosave,
    /// レシピの見本のモードで開いたレシピ（保存を拒否する）。
    recipe: Option<i64>,
    /// `EngineServices` の SAM 2.1 埋め込みキャッシュ活性エディタ集合へ登録済みか（H3）。
    sam2_registered: AtomicBool,
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.unregister_sam2_session();
    }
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

    /// 開いている途中（開き終えていない。ストアにあるものだけに使う：閉じたものも開き終えていなければ真）。
    pub(crate) fn is_opening(&self) -> bool {
        !self.opened.load(Ordering::Acquire)
    }

    /// 開いたときのコーデックセット（タイルの PNG を書く）。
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

    // publish_* / published_* methods live in publish.rs

    /// 閉じる：中止 → 保存に貸していた入力を引き上げる → キャッシュを空に → 確保を落とす → 予約枠を 0（このエディタが取り
    /// 置きの持ち主のときだけ。閉じ終わる前に開いた次のエディタの予約枠は消さない）。待っている下書きを置いてから下書きの
    /// スレッドを止め、未参照の一時固定ブロブを解放する。2 回目からは何もしない。
    pub(crate) fn shutdown(&self) {
        self.cancel.cancel();
        if let Some((_, flag)) = self
            .ml_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active
            .as_ref()
        {
            flag.cancel();
        }
        self.cancel_eq_match();
        self.eq_match_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        // State ロックを即解放してから下の掃除へ進む（BlobPin 解放を絶対に State ロック内で行わない）
        let state = self.lock_state().take();
        // 貸すのは開き終える状態のロックの中（`finish_open`）なので、ロックを取ったあとに引き上げれば貸し残さない。保存が借りている
        // コピー（作業用のファイルの参照を含む）はそのまま使える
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
        self.unregister_sam2_session();
        tracing::debug!(
            session = self.id,
            item_id = self.item_id,
            "エディタを閉じました"
        );
    }

    fn unregister_sam2_session(&self) {
        if !self.sam2_registered.swap(false, Ordering::AcqRel) {
            return;
        }
        let staging_dir = self.library.layout().staging_dir();
        if let Some(services) = self.services.upgrade() {
            services.unregister_editor_session(&self.id, &staging_dir);
        } else {
            crate::ml_worker::sam2::clear_embedding_cache(&staging_dir);
        }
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

    /// ヘッドが変わった：下書きを要求する（保存していないヘッドか、保存のジョブが動いていれば置く。保存したヘッドに戻ったら捨てる）。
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
    /// 書き込みに成功したときだけ `true` を返す。
    fn schedule_draft_immediate(&self, st: &State) -> bool {
        let saving = st
            .saving
            .filter(|s| s.kind != SaveKind::Revert)
            .map(|s| s.job);
        if st.session.is_dirty() || saving.is_some() {
            self.autosave.request_immediate(DraftJob::Put {
                snapshot: st.session.head().clone(),
                base: st.base,
                after_job: saving,
            })
        } else {
            self.autosave.request_immediate(DraftJob::Discard)
        }
    }

    /// 動いている保存のジョブを見る：終わっていれば土台・保存のフラグを更新し、予算を待って待機していればキャッシュを空にする。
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

    /// 保存のジョブが終わった：上書きは結果のバージョン・内容で土台を更新し、投入時の編集操作に保存のフラグ。別名も保存のフラグ（作業は新しい
    /// アイテムに残った）。バージョンに戻したなら開き直す。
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

    /// 保存が予算を待って待機している：キャッシュを空にして確保を戻す（入力は数え直す。予約枠は外さない。M12 の決定）。
    /// 待機の条件は「予算 − max(予約枠, 持ち続ける対話)」なので、効くのは固定した値と入力でキャッシュの確保が予約枠を
    /// 超えているとき（予約枠のほうで超えるなら、エディタを閉じるまで通らない。docs/editing.md §12.10）。入力だけに
    /// なっていれば何もしない（待機している間、編集操作ごとに空にし直さない）。入力（遅延の値）には触らない：音声の入力は保存に
    /// 貸していることがある（`EngineServices::lend_input`。M13 段 3。保存は貸りた入力のソースの LRU を自分でも数える）。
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
        // 保持用の計画の結果（古い計画の経路。M17 段 3。空にしても入れ直す）も、空にしたあとに残る量に数える（待機している間、
        // 編集操作ごとに空にし直さない）
        if let Some(h) = st.audio.as_ref().and_then(|a| a.held.as_ref()) {
            for (k, out, bytes) in &h.tables {
                inputs_only.register_external_analysis(*k, out.clone(), *bytes);
            }
        }
        // 試聴の計画が保持する結果（M17 段 6）も同じ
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
            // 保持用の計画の結果（古い計画の経路。M17 段 3）と試聴が保持する結果（M17 段 6）は入れ直す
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

    // run / run_locked / apply_steps / render / admit_problem live in step.rs
}

/// 開いているエディタ（セッションが違えば NoSession）。
fn editor_of(env: &EditorEnv<'_>, session: &str) -> Result<Arc<Editor>, EditorError> {
    env.engine.editor_for(session).ok_or(EditorError::NoSession)
}

/// エディタのヘッドの文書（確定した編集操作まで。レシピとして保存…・見本で編集の保存が使う。M14 段 3）。
pub fn head_graph(env: &EditorEnv<'_>, session: &str) -> Result<kura_engine::Graph, EditorError> {
    let editor = editor_of(env, session)?;
    let guard = editor.lock_state();
    let st = guard.as_ref().ok_or(EditorError::NoSession)?;
    Ok(st.session.head().to_graph())
}

/// レシピ保存用のヘッドの文書：見本編集でバインディング解決した引数のうち、保存後も `bindings` に残っており
/// かつ利用者が手動変更していない項目を元の見本リテラルへ復元して返す（ADR-200 無編集ラウンドトリップ維持）。
pub fn head_graph_for_recipe(
    env: &EditorEnv<'_>,
    session: &str,
    bindings: &[kura_engine::recipe::Binding],
) -> Result<kura_engine::Graph, EditorError> {
    let editor = editor_of(env, session)?;
    let guard = editor.lock_state();
    let st = guard.as_ref().ok_or(EditorError::NoSession)?;
    let mut graph = st.session.head().to_graph();
    restore_untouched_sample_bindings(&mut graph, &st.sample_bound_literals, bindings);
    Ok(graph)
}

/// エディタを閉じる（セッションが今のものでなければ何もしない）。
pub fn close(engine: &EngineServices, session: &str) {
    if let Some(editor) = engine.take_editor(Some(session)) {
        editor.shutdown();
    }
}

/// 開く途中のエディタを止める（フロントが「開いています…」の間に閉じたとき。セッションは `open` が返るまで分からないので
/// アイテムで指す）。ストアのエディタがアイテム `item_id` を開いている途中なら、ストアから外して閉じる（ほかを開くときと
/// 同じ経路：中止 → 予約枠・確保を外す）。止められた `open` は `Canceled` で返り、作業用のファイルの書きかけは消える。開き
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

/// アイテムのバージョンの一覧（バージョンの順。まだ保存していなければ空）。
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
