//! 機械学習（ML）による選択範囲生成・非破壊「背景を削除」・上流変更時のマスク作り直し
//! （M26 段 3。docs/editing.md §26.3・§26.4、docs/architecture.md §3、ADR-272）。
//!
//! - `kura-engine` へは一切手を入れず、推論はセッションの `State` ロックを**解放した外**で
//!   [`crate::ml_worker::MlMaskProvider`]（本番は別プロセスワーカー `--kura-ml-worker`）へ委譲する。
//! - 親側は推論・出力 PNG 復号完了まで `MemoryBudget`（`Class::Interactive`）のピーク枠を保持し、
//!   超過時はワーカーを起動せず `TooLarge` / `Busy` を返す。
//! - 待機中に文書 `rev`・選択世代・対象レイヤー・ロック状態・`input_key` が変化した場合（`Superseded`）
//!   や中止された場合（`Canceled`）は、`blobs`・`edit_ml_assets` へ登録する前に即破棄する。
//! - デッドロック防止ロック階層（`ingest_* → BlobPin ロック → Db::write()`、および `State` ロック内で
//!   `BlobPin` を drop しない・`ingest_*` を取らない）を全経路で厳守する。

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::{Arc, PoisonError};

use kura_engine::budget::{Class, Lease};
use kura_engine::doc::{
    DecodeOptions, Graph, InputId, LayerRole, MAX_USER_NODE_ID, Node, NodeId, NodeMeta, PortRef,
    WorkingColorSpace,
};
use kura_engine::geom::IPoint;
use kura_engine::imaging::convert::for_each_rgba8_key;
use kura_engine::imaging::icc;
use kura_engine::imaging::pixels::down16;
use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
use kura_engine::ops::mask::refine::RefineParams;
use kura_engine::render::cache::{FingerprintedInput, RenderOptions};
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::{PartialValue, VIEW_TILE};
use kura_engine::session::{CommitMode, Committed, Edit, Rev};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster};
use kura_engine::{Digest, EngineError, Monitor, Value};
use serde_json::json;

use super::histogram::{admit_err, compile_port_plan, plan_inputs};
use super::layers::LayerKind;
use super::layers::ops::splice_after_root_preamble;
use super::layers::tree::{
    MlPatchOrigin, PatchBaseError, SingleMlMaskRoot, compute_ml_input_key, inspect_ml_patch_origin,
    inspect_single_ml_mask_root, is_enclosing_isolated_group_blank, layer_ml_input_spec,
    parse_graph, prune_unreachable, resolve_effective_ml_prev, resolve_patch_base_spec,
    resolve_port_image_dims_and_fmt,
};
use super::selection::{
    self, ImageSizeStatus, SamSelectionSession, SelectionCombineMode, SelectionSummary,
    apply_fixed_mask_selection, apply_fixed_mask_selection_from_base, ensure_fixed_slot_in_graph,
    evaluate_selection_expr, image_size_status, require_single_image, restore_selection_expr,
};
use super::view::{ImageViewport, Viewport};
use super::{
    Editor, EditorEnv, EditorError, LoadedFixed, Problem, ProblemCode, State, StepOutcome,
    commit_checked, commit_doc_checked, drop_ml_pins_outside_lock, editor_of, ensure_plan,
    register_fixed_external, settle, sync_ml_pins,
};
use crate::edit::anchors;
use crate::edit::ml_assets::{self, MlAssetFormat, MlAssetHit, NewMlAsset, UniqueParamsLookup};
use crate::edit::services::{EngineServices, MlArbiter, MlPriority};
use crate::library::BlobPin;
use crate::ml_models::{MlModelId, manifest};
use crate::ml_worker::{
    MlColorSpace, MlGenerator, MlMaskOutcome, MlMaskProvider, MlMaskRequest, MlPatchOutcome,
    MlPatchRequest, MlSamDecodeRequest, MlSamEncodeRequest, MlWorkerError, birefnet, inpaint, sam2,
};

/// 推論対象として受理する最大辺（px。docs/editing.md §26.1）。
const MAX_ML_SIDE: u64 = 16_384;
/// 推論対象として受理する最大画素数（64MP。docs/editing.md §26.1）。
const MAX_ML_PIXELS: u64 = 64_000_000;

#[cfg(test)]
std::thread_local! {
    static TEST_SAM2_RENDER_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn bump_test_sam2_render_count() {
    TEST_SAM2_RENDER_COUNT.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
pub(super) fn test_sam2_render_count() -> usize {
    TEST_SAM2_RENDER_COUNT.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn reset_test_sam2_render_count() {
    TEST_SAM2_RENDER_COUNT.with(|c| c.set(0));
}

#[cfg(test)]
type MlTestHook = Box<dyn FnOnce()>;

#[cfg(test)]
std::thread_local! {
    static TEST_AFTER_REGISTER_PNG_HOOK: std::cell::RefCell<Option<MlTestHook>> =
        const { std::cell::RefCell::new(None) };
    static TEST_BEFORE_FINISH_RENDER_HOOK: std::cell::RefCell<Option<MlTestHook>> =
        const { std::cell::RefCell::new(None) };
}

/// テスト専用：Phase 3（`register_png` 完了直後）と Phase 4（`State` ロック再取得前）の間に 1 回だけ呼ぶフックを設定する。
#[cfg(test)]
pub(super) fn set_test_after_register_png_hook(hook: Option<MlTestHook>) {
    TEST_AFTER_REGISTER_PNG_HOOK.with(|slot| *slot.borrow_mut() = hook);
}

/// テスト専用：Phase 4 のグラフ確定・下書きスケジュール完了後、`editor.render` 直前に 1 回だけ呼ぶフックを設定する。
#[cfg(test)]
pub(super) fn set_test_before_finish_render_hook(hook: Option<MlTestHook>) {
    TEST_BEFORE_FINISH_RENDER_HOOK.with(|slot| *slot.borrow_mut() = hook);
}

#[cfg(test)]
fn fire_test_after_register_png_hook() {
    let hook = TEST_AFTER_REGISTER_PNG_HOOK.with(|slot| slot.borrow_mut().take());
    if let Some(f) = hook {
        f();
    }
}

#[cfg(test)]
fn fire_test_before_finish_render_hook() {
    let hook = TEST_BEFORE_FINISH_RENDER_HOOK.with(|slot| slot.borrow_mut().take());
    if let Some(f) = hook {
        f();
    }
}

/// 非破壊「背景を削除」（[`ml_remove_background`]）の対象。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MlRemoveBgTarget {
    /// キャンバスの背景（平坦写真またはレイヤー文書の最下層背景チェーン）。
    Background,
    /// 指定レイヤー（`Image`・`Pixel`・`IsolatedGroup`）。
    Layer(NodeId),
}

/// [`ml_select`] の戻り値。
#[derive(Debug, Clone, PartialEq)]
pub enum MlSelectOutcome {
    /// マスクを適用して選択範囲を更新した。
    Applied(Box<SelectionSummary>),
    /// 被写体／人物が見つからなかった（文書・選択・台帳は無変更）。
    Empty {
        /// 利用者向けの日本語案内文。
        message: String,
    },
    /// 利用者操作またはセッション閉鎖により中止した（文書・選択・台帳は無変更）。
    Canceled,
    /// 待機中に文書や選択範囲が変わったため未登録のまま破棄した。
    Superseded,
    /// 検証・予算・ワーカーエラー。
    Failed(Problem),
}

/// [`ml_remove_background`] および [`ml_regenerate_mask`] の戻り値。
#[derive(Debug, Clone)]
pub enum MlStepOutcome {
    /// マスクを 1 操作で適用し、最新の表示・文書差分を返した。
    Applied(Box<StepOutcome>),
    /// 被写体／人物が見つからなかった（文書・台帳は無変更）。
    Empty {
        /// 利用者向けの日本語案内文。
        message: String,
    },
    /// 利用者操作またはセッション閉鎖により中止した（文書・台帳は無変更）。
    Canceled,
    /// 待機中に文書・対象レイヤー・ロック・入力が変わったため未登録のまま破棄した。
    Superseded,
    /// 検証・予算・ワーカーエラー。
    Failed(Problem),
}

/// セッション閉鎖と操作中止の双方を監視する合成 [`Monitor`]。
struct CombinedCancel {
    session: Arc<kura_engine::monitor::CancelFlag>,
    op: Arc<kura_engine::monitor::CancelFlag>,
}

impl Monitor for CombinedCancel {
    fn canceled(&self) -> bool {
        self.session.canceled() || self.op.canceled()
    }
}

const EARLY_CANCEL_CAP: usize = 16;

/// `Editor::ml_cancel` に格納する実行中操作と事前中止キュー（`op_id` 相関。M32b-2）。
#[derive(Default)]
pub(super) struct MlCancelSlot {
    pub(super) active: Option<(Option<u64>, Arc<kura_engine::monitor::CancelFlag>)>,
    early_canceled: std::collections::VecDeque<u64>,
}

impl MlCancelSlot {
    fn record_early_cancel(&mut self, op_id: u64) {
        if self.early_canceled.contains(&op_id) {
            return;
        }
        if self.early_canceled.len() >= EARLY_CANCEL_CAP {
            self.early_canceled.pop_front();
        }
        self.early_canceled.push_back(op_id);
    }

    fn take_early_cancel(&mut self, op_id: u64) -> bool {
        if let Some(pos) = self.early_canceled.iter().position(|id| *id == op_id) {
            self.early_canceled.remove(pos);
            true
        } else {
            false
        }
    }
}

/// `Editor::ml_cancel` の実行中スロットを確実に解放するガード。
struct MlCancelGuard<'a> {
    editor: &'a Editor,
}

impl Drop for MlCancelGuard<'_> {
    fn drop(&mut self) {
        let mut slot = self
            .editor
            .ml_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        slot.active = None;
    }
}

fn acquire_ml_slot_with_op(
    editor: &Editor,
    op_id: Option<u64>,
) -> Result<(MlCancelGuard<'_>, CombinedCancel), Problem> {
    let op_flag = Arc::new(kura_engine::monitor::CancelFlag::default());
    {
        let mut slot = editor
            .ml_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if slot.active.is_some() {
            return Err(Problem {
                code: ProblemCode::Busy,
                message: "機械学習の選択・背景削除を実行中です".into(),
                issues: Vec::new(),
            });
        }
        if op_id.is_some_and(|id| slot.take_early_cancel(id)) {
            op_flag.cancel();
        }
        slot.active = Some((op_id, op_flag.clone()));
    }
    let mon = CombinedCancel {
        session: editor.cancel.clone(),
        op: op_flag,
    };
    Ok((MlCancelGuard { editor }, mon))
}

fn empty_message(generator: MlGenerator) -> String {
    match generator {
        MlGenerator::Foreground | MlGenerator::BiRefNet => "被写体が見つかりませんでした".into(),
        MlGenerator::Person => "人物が見つかりませんでした".into(),
        MlGenerator::Lama => "修復対象が見つかりませんでした".into(),
        MlGenerator::Sam2 => "選択対象が見つかりませんでした".into(),
    }
}

fn invalid_err(msg: impl Into<String>) -> EditorError {
    EditorError::Invalid {
        message: msg.into(),
        issues: Vec::new(),
    }
}

fn worker_err_to_editor(err: MlWorkerError) -> EditorError {
    match err {
        MlWorkerError::Busy(m) => EditorError::Busy(m),
        MlWorkerError::Canceled => EditorError::Canceled,
        MlWorkerError::MemoryLimit(m) | MlWorkerError::Limit(m) => EditorError::TooLarge(m),
        MlWorkerError::ModelUnavailable {
            model_id,
            corrupt,
            message,
        } => EditorError::ModelUnavailable {
            model_id,
            corrupt,
            message,
        },
        MlWorkerError::Unsupported(m)
        | MlWorkerError::Timeout(m)
        | MlWorkerError::Unavailable(m)
        | MlWorkerError::Failed(m) => EditorError::Unavailable(m),
        MlWorkerError::Invalid(m) => invalid_err(m),
        MlWorkerError::Io(e) => EditorError::Unavailable(format!("入出力エラー: {e}")),
    }
}

/// 実行中の ML ワーカー（`--kura-ml-worker`）へ中止フラグを立てる（`edit_cancel_ml` の本体）。
/// 該当セッションで実行中なら `true`、未実行またはセッション不在なら `false` を返す。
pub fn cancel_ml(env: &EditorEnv<'_>, session: &str) -> bool {
    cancel_ml_op(env, session, None)
}

/// 操作 ID (`op_id`) 紐付け付きで実行中の ML ワーカーへ中止フラグを立てる（M32b-2）。
/// - `op_id == None`：実行中の任意 ML 操作へ中止要求を送る（閉鎖・既存呼び出し互換）。
/// - `op_id == Some(id)`：一致する実行中操作のみ中止する。未起動なら事前中止キューへ記録し、
///   別の後続操作は誤って中止しない。
pub fn cancel_ml_op(env: &EditorEnv<'_>, session: &str, op_id: Option<u64>) -> bool {
    let Ok(editor) = editor_of(env, session) else {
        return false;
    };
    let mut slot = editor
        .ml_cancel
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    match (op_id, slot.active.as_ref()) {
        (None, Some((_, flag))) => {
            flag.cancel();
            true
        }
        (Some(target), Some((active_id, flag))) if *active_id == Some(target) => {
            flag.cancel();
            true
        }
        (Some(target), _) => {
            slot.record_early_cancel(target);
            false
        }
        (None, None) => false,
    }
}

/// Phase 1 で抽出した推論入力のスナップショット。
struct PreparedMlInput {
    image: Arc<Image>,
    input_digest: [u8; 32],
    input_key: [u8; 32],
    params_json: String,
    color_space: MlColorSpace,
    target_w: u32,
    target_h: u32,
    canvas_w: u32,
    canvas_h: u32,
    body_offset: IPoint,
    /// レイヤーの本体領域が目標キャンバス `[0, canvas_w) × [0, canvas_h)` と完全に非交差か。
    completely_outside: bool,
}

/// Phase 2〜3（`State` ロックの外）で解決・復号した登録済み ML マスク素材の実体。
struct ResolvedMaskReady {
    hit: MlAssetHit,
    decoded_val: Value,
    decoded_stamp: kura_engine::codec::DecodeStamp,
    lease: Lease,
}

/// Phase 2〜3（`State` ロックの外）で解決・復号した登録済み ML マスク素材。
enum ResolvedMask {
    Ready(Box<ResolvedMaskReady>),
    Empty,
    Canceled,
    Superseded,
}

/// 作業色空間と画像の ICC からワーカーへ渡す [`MlColorSpace`] を決める（docs/editing.md §26.1）。
pub(crate) fn resolve_ml_color_space(
    working: Option<WorkingColorSpace>,
    img: &Image,
) -> MlColorSpace {
    match working {
        Some(WorkingColorSpace::DisplayP3) => MlColorSpace::DisplayP3,
        Some(WorkingColorSpace::Srgb) => MlColorSpace::Srgb,
        None => {
            if img
                .meta
                .icc
                .as_deref()
                .is_some_and(|b| icc::is_display_p3(b))
            {
                MlColorSpace::DisplayP3
            } else {
                MlColorSpace::Srgb
            }
        }
    }
}

/// 推論入力寸法とキャンバス寸法が M26 範囲内か検証する。
fn check_ml_dims(w: u64, h: u64, label: &str) -> Result<(u32, u32), EditorError> {
    if w == 0 || h == 0 {
        return Err(invalid_err(format!("{label}の大きさが 0 です")));
    }
    if w > MAX_ML_SIDE || h > MAX_ML_SIDE || w.saturating_mul(h) > MAX_ML_PIXELS {
        return Err(EditorError::TooLarge(format!(
            "{label}が大きすぎます（{w}×{h} px。上限は一辺 {MAX_ML_SIDE} px・64MP です）"
        )));
    }
    let w32 = u32::try_from(w).map_err(|_| EditorError::TooLarge("画像が大きすぎます".into()))?;
    let h32 = u32::try_from(h).map_err(|_| EditorError::TooLarge("画像が大きすぎます".into()))?;
    Ok((w32, h32))
}

/// 正規 `params_json` を算出する（全画面 `(0, 0)` 同寸法時は Vision は `"{}"`、
/// BiRefNet は `{"modelSha256":"<digest>"}` で選択・背景削除・一括のキャッシュを 100% 共有）。
fn canonical_params_json(
    target_w: u32,
    target_h: u32,
    canvas_w: u32,
    canvas_h: u32,
    body_offset: IPoint,
) -> String {
    if body_offset == (IPoint { x: 0, y: 0 }) && target_w == canvas_w && target_h == canvas_h {
        "{}".to_string()
    } else {
        format!(
            "{{\"canvas\":[{canvas_w},{canvas_h}],\"offset\":[{},{}]}}",
            body_offset.x, body_offset.y
        )
    }
}

fn canonical_params_json_for(
    generator: MlGenerator,
    target_w: u32,
    target_h: u32,
    canvas_w: u32,
    canvas_h: u32,
    body_offset: IPoint,
) -> String {
    if generator == MlGenerator::BiRefNet {
        let model_sha256 = manifest::manifest(MlModelId::BiRefNet).manifest_digest();
        birefnet::birefnet_canonical_params_json(
            target_w,
            target_h,
            canvas_w,
            canvas_h,
            body_offset,
            &model_sha256,
        )
    } else {
        canonical_params_json(target_w, target_h, canvas_w, canvas_h, body_offset)
    }
}

/// レイヤー本体 `[body_offset, body_offset + (tw, th))` が `[0, cw) × [0, ch)` と 1 画素以上交差するか。
fn intersects_canvas(
    target_w: u32,
    target_h: u32,
    canvas_w: u32,
    canvas_h: u32,
    body_offset: IPoint,
) -> bool {
    let x0 = body_offset.x.max(0);
    let y0 = body_offset.y.max(0);
    let x1 = body_offset
        .x
        .saturating_add(i64::from(target_w))
        .min(i64::from(canvas_w));
    let y1 = body_offset
        .y
        .saturating_add(i64::from(target_h))
        .min(i64::from(canvas_h));
    x1 > x0 && y1 > y0
}

/// 指定スナップショットの任意ポートを等倍（レベル 0）で描画して `Arc<Image>` と正規 `input_digest` を得る。
fn render_port_level0(
    editor: &Editor,
    st: &mut State,
    snap: &kura_engine::session::Snapshot,
    port: PortRef,
    mon: &dyn Monitor,
) -> Result<(Arc<Image>, [u8; 32]), EditorError> {
    let port_plan = compile_port_plan(editor, st, snap, port)
        .map_err(|e| EditorError::from_engine("推論用の入力計画を作れません", e))?;
    let all_inputs = st.fingerprinted_inputs_for(snap);
    let lp_inputs = plan_inputs(&port_plan, &all_inputs);
    let spec = EstimateSpec::new(0).all_inputs(&port_plan, Source::Held);
    if let Err(e) = editor.runtime.admit_preview(
        &port_plan,
        spec.clone(),
        &lp_inputs,
        &mut st.cache,
        &mut st.lease,
    ) {
        return Err(admit_err(editor, &port_plan, spec, st, e));
    }
    let rendered = editor.runtime.preview(|e| {
        e.render_cached(
            &port_plan,
            &lp_inputs,
            &mut st.cache,
            &RenderOptions {
                digests: false,
                ..RenderOptions::default()
            },
            mon,
        )
    });
    settle(st);
    let out = rendered
        .map_err(|e| EditorError::from_engine("推論用の入力画像を描けません", e))?
        .outputs
        .into_iter()
        .find(|o| o.id == st.output)
        .ok_or_else(|| EditorError::Failed("推論用の出力がありません".into()))?;
    let digest = out
        .value
        .digest()
        .map_err(|e| EditorError::from_engine("入力画像の指紋を計算できません", e))?;
    let Value::Image(img) = out.value else {
        return Err(invalid_err(
            "機械学習の選択・背景削除は 1 枚の静止画にだけ使えます",
        ));
    };
    Ok((img, digest.0))
}

/// 任意の 9 画素形式 [`Image`] を、Swift／Apple Vision 受け渡し用の乗算済み `Rgba8`
/// （行詰め `w * h * 4` バイト、`r' = round(r * a / 255)`）へ変換する（docs/editing.md §26.1）。
pub(crate) fn image_to_premultiplied_rgba8(img: &Image) -> Result<Vec<u8>, EditorError> {
    let w = img.px.width();
    let h = img.px.height();
    let total = usize::try_from(u64::from(w) * u64::from(h) * 4)
        .map_err(|_| EditorError::TooLarge("入力画像が大きすぎます".into()))?;
    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| EditorError::TooLarge("入力画像用のメモリを確保できません".into()))?;
    out.resize(total, 0);
    let fmt = img.px.format();
    let palette = img.px.palette().map(|p| p.colors.as_slice());
    let w_usize = w as usize;
    for ty in 0..img.px.tiles_y() {
        for tx in 0..img.px.tiles_x() {
            let rect = img.px.tile_rect(tx, ty);
            let bytes = img.px.tile(tx, ty);
            let tw = rect.w as usize;
            let ox = rect.x as usize;
            let oy = rect.y as usize;
            let mut idx = 0usize;
            for_each_rgba8_key(fmt, palette, bytes, |key| {
                let [r, g, b, a] = key.to_be_bytes();
                let lx = idx % tw;
                let ly = idx / tw;
                idx += 1;
                let dst = ((oy + ly) * w_usize + (ox + lx)) * 4;
                if a == 255 {
                    out[dst] = r;
                    out[dst + 1] = g;
                    out[dst + 2] = b;
                    out[dst + 3] = 255;
                } else if a > 0 {
                    let a16 = u16::from(a);
                    out[dst] = ((u16::from(r) * a16 + 127) / 255) as u8;
                    out[dst + 1] = ((u16::from(g) * a16 + 127) / 255) as u8;
                    out[dst + 2] = ((u16::from(b) * a16 + 127) / 255) as u8;
                    out[dst + 3] = a;
                }
                true
            })
            .map_err(|e| EditorError::from_engine("入力画像を RGBA8 へ変換できません", e))?;
        }
    }
    Ok(out)
}

/// 推論マスク（`target_w × target_h` の `Gray8` PNG）を、`body_offset` 基準で目標キャンバス
/// `(canvas_w × canvas_h)` の `Gray8` PNG へ交差クリップ埋込する（docs/editing.md §26.4）。
/// 交差領域に非ゼロ画素が 1 つも無ければ `Ok(None)`（未検出扱い）を返す。
fn embed_mask_png_to_canvas(
    editor: &Editor,
    worker_png: &[u8],
    target: (u32, u32),
    canvas: (u32, u32),
    body_offset: IPoint,
    mon: &dyn Monitor,
) -> Result<Option<Vec<u8>>, EditorError> {
    let (target_w, target_h) = target;
    let (canvas_w, canvas_h) = canvas;
    if body_offset == (IPoint { x: 0, y: 0 }) && target_w == canvas_w && target_h == canvas_h {
        return Ok(Some(worker_png.to_vec()));
    }
    let limits = editor.runtime.preview(|e| e.limits().clone());
    let (decoded, _) = editor
        .runtime
        .preview(|_| {
            editor.codecs.decode(
                &mut Cursor::new(worker_png),
                "png",
                &DecodeOptions::default(),
                &limits,
                mon,
            )
        })
        .map_err(|e| EditorError::from_engine("生成されたマスク PNG を読めません", e))?;
    let Value::Image(src_img) = decoded else {
        return Err(EditorError::Failed(
            "生成されたマスク PNG が画像ではありません".into(),
        ));
    };
    if src_img.px.format() != PixelFormat::Gray8
        || src_img.px.width() != target_w
        || src_img.px.height() != target_h
    {
        return Err(EditorError::Failed(format!(
            "生成されたマスクの形式・大きさが合いません（{:?} {}×{}）",
            src_img.px.format(),
            src_img.px.width(),
            src_img.px.height()
        )));
    }
    let total = usize::try_from(u64::from(canvas_w) * u64::from(canvas_h))
        .map_err(|_| EditorError::TooLarge("マスクが大きすぎます".into()))?;
    let mut canvas_buf = Vec::new();
    canvas_buf
        .try_reserve_exact(total)
        .map_err(|_| EditorError::TooLarge("マスク用のメモリを確保できません".into()))?;
    canvas_buf.resize(total, 0);

    let dst_x0 = body_offset.x.max(0).min(i64::from(canvas_w)) as u32;
    let dst_y0 = body_offset.y.max(0).min(i64::from(canvas_h)) as u32;
    let dst_x1 = body_offset
        .x
        .saturating_add(i64::from(target_w))
        .max(0)
        .min(i64::from(canvas_w)) as u32;
    let dst_y1 = body_offset
        .y
        .saturating_add(i64::from(target_h))
        .max(0)
        .min(i64::from(canvas_h)) as u32;
    if dst_x1 <= dst_x0 || dst_y1 <= dst_y0 {
        return Ok(None);
    }

    let cw_usize = canvas_w as usize;
    let mut non_zero = 0u64;
    for ty in 0..src_img.px.tiles_y() {
        for tx in 0..src_img.px.tiles_x() {
            let rect = src_img.px.tile_rect(tx, ty);
            let tile_x0 = body_offset.x.saturating_add(rect.x);
            let tile_y0 = body_offset.y.saturating_add(rect.y);
            let tile_x1 = tile_x0.saturating_add(i64::from(rect.w));
            let tile_y1 = tile_y0.saturating_add(i64::from(rect.h));
            let ix0 = tile_x0.max(i64::from(dst_x0));
            let iy0 = tile_y0.max(i64::from(dst_y0));
            let ix1 = tile_x1.min(i64::from(dst_x1));
            let iy1 = tile_y1.min(i64::from(dst_y1));
            if ix1 <= ix0 || iy1 <= iy0 {
                continue;
            }
            let bytes = src_img.px.tile(tx, ty);
            let tw = rect.w as usize;
            for dy in iy0..iy1 {
                let sy = (dy - tile_y0) as usize;
                let sx0 = (ix0 - tile_x0) as usize;
                let copy_len = (ix1 - ix0) as usize;
                let src_row = &bytes[sy * tw + sx0..sy * tw + sx0 + copy_len];
                let dst_start = (dy as usize) * cw_usize + (ix0 as usize);
                for (i, &v) in src_row.iter().enumerate() {
                    if v > 0 {
                        canvas_buf[dst_start + i] = v;
                        non_zero += 1;
                    }
                }
            }
        }
    }
    if non_zero == 0 {
        return Ok(None);
    }
    drop(src_img);

    let encoded = editor
        .runtime
        .preview(|_| -> Result<Vec<u8>, EngineError> {
            let px = Raster::from_rows(canvas_w, canvas_h, PixelFormat::Gray8, None, &canvas_buf)?;
            // 符号化前に行バッファを即解放して同時確保ピークを抑える
            drop(canvas_buf);
            let val = Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }));
            Ok(editor.codecs.encode_bytes(&val, "png", &json!({}), mon)?.0)
        })
        .map_err(|e| EditorError::from_engine("埋込マスクを PNG へ符号化できません", e))?;
    Ok(Some(encoded))
}

fn acquire_ml_budget_locked(
    editor: &Editor,
    st: &mut State,
    bytes: u64,
) -> Result<Lease, EditorError> {
    let budget = editor.runtime.budget();
    match budget.try_acquire(bytes, Class::Interactive) {
        Ok(Some(lease)) => return Ok(lease),
        Ok(None) => {}
        Err(e) => {
            return Err(EditorError::TooLarge(format!(
                "機械学習マスク生成のメモリ予算を超えます：{e}"
            )));
        }
    }
    editor.evict_reclaimable_caches(st, None, true);
    match budget.try_acquire(bytes, Class::Interactive) {
        Ok(Some(lease)) => Ok(lease),
        Ok(None) => Err(EditorError::Busy(
            "メモリ予算が混み合っているため機械学習マスクを生成できません".into(),
        )),
        Err(e) => Err(EditorError::TooLarge(format!(
            "機械学習マスク生成のメモリ予算を超えます：{e}"
        ))),
    }
}

/// 親側 NFR-17 予算枠（`Class::Interactive`）を確保する。初回 `Ok(None)` 時は追い出し可能な
/// エディタキャッシュを 1 回だけ解放して再試行する。
fn acquire_ml_budget(editor: &Editor, bytes: u64) -> Result<Lease, EditorError> {
    let budget = editor.runtime.budget();
    match budget.try_acquire(bytes, Class::Interactive) {
        Ok(Some(lease)) => return Ok(lease),
        Ok(None) => {}
        Err(e) => {
            return Err(EditorError::TooLarge(format!(
                "機械学習マスク生成のメモリ予算を超えます：{e}"
            )));
        }
    }
    // 追い出し可能なキャッシュを 1 回だけ縮めてから再試行する（State ロックは短時間のみ）
    {
        let mut guard = editor.lock_state();
        if let Some(st) = guard.as_mut() {
            editor.evict_reclaimable_caches(st, None, true);
        }
    }
    match budget.try_acquire(bytes, Class::Interactive) {
        Ok(Some(lease)) => Ok(lease),
        Ok(None) => Err(EditorError::Busy(
            "メモリ予算が混み合っているため機械学習マスクを生成できません".into(),
        )),
        Err(e) => Err(EditorError::TooLarge(format!(
            "機械学習マスク生成のメモリ予算を超えます：{e}"
        ))),
    }
}

/// PNG バイト列をエディタ標準デコーダで復号する（`open`・`save`・`layers/merge` と 1 ビット同一の `DecodeStamp`）。
fn decode_mask_png(
    editor: &Editor,
    png_bytes: &[u8],
    mon: &dyn Monitor,
) -> Result<(Value, kura_engine::codec::DecodeStamp), EditorError> {
    let limits = editor.runtime.preview(|e| e.limits().clone());
    editor
        .runtime
        .preview(|_| {
            editor.codecs.decode(
                &mut Cursor::new(png_bytes),
                "png",
                &DecodeOptions::default(),
                &limits,
                mon,
            )
        })
        .map_err(|e| EditorError::from_engine("ML マスク PNG を読み込めません", e))
}

/// Phase 2〜3 共通本体（`State` ロックを保持しない状態で呼ぶこと）：
/// 1. `edit_ml_assets` キャッシュ照合（ヒット時はワーカー起動 0 回・復号のみ）
/// 2. ミス時は `MemoryBudget` 事前予約 → 乗算済み `Rgba8` 変換 → `input` 画像解放 → `provider.generate_mask` →
///    必要なら `(canvas_w, canvas_h)` 埋込 → `pre_register_check()` で登録前競合検査 → `ml_assets::register_png` → 復号。
fn resolve_or_generate_mask<F>(
    editor: &Editor,
    arbiter: &MlArbiter,
    provider: Option<Arc<dyn MlMaskProvider>>,
    generator: MlGenerator,
    prepared: PreparedMlInput,
    mon: &CombinedCancel,
    pre_register_check: F,
) -> Result<ResolvedMask, EditorError>
where
    F: Fn() -> Result<bool, EditorError>,
{
    if mon.canceled() {
        return Ok(ResolvedMask::Canceled);
    }
    if prepared.completely_outside {
        return Ok(ResolvedMask::Empty);
    }
    if !pre_register_check()? {
        return Ok(ResolvedMask::Superseded);
    }

    // 1. キャッシュ照合（ingest_guard → BlobPin → Db::write。State ロック・Arbiter・ML 予算は非保持。実ファイル整合性も検証）
    if let Some(hit) = ml_assets::lookup_cached_verified(
        &editor.library,
        &prepared.input_digest,
        generator.as_str(),
        &prepared.params_json,
        &prepared.input_key,
        Some((prepared.canvas_w, prepared.canvas_h)),
    )? {
        if mon.canceled() {
            drop(hit.pin);
            return Ok(ResolvedMask::Canceled);
        }
        // キャッシュヒット時はワーカー不要・元画像参照も即解放する
        let canvas_bytes =
            u64::from(prepared.canvas_w).saturating_mul(u64::from(prepared.canvas_h));
        drop(prepared.image);
        let path = editor
            .library
            .layout()
            .content_path(&hit.record.hash, &hit.record.ext);
        let png_len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let lease = match acquire_ml_budget(editor, canvas_bytes.saturating_add(png_len)) {
            Ok(l) => l,
            Err(err) => {
                drop(hit.pin);
                return Err(err);
            }
        };
        let png_bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(err) => {
                drop(lease);
                drop(hit.pin);
                return Err(EditorError::Failed(format!(
                    "キャッシュ済み ML マスクを読み込めません: {err}"
                )));
            }
        };
        let (decoded_val, decoded_stamp) = match decode_mask_png(editor, &png_bytes, mon) {
            Ok(pair) => pair,
            Err(err) => {
                drop(lease);
                drop(hit.pin);
                if matches!(err, EditorError::Canceled) || mon.canceled() {
                    return Ok(ResolvedMask::Canceled);
                }
                return Err(err);
            }
        };
        return Ok(ResolvedMask::Ready(Box::new(ResolvedMaskReady {
            hit,
            decoded_val,
            decoded_stamp,
            lease,
        })));
    }

    // 2. キャッシュミス：統一ロック順（MlArbiter → MemoryBudget）で取得し、AB-BA デッドロックを防ぐ（M32a）。
    let Some(provider) = provider else {
        return Err(EditorError::Unavailable(
            "この環境では機械学習のマスク生成に対応していません".into(),
        ));
    };
    let ml_slot = match arbiter.acquire(MlPriority::Interactive, mon) {
        Ok(guard) => guard,
        Err(MlWorkerError::Canceled) => return Ok(ResolvedMask::Canceled),
        Err(err) => return Err(worker_err_to_editor(err)),
    };
    if mon.canceled() {
        return Ok(ResolvedMask::Canceled);
    }
    if !pre_register_check()? {
        return Ok(ResolvedMask::Superseded);
    }
    let needs_embed = prepared.body_offset != IPoint { x: 0, y: 0 }
        || prepared.target_w != prepared.canvas_w
        || prepared.target_h != prepared.canvas_h;
    let target_pixels = u64::from(prepared.target_w).saturating_mul(u64::from(prepared.target_h));
    let canvas_pixels = u64::from(prepared.canvas_w).saturating_mul(u64::from(prepared.canvas_h));
    let src_bytes = raster_byte_len(&prepared.image);
    let peak_bytes = if needs_embed {
        // 推論段階（元画像 + 乗算/ストレート RGBA8 + 出力 PNG 復号）と、埋込符号化段階（大キャンバス canvas_buf + Raster + PNG 出力余裕）の
        // 同時確保ピークの大きい方を保守的に予約する（大キャンバス上の小配置レイヤーや Rgba16 入力でも実ピークを下回らない）。
        let worker_phase_peak = target_pixels
            .saturating_mul(4)
            .saturating_add(target_pixels)
            .max(src_bytes.saturating_add(target_pixels.saturating_mul(4)));
        let embed_phase_peak = canvas_pixels
            .saturating_mul(2)
            .saturating_add(target_pixels.max(canvas_pixels / 2))
            .saturating_add(64 * 1024);
        worker_phase_peak.max(embed_phase_peak)
    } else {
        target_pixels
            .saturating_mul(4)
            .saturating_add(canvas_pixels)
            .max(src_bytes.saturating_add(target_pixels.saturating_mul(4)))
    };
    let lease = acquire_ml_budget(editor, peak_bytes)?;

    if mon.canceled() {
        return Ok(ResolvedMask::Canceled);
    }

    let rgba_buf = if generator == MlGenerator::BiRefNet {
        image_to_straight_rgba8(&prepared.image)?
    } else {
        image_to_premultiplied_rgba8(&prepared.image)?
    };
    // 変換直後に描画済み元画像ハンドルを解放してピーク実メモリを抑える
    drop(prepared.image);

    if mon.canceled() {
        return Ok(ResolvedMask::Canceled);
    }

    let req = MlMaskRequest {
        generator,
        color_space: prepared.color_space,
        width: prepared.target_w,
        height: prepared.target_h,
        rgba_premultiplied: rgba_buf,
        staging_dir: editor.library.layout().staging_dir(),
    };
    let generated_res = provider.generate_mask(req, mon);
    // 推論完了直後に Arbiter 枠を解放し、埋込・復号・台帳登録を跨いで排他枠を保持しない
    drop(ml_slot);
    let generated = match generated_res {
        Ok(MlMaskOutcome::Generated(g)) => g,
        Ok(MlMaskOutcome::Empty) => return Ok(ResolvedMask::Empty),
        Err(MlWorkerError::Canceled) => return Ok(ResolvedMask::Canceled),
        Err(err) => {
            if mon.canceled() {
                return Ok(ResolvedMask::Canceled);
            }
            return Err(worker_err_to_editor(err));
        }
    };

    if mon.canceled() {
        return Ok(ResolvedMask::Canceled);
    }

    let final_png = match embed_mask_png_to_canvas(
        editor,
        &generated.png_bytes,
        (prepared.target_w, prepared.target_h),
        (prepared.canvas_w, prepared.canvas_h),
        prepared.body_offset,
        mon,
    )? {
        Some(bytes) => bytes,
        None => return Ok(ResolvedMask::Empty),
    };

    // 登録前競合検査：待機中にキャンセルまたは文書・選択・対象の変化があれば DB・blobs を 1 バイトも書かずに即破棄する
    if mon.canceled() {
        return Ok(ResolvedMask::Canceled);
    }
    if !pre_register_check()? {
        return Ok(ResolvedMask::Superseded);
    }

    // 出力 PNG を事前復号（予算 lease 保持下）
    let (decoded_val, decoded_stamp) = match decode_mask_png(editor, &final_png, mon) {
        Ok(pair) => pair,
        Err(err) if matches!(err, EditorError::Canceled) || mon.canceled() => {
            return Ok(ResolvedMask::Canceled);
        }
        Err(err) => return Err(err),
    };

    if mon.canceled() {
        return Ok(ResolvedMask::Canceled);
    }
    if !pre_register_check()? {
        return Ok(ResolvedMask::Superseded);
    }

    // 台帳登録（Pin-before-commit：State ロック非保持下）
    let hit = ml_assets::register_png(
        &editor.library,
        &final_png,
        &NewMlAsset {
            generator: generator.as_str(),
            params_json: &prepared.params_json,
            input_digest: prepared.input_digest,
            input_key: prepared.input_key,
            os_version: &generated.os_version,
            compute_device: &generated.compute_device,
        },
    )?;

    #[cfg(test)]
    fire_test_after_register_png_hook();

    Ok(ResolvedMask::Ready(Box::new(ResolvedMaskReady {
        hit,
        decoded_val,
        decoded_stamp,
        lease,
    })))
}

/// Phase 4 の失敗・競合時に `State` ロックを解放した**外**で `BlobPin` を drop し、
/// 未参照となった新規登録 ML 素材を即座に回収する。
fn discard_unused_pin(library: &crate::library::Library, pin: BlobPin) {
    drop(pin);
    if let Err(err) = ml_assets::sweep_unreferenced(library) {
        tracing::warn!(%err, "未適用 ML 固定素材の回収に失敗しました");
    }
}

/// Phase 4 共通：`fixed_pool` へ復号済みマスクを登録（未登録時のみ `register_fixed_external`）し、
/// 呼び出し側でロールバックできるよう `(opt_digest, inserted_into_pool)` を返す。
fn ensure_mask_in_fixed_pool(
    editor: &Editor,
    st: &mut State,
    hash: Digest,
    blob_id: i64,
    decoded_val: Value,
    decoded_stamp: &kura_engine::codec::DecodeStamp,
    lease: Lease,
) -> Result<((Digest, [u8; 32]), bool), EditorError> {
    let opt_digest = anchors::options_digest(&DecodeOptions::default())?;
    let pool_key = (hash, opt_digest);
    if st.fixed_pool.contains_key(&pool_key) {
        drop(lease);
        return Ok((pool_key, false));
    }
    let shape = decoded_val.shape();
    let fp_input = FingerprintedInput::decoded(decoded_val, hash, decoded_stamp);
    // ピーク予約 lease を直前に解放し、同じ復号値の枠を st.lease へ隙間・二重計上なしで引き継ぐ
    drop(lease);
    register_fixed_external(st, &editor.runtime, &fp_input.value)?;
    st.fixed_pool.insert(
        pool_key,
        LoadedFixed {
            input: fp_input,
            shape,
            blob_id,
            format: "png",
        },
    );
    Ok((pool_key, true))
}

fn rollback_fixed_pool_insert(
    st: &mut State,
    pool_key: (Digest, [u8; 32]),
    inserted_into_pool: bool,
) {
    if inserted_into_pool && let Some(removed) = st.fixed_pool.remove(&pool_key) {
        st.cache.unregister_external(&removed.input.value);
        settle(st);
    }
}

fn push_node(
    g: &mut Graph,
    op: &str,
    v: u16,
    inputs: Vec<PortRef>,
    params: serde_json::Value,
    meta: Option<NodeMeta>,
) -> Result<NodeId, EditorError> {
    let id = NodeId(g.next_id);
    if id.0 >= MAX_USER_NODE_ID {
        return Err(EditorError::TooLarge("ノードの ID を使い切りました".into()));
    }
    g.next_id = g.next_id.saturating_add(1);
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

fn identity_refine_params_json() -> Result<serde_json::Value, EditorError> {
    serde_json::to_value(RefineParams {
        morph: 0,
        feather: 0.0,
        invert: false,
    })
    .map_err(|e| EditorError::Failed(format!("mask.refine の引数を直列化できません: {e}")))
}

fn default_blend_params_json() -> Result<serde_json::Value, EditorError> {
    serde_json::to_value(BlendParams {
        mode: LayerBlendMode::Normal,
        composite: LayerComposite::Over,
        opacity: 1.0,
        offset: IPoint { x: 0, y: 0 },
    })
    .map_err(|e| EditorError::Failed(format!("layer.blend の引数を直列化できません: {e}")))
}

/// 1 コマ静止画エディタで被写体（`Foreground`）・人物（`Person`）・高精度切り抜き（`BiRefNet`）を検出し、
/// 現在の選択範囲へ `combine` モードで合成する（`edit_ml_select` の本体。docs/editing.md §26.4・§26.11）。
pub fn ml_select(
    env: &EditorEnv<'_>,
    session: &str,
    generator: MlGenerator,
    combine: SelectionCombineMode,
    vp: &ImageViewport,
) -> Result<MlSelectOutcome, EditorError> {
    ml_select_with_op(env, session, generator, combine, vp, None)
}

/// キャンセル相関 ID `op_id` 付きで被写体・人物・BiRefNet を選択範囲へ合成する（M32b-4）。
pub fn ml_select_with_op(
    env: &EditorEnv<'_>,
    session: &str,
    generator: MlGenerator,
    combine: SelectionCombineMode,
    vp: &ImageViewport,
    op_id: Option<u64>,
) -> Result<MlSelectOutcome, EditorError> {
    if !matches!(
        generator,
        MlGenerator::Foreground | MlGenerator::Person | MlGenerator::BiRefNet
    ) {
        return Ok(MlSelectOutcome::Failed(
            EditorError::Unavailable(format!(
                "このバージョンでは生成器 {} のワンクリック選択に対応していません",
                generator.as_str()
            ))
            .problem(),
        ));
    }
    let editor = editor_of(env, session)?;
    let (_slot_guard, mon) = match acquire_ml_slot_with_op(&editor, op_id) {
        Ok(ok) => ok,
        Err(problem) => return Ok(MlSelectOutcome::Failed(problem)),
    };

    // Phase 1: 短時間だけ State ロックを取り、対象検証・等倍描画・スナップショット採取を行う
    let (prepared, snap_rev, snap_sel_seq, snap_full) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        if mon.canceled() {
            return Ok(MlSelectOutcome::Canceled);
        }
        if st.audio.is_some() {
            return Ok(MlSelectOutcome::Failed(
                invalid_err("音声のエディタでは機械学習の選択を使えません").problem(),
            ));
        }
        if generator == MlGenerator::BiRefNet && st.session.is_provisional() {
            return Ok(MlSelectOutcome::Failed(
                EditorError::Conflict(
                    "確定していないプレビュー中は高精度切り抜き（BiRefNet）を実行できません".into(),
                )
                .problem(),
            ));
        }
        let (full, _) = match require_single_image(st) {
            Ok(ok) => ok,
            Err(e) => return Ok(MlSelectOutcome::Failed(e.problem())),
        };
        let (w32, h32) = match check_ml_dims(full.0, full.1, "キャンバス画像") {
            Ok(ok) => ok,
            Err(e) => return Ok(MlSelectOutcome::Failed(e.problem())),
        };
        let snap = st.session.current().clone();
        let out_port = match snap.outputs().iter().find(|o| o.id == st.output) {
            Some(o) => o.from,
            None => {
                return Ok(MlSelectOutcome::Failed(
                    EditorError::Failed("文書に出力がありません".into()).problem(),
                ));
            }
        };
        let cur_plan_in = st.plan_inputs(&st.plan);
        let fps = match editor
            .runtime
            .preview(|e| e.fingerprints(&st.plan, &cur_plan_in))
        {
            Ok(f) => f,
            Err(e) => {
                return Ok(MlSelectOutcome::Failed(
                    EditorError::from_engine("出力指紋を計算できません", e).problem(),
                ));
            }
        };
        let Some(port_fp) = fps.port(out_port) else {
            return Ok(MlSelectOutcome::Failed(
                EditorError::Failed("出力ポートの指紋がありません".into()).problem(),
            ));
        };
        let input_key = compute_ml_input_key(port_fp, IPoint { x: 0, y: 0 }, full);
        let (img, input_digest) = match render_port_level0(&editor, st, &snap, out_port, &mon) {
            Ok(ok) => ok,
            Err(EditorError::Canceled) => return Ok(MlSelectOutcome::Canceled),
            Err(e) => return Ok(MlSelectOutcome::Failed(e.problem())),
        };
        if img.px.width() != w32 || img.px.height() != h32 {
            // Dim::AtMost 等で実寸が推論上限と異なる場合、実寸を再検証して input_key を実寸へ合わせる
            let actual = (u64::from(img.px.width()), u64::from(img.px.height()));
            let (aw, ah) = match check_ml_dims(actual.0, actual.1, "キャンバス画像") {
                Ok(ok) => ok,
                Err(e) => return Ok(MlSelectOutcome::Failed(e.problem())),
            };
            st.remember_resolved_size(st.session.rev(), actual);
            let actual_key = compute_ml_input_key(port_fp, IPoint { x: 0, y: 0 }, actual);
            let cs = resolve_ml_color_space(snap.working_color_space(), &img);
            let params_json =
                canonical_params_json_for(generator, aw, ah, aw, ah, IPoint { x: 0, y: 0 });
            (
                PreparedMlInput {
                    image: img,
                    input_digest,
                    input_key: actual_key,
                    params_json,
                    color_space: cs,
                    target_w: aw,
                    target_h: ah,
                    canvas_w: aw,
                    canvas_h: ah,
                    body_offset: IPoint { x: 0, y: 0 },
                    completely_outside: false,
                },
                st.session.rev(),
                st.selection.change_seq(),
                actual,
            )
        } else {
            let cs = resolve_ml_color_space(snap.working_color_space(), &img);
            let params_json =
                canonical_params_json_for(generator, w32, h32, w32, h32, IPoint { x: 0, y: 0 });
            (
                PreparedMlInput {
                    image: img,
                    input_digest,
                    input_key,
                    params_json,
                    color_space: cs,
                    target_w: w32,
                    target_h: h32,
                    canvas_w: w32,
                    canvas_h: h32,
                    body_offset: IPoint { x: 0, y: 0 },
                    completely_outside: false,
                },
                st.session.rev(),
                st.selection.change_seq(),
                full,
            )
        }
    };

    let check_select_fresh = |st: &State| -> bool {
        if st.session.rev() != snap_rev || st.selection.change_seq() != snap_sel_seq {
            return false;
        }
        matches!(require_single_image(st), Ok((full, _)) if full == snap_full)
    };

    // Phase 2〜3: State ロックの外でキャッシュ照合・ワーカー推論・台帳登録を実行
    let provider = env.engine.ml_mask_provider();
    let arbiter = env.engine.ml_arbiter();
    let resolved = match resolve_or_generate_mask(
        &editor,
        arbiter,
        provider,
        generator,
        prepared,
        &mon,
        || {
            let guard = editor.lock_state();
            let Some(st) = guard.as_ref() else {
                return Ok(false);
            };
            Ok(check_select_fresh(st))
        },
    ) {
        Ok(r) => r,
        Err(EditorError::Canceled) => return Ok(MlSelectOutcome::Canceled),
        Err(e) => return Ok(MlSelectOutcome::Failed(e.problem())),
    };

    let (hit, decoded_val, decoded_stamp, lease) = match resolved {
        ResolvedMask::Ready(ready) => (
            ready.hit,
            ready.decoded_val,
            ready.decoded_stamp,
            ready.lease,
        ),
        ResolvedMask::Empty => {
            return Ok(MlSelectOutcome::Empty {
                message: empty_message(generator),
            });
        }
        ResolvedMask::Canceled => return Ok(MlSelectOutcome::Canceled),
        ResolvedMask::Superseded => return Ok(MlSelectOutcome::Superseded),
    };

    // Phase 4: State ロックを再取得して最終整合確認 → fixed_pool & ml_pins 登録 → 選択範囲へ合成
    let mut redundant_pins: Vec<BlobPin> = Vec::new();
    let mut unused_pin: Option<BlobPin> = None;
    let mut evicted_pins: Vec<BlobPin> = Vec::new();
    let outcome = {
        let mut guard = editor.lock_state();
        if mon.canceled() {
            drop(lease);
            unused_pin = Some(hit.pin);
            Ok(MlSelectOutcome::Canceled)
        } else if let Some(st) = guard.as_mut() {
            if !check_select_fresh(st) {
                drop(lease);
                unused_pin = Some(hit.pin);
                Ok(MlSelectOutcome::Superseded)
            } else {
                let hash = Digest(hit.record.hash);
                let sel_ticket = editor.selection_latest.issue(editor.cancel.clone());
                editor.selection_latest.supersede(sel_ticket.generation());
                match ensure_mask_in_fixed_pool(
                    &editor,
                    st,
                    hash,
                    hit.record.blob_id,
                    decoded_val,
                    &decoded_stamp,
                    lease,
                ) {
                    Ok((pool_key, inserted_into_pool)) => {
                        match apply_fixed_mask_selection(&editor, st, hash, combine, vp, &mon) {
                            Ok(summary) => {
                                if let Some(old) = st.ml_pins.insert(hit.record.hash, hit.pin) {
                                    redundant_pins.push(old);
                                }
                                st.had_ml_activity = true;
                                st.ml_remembered_hash_generators
                                    .insert(hash, generator.as_str().to_string());
                                st.ml_meta_cache.clear();
                                evicted_pins = sync_ml_pins(st);
                                Ok(MlSelectOutcome::Applied(Box::new(summary)))
                            }
                            Err(err) => {
                                rollback_fixed_pool_insert(st, pool_key, inserted_into_pool);
                                unused_pin = Some(hit.pin);
                                if matches!(err, EditorError::Canceled) || mon.canceled() {
                                    Ok(MlSelectOutcome::Canceled)
                                } else {
                                    Ok(MlSelectOutcome::Failed(err.problem()))
                                }
                            }
                        }
                    }
                    Err(err) => {
                        unused_pin = Some(hit.pin);
                        Ok(MlSelectOutcome::Failed(err.problem()))
                    }
                }
            }
        } else {
            drop(lease);
            unused_pin = Some(hit.pin);
            Ok(MlSelectOutcome::Canceled)
        }
    };
    drop(redundant_pins);
    if let Some(pin) = unused_pin {
        discard_unused_pin(&editor.library, pin);
    }
    drop_ml_pins_outside_lock(&editor.library, evicted_pins);
    outcome
}

/// Phase 1 の `ml_remove_background` 用スナップショット検証情報。
#[derive(Debug, Clone)]
enum RemoveBgVerify {
    Background {
        root_input: PortRef,
        root_chain_entry: PortRef,
        blank_fmt: PixelFormat,
        canvas_w: u32,
        canvas_h: u32,
        input_key: [u8; 32],
    },
    Layer {
        layer_id: NodeId,
        kind: LayerKind,
        input_key: [u8; 32],
    },
}

fn compile_head_plan(
    editor: &Editor,
    st: &State,
    head: &kura_engine::session::Snapshot,
) -> Result<(kura_engine::Plan, BTreeMap<InputId, kura_engine::Shape>), EditorError> {
    let head_shapes = st.shapes_for(head);
    let plan = if st.plan_rev == st.session.head_rev() {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(head, &head_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };
    Ok((plan, head_shapes))
}

fn verify_remove_bg_still_fresh(
    editor: &Editor,
    st: &State,
    snap_rev: Rev,
    snap_head_rev: Rev,
    verify: &RemoveBgVerify,
) -> bool {
    if st.session.rev() != snap_rev || st.session.head_rev() != snap_head_rev || st.needs_reopen {
        return false;
    }
    let head = st.session.head();
    let g = head.to_graph();
    let Some(parsed) = parse_graph(&g, st.output) else {
        return false;
    };
    let Ok((head_plan, head_shapes)) = compile_head_plan(editor, st, head) else {
        return false;
    };
    let head_inputs = st.fingerprinted_inputs_for(head);
    let plan_in = plan_inputs(&head_plan, &head_inputs);
    let Ok(fps) = editor
        .runtime
        .preview(|e| e.fingerprints(&head_plan, &plan_in))
    else {
        return false;
    };
    let limits = editor.runtime.preview(|e| e.limits().clone());
    match verify {
        RemoveBgVerify::Background {
            root_input,
            root_chain_entry,
            canvas_w,
            canvas_h,
            input_key,
            ..
        } => {
            if parsed.root_input != *root_input || parsed.root_chain_entry != *root_chain_entry {
                return false;
            }
            let Some(fp) = fps.port(parsed.root_chain_entry) else {
                return false;
            };
            compute_ml_input_key(
                fp,
                IPoint { x: 0, y: 0 },
                (u64::from(*canvas_w), u64::from(*canvas_h)),
            ) == *input_key
        }
        RemoveBgVerify::Layer {
            layer_id,
            kind,
            input_key,
        } => {
            let Some(layer) = parsed.layer(*layer_id) else {
                return false;
            };
            if layer.kind != *kind
                || layer.selection_transform
                || parsed.is_effectively_locked(*layer_id)
            {
                return false;
            }
            let Some((in_port, body_offset, prev_dims)) = layer_ml_input_spec(
                &g,
                &parsed,
                &head_plan,
                &head_shapes,
                &head_inputs,
                &limits,
                layer,
            ) else {
                return false;
            };
            let Some(fp) = fps.port(in_port) else {
                return false;
            };
            compute_ml_input_key(fp, body_offset, prev_dims) == *input_key
        }
    }
}

/// 対象（背景または `Image`・`Pixel`・`IsolatedGroup` レイヤー）へ `vision.foreground/1` による
/// 非破壊レイヤーマスクを 1 操作で適用する（`edit_ml_remove_background` の本体。docs/editing.md §26.4）。
pub fn ml_remove_background(
    env: &EditorEnv<'_>,
    session: &str,
    target: MlRemoveBgTarget,
    vp: &Viewport,
) -> Result<MlStepOutcome, EditorError> {
    ml_remove_background_with_generator(env, session, target, MlGenerator::Foreground, vp)
}

/// 生成器（`vision.foreground/1` または `coreml.birefnet/1`）を指定して非破壊レイヤーマスクを 1 操作で適用する
/// （M32b-4。docs/editing/ml-selection.md §26.11）。
pub fn ml_remove_background_with_generator(
    env: &EditorEnv<'_>,
    session: &str,
    target: MlRemoveBgTarget,
    generator: MlGenerator,
    vp: &Viewport,
) -> Result<MlStepOutcome, EditorError> {
    ml_remove_background_with_generator_op(env, session, target, generator, vp, None)
}

/// 生成器およびキャンセル相関 ID `op_id` を指定して非破壊レイヤーマスクを 1 操作で適用する（M32b-4）。
pub fn ml_remove_background_with_generator_op(
    env: &EditorEnv<'_>,
    session: &str,
    target: MlRemoveBgTarget,
    generator: MlGenerator,
    vp: &Viewport,
    op_id: Option<u64>,
) -> Result<MlStepOutcome, EditorError> {
    if !matches!(generator, MlGenerator::Foreground | MlGenerator::BiRefNet) {
        return Ok(MlStepOutcome::Failed(
            EditorError::Unavailable(format!(
                "このバージョンでは生成器 {} の背景削除に対応していません",
                generator.as_str()
            ))
            .problem(),
        ));
    }
    let editor = editor_of(env, session)?;
    let (_slot_guard, mon) = match acquire_ml_slot_with_op(&editor, op_id) {
        Ok(ok) => ok,
        Err(problem) => return Ok(MlStepOutcome::Failed(problem)),
    };

    // Phase 1: State ロック内で対象検証・等倍入力描画・スナップショット採取
    let (prepared, snap_rev, snap_head_rev, verify) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        if mon.canceled() {
            return Ok(MlStepOutcome::Canceled);
        }
        if st.audio.is_some() {
            return Ok(MlStepOutcome::Failed(
                invalid_err("音声のエディタでは背景を削除できません").problem(),
            ));
        }
        if st.needs_reopen {
            return Ok(MlStepOutcome::Failed(
                EditorError::Conflict(
                    "バージョンに戻したので、エディタを開き直してください".into(),
                )
                .problem(),
            ));
        }
        if generator == MlGenerator::BiRefNet && st.session.is_provisional() {
            return Ok(MlStepOutcome::Failed(
                EditorError::Conflict(
                    "確定していないプレビュー中は背景削除（BiRefNet）を実行できません".into(),
                )
                .problem(),
            ));
        }
        if let Err(e) = require_single_image(st) {
            return Ok(MlStepOutcome::Failed(e.problem()));
        }
        let head = st.session.head().clone();
        let g = head.to_graph();
        let Some(parsed) = parse_graph(&g, st.output) else {
            return Ok(MlStepOutcome::Failed(
                invalid_err("この文書のレイヤー構造を解析できません").problem(),
            ));
        };
        let (head_plan, head_shapes) = match compile_head_plan(&editor, st, &head) {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let head_inputs = st.fingerprinted_inputs_for(&head);
        let plan_in = plan_inputs(&head_plan, &head_inputs);
        let fps = match editor
            .runtime
            .preview(|e| e.fingerprints(&head_plan, &plan_in))
        {
            Ok(f) => f,
            Err(e) => {
                return Ok(MlStepOutcome::Failed(
                    EditorError::from_engine("構造指紋を計算できません", e).problem(),
                ));
            }
        };
        let limits = editor.runtime.preview(|e| e.limits().clone());

        let (in_port, port_fp, body_offset, prev_dims, mut verify_template) = match target {
            MlRemoveBgTarget::Background => {
                if let PortRef::Node { id } = parsed.root_input
                    && g.nodes.iter().any(|n| n.id == id && n.op == "image.blank")
                {
                    return Ok(MlStepOutcome::Failed(
                        invalid_err(
                            "透明な背景からは背景を削除できません（対象のレイヤーを選んでください）",
                        )
                        .problem(),
                    ));
                }
                let Some((rw, rh, rfmt)) = resolve_port_image_dims_and_fmt(
                    &g,
                    &head_plan,
                    &head_shapes,
                    &head_inputs,
                    &limits,
                    parsed.root_chain_entry,
                ) else {
                    return Ok(MlStepOutcome::Failed(
                        invalid_err("背景の大きさを解決できません").problem(),
                    ));
                };
                let (cw, ch) = match check_ml_dims(rw, rh, "背景画像") {
                    Ok(ok) => ok,
                    Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
                };
                let blank_fmt = if matches!(
                    rfmt,
                    PixelFormat::Rgb16
                        | PixelFormat::Rgba16
                        | PixelFormat::Gray16
                        | PixelFormat::GrayA16
                ) {
                    PixelFormat::Rgba16
                } else {
                    PixelFormat::Rgba8
                };
                let Some(fp) = fps.port(parsed.root_chain_entry) else {
                    return Ok(MlStepOutcome::Failed(
                        EditorError::Failed("背景ポートの指紋がありません".into()).problem(),
                    ));
                };
                let key = compute_ml_input_key(fp, IPoint { x: 0, y: 0 }, (rw, rh));
                (
                    parsed.root_chain_entry,
                    fp,
                    IPoint { x: 0, y: 0 },
                    (rw, rh),
                    RemoveBgVerify::Background {
                        root_input: parsed.root_input,
                        root_chain_entry: parsed.root_chain_entry,
                        blank_fmt,
                        canvas_w: cw,
                        canvas_h: ch,
                        input_key: key,
                    },
                )
            }
            MlRemoveBgTarget::Layer(layer_id) => {
                let Some(layer) = parsed.layer(layer_id) else {
                    return Ok(MlStepOutcome::Failed(
                        invalid_err("対象のレイヤーが見つかりません").problem(),
                    ));
                };
                if parsed.is_effectively_locked(layer_id) {
                    return Ok(MlStepOutcome::Failed(
                        invalid_err("ロックされたレイヤーには背景を削除を使えません").problem(),
                    ));
                }
                if layer.selection_transform {
                    return Ok(MlStepOutcome::Failed(
                        invalid_err("選択範囲の変形レイヤーには背景を削除を使えません").problem(),
                    ));
                }
                match layer.kind {
                    LayerKind::Image | LayerKind::Pixel | LayerKind::IsolatedGroup => {}
                    LayerKind::Adjustment => {
                        return Ok(MlStepOutcome::Failed(
                            invalid_err("調整・効果レイヤーには背景を削除を使えません").problem(),
                        ));
                    }
                    LayerKind::PassThroughGroup => {
                        return Ok(MlStepOutcome::Failed(
                            invalid_err(
                                "通過グループには背景を削除を使えません（分離グループへ切り替えてください）",
                            )
                            .problem(),
                        ));
                    }
                    LayerKind::Text => {
                        return Ok(MlStepOutcome::Failed(
                            invalid_err("文字レイヤーには背景を削除を使えません").problem(),
                        ));
                    }
                    LayerKind::Shape => {
                        return Ok(MlStepOutcome::Failed(
                            invalid_err("図形レイヤーには背景を削除を使えません").problem(),
                        ));
                    }
                }
                let Some((in_port, body_offset, prev_dims)) = layer_ml_input_spec(
                    &g,
                    &parsed,
                    &head_plan,
                    &head_shapes,
                    &head_inputs,
                    &limits,
                    layer,
                ) else {
                    return Ok(MlStepOutcome::Failed(
                        invalid_err("対象レイヤーの入力を解決できません").problem(),
                    ));
                };
                let Some(fp) = fps.port(in_port) else {
                    return Ok(MlStepOutcome::Failed(
                        EditorError::Failed("対象レイヤーの指紋がありません".into()).problem(),
                    ));
                };
                let key = compute_ml_input_key(fp, body_offset, prev_dims);
                (
                    in_port,
                    fp,
                    body_offset,
                    prev_dims,
                    RemoveBgVerify::Layer {
                        layer_id,
                        kind: layer.kind,
                        input_key: key,
                    },
                )
            }
        };

        let (mut cw, mut ch) = match check_ml_dims(prev_dims.0, prev_dims.1, "マスク対象キャンバス")
        {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let Some((tw64, th64, _)) = resolve_port_image_dims_and_fmt(
            &g,
            &head_plan,
            &head_shapes,
            &head_inputs,
            &limits,
            in_port,
        ) else {
            return Ok(MlStepOutcome::Failed(
                invalid_err("対象画像の大きさを解決できません").problem(),
            ));
        };
        let (tw, th) = match check_ml_dims(tw64, th64, "対象画像") {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let completely_outside = !intersects_canvas(tw, th, cw, ch, body_offset);
        let mut input_key = match &verify_template {
            RemoveBgVerify::Background { input_key, .. }
            | RemoveBgVerify::Layer { input_key, .. } => *input_key,
        };
        let (img, input_digest) = if completely_outside {
            // 完全非交差時は描画もワーカー起動も不要（即 Empty へ）
            return Ok(MlStepOutcome::Empty {
                message: empty_message(generator),
            });
        } else {
            match render_port_level0(&editor, st, &head, in_port, &mon) {
                Ok(ok) => ok,
                Err(EditorError::Canceled) => return Ok(MlStepOutcome::Canceled),
                Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
            }
        };
        let actual_tw = img.px.width();
        let actual_th = img.px.height();
        let (actual_tw, actual_th) =
            match check_ml_dims(u64::from(actual_tw), u64::from(actual_th), "対象画像") {
                Ok(ok) => ok,
                Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
            };
        // `Dim::AtMost` 等で背景の実寸が推論寸法と異なる場合、`ml_select` と対称に
        // `cw`/`ch`・`verify_template`・`input_key` を実寸へ同期する。
        if let RemoveBgVerify::Background {
            canvas_w,
            canvas_h,
            input_key: bg_key,
            ..
        } = &mut verify_template
            && (actual_tw != cw || actual_th != ch)
        {
            cw = actual_tw;
            ch = actual_th;
            *canvas_w = actual_tw;
            *canvas_h = actual_th;
            st.remember_resolved_size(
                st.session.rev(),
                (u64::from(actual_tw), u64::from(actual_th)),
            );
            let actual_key = compute_ml_input_key(
                port_fp,
                IPoint { x: 0, y: 0 },
                (u64::from(actual_tw), u64::from(actual_th)),
            );
            *bg_key = actual_key;
            input_key = actual_key;
        }
        let cs = resolve_ml_color_space(head.working_color_space(), &img);
        let params_json =
            canonical_params_json_for(generator, actual_tw, actual_th, cw, ch, body_offset);
        let outside_actual = !intersects_canvas(actual_tw, actual_th, cw, ch, body_offset);
        (
            PreparedMlInput {
                image: img,
                input_digest,
                input_key,
                params_json,
                color_space: cs,
                target_w: actual_tw,
                target_h: actual_th,
                canvas_w: cw,
                canvas_h: ch,
                body_offset,
                completely_outside: outside_actual,
            },
            st.session.rev(),
            st.session.head_rev(),
            verify_template,
        )
    };

    // Phase 2〜3: State ロックの外でキャッシュ照合・推論・埋込・台帳登録
    let provider = env.engine.ml_mask_provider();
    let arbiter = env.engine.ml_arbiter();
    let resolved = match resolve_or_generate_mask(
        &editor,
        arbiter,
        provider,
        generator,
        prepared,
        &mon,
        || {
            let guard = editor.lock_state();
            let Some(st) = guard.as_ref() else {
                return Ok(false);
            };
            Ok(verify_remove_bg_still_fresh(
                &editor,
                st,
                snap_rev,
                snap_head_rev,
                &verify,
            ))
        },
    ) {
        Ok(r) => r,
        Err(EditorError::Canceled) => return Ok(MlStepOutcome::Canceled),
        Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
    };

    let (hit, decoded_val, decoded_stamp, lease) = match resolved {
        ResolvedMask::Ready(ready) => (
            ready.hit,
            ready.decoded_val,
            ready.decoded_stamp,
            ready.lease,
        ),
        ResolvedMask::Empty => {
            return Ok(MlStepOutcome::Empty {
                message: empty_message(generator),
            });
        }
        ResolvedMask::Canceled => return Ok(MlStepOutcome::Canceled),
        ResolvedMask::Superseded => return Ok(MlStepOutcome::Superseded),
    };

    // Phase 4: State ロックを再取得して最終検証 → 1 操作グラフ適用 → 下書き即時反映 → 描画
    let mut redundant_pins: Vec<BlobPin> = Vec::new();
    let mut unused_pin: Option<BlobPin> = None;
    let mut evicted_pins: Vec<BlobPin> = Vec::new();
    let outcome = {
        let mut guard = editor.lock_state();
        if mon.canceled() {
            drop(lease);
            unused_pin = Some(hit.pin);
            Ok(MlStepOutcome::Canceled)
        } else if let Some(st) = guard.as_mut() {
            if !verify_remove_bg_still_fresh(&editor, st, snap_rev, snap_head_rev, &verify) {
                drop(lease);
                unused_pin = Some(hit.pin);
                Ok(MlStepOutcome::Superseded)
            } else {
                let hash = Digest(hit.record.hash);
                match ensure_mask_in_fixed_pool(
                    &editor,
                    st,
                    hash,
                    hit.record.blob_id,
                    decoded_val,
                    &decoded_stamp,
                    lease,
                ) {
                    Ok((pool_key, inserted_into_pool)) => {
                        let apply_res = apply_remove_bg_graph(&editor, st, hash, &verify);
                        match apply_res {
                            Ok((created_ids, target_layer_id)) => {
                                if let Some(old) = st.ml_pins.insert(hit.record.hash, hit.pin) {
                                    redundant_pins.push(old);
                                }
                                st.had_ml_activity = true;
                                st.ml_remembered_generators
                                    .insert(target_layer_id, generator.as_str().to_string());
                                st.ml_remembered_hash_generators
                                    .insert(hash, generator.as_str().to_string());
                                st.ml_meta_cache.clear();
                                let ticket = editor.latest.issue(editor.cancel.clone());
                                editor.latest.supersede(ticket.generation());
                                let step_res = finish_ml_graph_step(
                                    &editor,
                                    env,
                                    st,
                                    created_ids,
                                    vp,
                                    &ticket,
                                );
                                evicted_pins = sync_ml_pins(st);
                                // コミット＆下書きスケジュール完了後の描画失敗・セッション閉鎖は
                                // 「無変更」を示す Ok(Canceled) へ丸めず Editor::run と同じく Err で伝播する
                                step_res.map(|step_out| MlStepOutcome::Applied(Box::new(step_out)))
                            }
                            Err(err) => {
                                rollback_fixed_pool_insert(st, pool_key, inserted_into_pool);
                                unused_pin = Some(hit.pin);
                                Ok(MlStepOutcome::Failed(err.problem()))
                            }
                        }
                    }
                    Err(err) => {
                        unused_pin = Some(hit.pin);
                        Ok(MlStepOutcome::Failed(err.problem()))
                    }
                }
            }
        } else {
            drop(lease);
            unused_pin = Some(hit.pin);
            Ok(MlStepOutcome::Canceled)
        }
    };
    drop(redundant_pins);
    if let Some(pin) = unused_pin {
        discard_unused_pin(&editor.library, pin);
    }
    drop_ml_pins_outside_lock(&editor.library, evicted_pins);
    outcome
}

/// `ml_remove_background` のグラフを 1 操作で書き換える処理の本体（成功時は `(created_ids, マスク付きレイヤー ID)` を返す）。
fn apply_remove_bg_graph(
    editor: &Editor,
    st: &mut State,
    mask_hash: Digest,
    verify: &RemoveBgVerify,
) -> Result<(Vec<NodeId>, NodeId), EditorError> {
    st.paint_stream = None;
    let mut next_g = st.session.head().to_graph();
    let parsed = parse_graph(&next_g, st.output)
        .ok_or_else(|| invalid_err("この文書のレイヤー構造を解析できません"))?;
    let mask_slot_id = ensure_fixed_slot_in_graph(&mut next_g, mask_hash)?;
    let refine_id = push_node(
        &mut next_g,
        "mask.refine",
        1,
        vec![PortRef::Input { id: mask_slot_id }],
        identity_refine_params_json()?,
        None,
    )?;

    let (created_ids, target_layer_id) = match verify {
        RemoveBgVerify::Background {
            blank_fmt,
            canvas_w,
            canvas_h,
            ..
        } => {
            let fmt_str = match blank_fmt {
                PixelFormat::Rgba16 => "rgba16",
                _ => "rgba8",
            };
            let blank_id = push_node(
                &mut next_g,
                "image.blank",
                1,
                Vec::new(),
                json!({
                    "width": canvas_w,
                    "height": canvas_h,
                    "format": fmt_str,
                    "color": [0, 0, 0, 0],
                }),
                None,
            )?;
            let bg_blend_id = push_node(
                &mut next_g,
                "layer.blend",
                2,
                vec![
                    PortRef::Node { id: blank_id },
                    parsed.root_chain_entry,
                    PortRef::Node { id: refine_id },
                ],
                default_blend_params_json()?,
                Some(NodeMeta {
                    name: Some("背景".to_string()),
                    locked: false,
                    role: Some(LayerRole::Image),
                }),
            )?;
            splice_after_root_preamble(&mut next_g, &parsed, bg_blend_id)?;
            (vec![bg_blend_id], bg_blend_id)
        }
        RemoveBgVerify::Layer { layer_id, .. } => {
            let blend_node = next_g
                .nodes
                .iter_mut()
                .find(|n| n.id == *layer_id)
                .ok_or_else(|| invalid_err("対象のレイヤーが見つかりません"))?;
            if blend_node.op != "layer.blend" {
                return Err(invalid_err("対象レイヤーへマスクを付けられません"));
            }
            if blend_node.inputs.len() >= 3 {
                blend_node.inputs[2] = PortRef::Node { id: refine_id };
            } else {
                blend_node.inputs.push(PortRef::Node { id: refine_id });
            }
            (vec![refine_id], *layer_id)
        }
    };

    prune_unreachable(&mut next_g, st.output);
    next_g
        .sort_dfs()
        .map_err(|e| EditorError::from_engine("グラフを整列できません", e))?;

    editor
        .runtime
        .preview(|e| commit_doc_checked(e, st, Edit::Replace { graph: next_g }, CommitMode::Step))
        .map_err(|e| EditorError::from_engine("背景を削除できません", e))?;
    Ok((created_ids, target_layer_id))
}

/// Phase 1 の `ml_regenerate_mask` 用検証情報。
#[derive(Debug, Clone)]
struct RegenerateVerify {
    layer_id: NodeId,
    root: SingleMlMaskRoot,
    input_key: [u8; 32],
}

fn verify_regenerate_still_fresh(
    editor: &Editor,
    st: &State,
    snap_rev: Rev,
    snap_head_rev: Rev,
    verify: &RegenerateVerify,
    reject_provisional_and_recipe: bool,
) -> bool {
    if st.session.rev() != snap_rev || st.session.head_rev() != snap_head_rev || st.needs_reopen {
        return false;
    }
    if reject_provisional_and_recipe && (st.session.is_provisional() || editor.recipe.is_some()) {
        return false;
    }
    let head = st.session.head();
    let g = head.to_graph();
    let Some(parsed) = parse_graph(&g, st.output) else {
        return false;
    };
    let Some(layer) = parsed.layer(verify.layer_id) else {
        return false;
    };
    if parsed.is_effectively_locked(verify.layer_id) || layer.selection_transform {
        return false;
    }
    if inspect_single_ml_mask_root(&g, layer) != Some(verify.root) {
        return false;
    }
    let Ok((head_plan, head_shapes)) = compile_head_plan(editor, st, head) else {
        return false;
    };
    let head_inputs = st.fingerprinted_inputs_for(head);
    let plan_in = plan_inputs(&head_plan, &head_inputs);
    let Ok(fps) = editor
        .runtime
        .preview(|e| e.fingerprints(&head_plan, &plan_in))
    else {
        return false;
    };
    let limits = editor.runtime.preview(|e| e.limits().clone());
    let Some((in_port, body_offset, prev_dims)) = layer_ml_input_spec(
        &g,
        &parsed,
        &head_plan,
        &head_shapes,
        &head_inputs,
        &limits,
        layer,
    ) else {
        return false;
    };
    let Some(fp) = fps.port(in_port) else {
        return false;
    };
    compute_ml_input_key(fp, body_offset, prev_dims) == verify.input_key
}

/// 単一 ML ルートを持つレイヤーマスクを同じ `generator` で現入力から再推論し、下流 `mask.paint`・
/// `mask.refine` をすべて保ったままルートの `InputRole::Fixed` スロットのみを 1 操作で差し替える
/// （`edit_ml_regenerate_mask` の本体。docs/editing.md §26.4）。
pub fn ml_regenerate_mask(
    env: &EditorEnv<'_>,
    session: &str,
    layer_id: NodeId,
    vp: &Viewport,
) -> Result<MlStepOutcome, EditorError> {
    ml_regenerate_mask_with_op(env, session, layer_id, vp, None)
}

/// キャンセル相関 ID `op_id` 付きで単一 ML ルートのレイヤーマスクを再生成する（M32b-4）。
pub fn ml_regenerate_mask_with_op(
    env: &EditorEnv<'_>,
    session: &str,
    layer_id: NodeId,
    vp: &Viewport,
    op_id: Option<u64>,
) -> Result<MlStepOutcome, EditorError> {
    let editor = editor_of(env, session)?;
    let (_slot_guard, mon) = match acquire_ml_slot_with_op(&editor, op_id) {
        Ok(ok) => ok,
        Err(problem) => return Ok(MlStepOutcome::Failed(problem)),
    };

    // Phase 1: State ロック内で単一 ML ルート・生成器識別子・現入力描画・スナップショット採取
    let (prepared, generator, sam_points, snap_rev, snap_head_rev, verify) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        if mon.canceled() {
            return Ok(MlStepOutcome::Canceled);
        }
        if st.audio.is_some() {
            return Ok(MlStepOutcome::Failed(
                invalid_err("音声のエディタではマスクを作り直せません").problem(),
            ));
        }
        if st.needs_reopen {
            return Ok(MlStepOutcome::Failed(
                EditorError::Conflict(
                    "バージョンに戻したので、エディタを開き直してください".into(),
                )
                .problem(),
            ));
        }
        if let Err(e) = require_single_image(st) {
            return Ok(MlStepOutcome::Failed(e.problem()));
        }
        let head = st.session.head().clone();
        let g = head.to_graph();
        let Some(parsed) = parse_graph(&g, st.output) else {
            return Ok(MlStepOutcome::Failed(
                invalid_err("この文書のレイヤー構造を解析できません").problem(),
            ));
        };
        let Some(layer) = parsed.layer(layer_id) else {
            return Ok(MlStepOutcome::Failed(
                invalid_err("対象のレイヤーが見つかりません").problem(),
            ));
        };
        if parsed.is_effectively_locked(layer_id) {
            return Ok(MlStepOutcome::Failed(
                invalid_err("ロックされたレイヤーのマスクは作り直せません").problem(),
            ));
        }
        if layer.selection_transform {
            return Ok(MlStepOutcome::Failed(
                invalid_err("選択範囲の変形レイヤーのマスクは作り直せません").problem(),
            ));
        }
        let Some(root) = inspect_single_ml_mask_root(&g, layer) else {
            return Ok(MlStepOutcome::Failed(
                invalid_err("単一の機械学習マスクではないため、マスクを作り直せません").problem(),
            ));
        };
        let (head_plan, head_shapes) = match compile_head_plan(&editor, st, &head) {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let head_inputs = st.fingerprinted_inputs_for(&head);
        let plan_in = plan_inputs(&head_plan, &head_inputs);
        let fps = match editor
            .runtime
            .preview(|e| e.fingerprints(&head_plan, &plan_in))
        {
            Ok(f) => f,
            Err(e) => {
                return Ok(MlStepOutcome::Failed(
                    EditorError::from_engine("構造指紋を計算できません", e).problem(),
                ));
            }
        };
        let limits = editor.runtime.preview(|e| e.limits().clone());
        let Some((in_port, body_offset, prev_dims)) = layer_ml_input_spec(
            &g,
            &parsed,
            &head_plan,
            &head_shapes,
            &head_inputs,
            &limits,
            layer,
        ) else {
            return Ok(MlStepOutcome::Failed(
                invalid_err("対象レイヤーの入力を解決できません").problem(),
            ));
        };
        if matches!(
            layer.kind,
            LayerKind::Adjustment
                | LayerKind::PassThroughGroup
                | LayerKind::Text
                | LayerKind::Shape
        ) && is_enclosing_isolated_group_blank(&parsed, layer_id, in_port)
        {
            return Ok(MlStepOutcome::Failed(
                invalid_err(
                    "親の分離グループが移動・変形されているため、下地画像を参照できずマスクを作り直せません",
                )
                .problem(),
            ));
        }
        let Some(fp) = fps.port(in_port) else {
            return Ok(MlStepOutcome::Failed(
                EditorError::Failed("対象レイヤーの指紋がありません".into()).problem(),
            ));
        };
        let input_key = compute_ml_input_key(fp, body_offset, prev_dims);

        let remembered = st
            .ml_remembered_generators
            .get(&layer_id)
            .or_else(|| st.ml_remembered_hash_generators.get(&root.hash))
            .cloned();
        let resolved_gen = match editor.library.db().read(|c| {
            ml_assets::resolve_generator_by_hash(c, &root.hash.0, &input_key, remembered.as_deref())
        }) {
            Ok(Some((g_str, _))) => g_str,
            Ok(None) => {
                return Ok(MlStepOutcome::Failed(
                    invalid_err("機械学習で生成されたマスクではないため、マスクを作り直せません")
                        .problem(),
                ));
            }
            Err(e) => return Ok(MlStepOutcome::Failed(EditorError::from(e).problem())),
        };
        let Some(generator) = MlGenerator::parse(&resolved_gen)
            .filter(|g| g.is_implemented() && *g != MlGenerator::Lama)
        else {
            return Ok(MlStepOutcome::Failed(
                EditorError::Unavailable(format!(
                    "このバージョンでは生成器 {resolved_gen} のマスクを作り直せません"
                ))
                .problem(),
            ));
        };
        if generator == MlGenerator::BiRefNet && st.session.is_provisional() {
            return Ok(MlStepOutcome::Failed(
                EditorError::Conflict(
                    "確定していないプレビュー中は BiRefNet マスクを作り直せません".into(),
                )
                .problem(),
            ));
        }
        if generator == MlGenerator::Sam2 {
            if editor.recipe.is_some() {
                return Ok(MlStepOutcome::Failed(
                    invalid_err("レシピ見本モードではクリック選択マスクを作り直せません").problem(),
                ));
            }
            if st.session.is_provisional() {
                return Ok(MlStepOutcome::Failed(
                    EditorError::Conflict(
                        "確定していないプレビュー中はクリック選択マスクを作り直せません".into(),
                    )
                    .problem(),
                ));
            }
        }

        let (cw, ch) = match check_ml_dims(prev_dims.0, prev_dims.1, "マスク対象キャンバス")
        {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let Some((tw64, th64, _)) = resolve_port_image_dims_and_fmt(
            &g,
            &head_plan,
            &head_shapes,
            &head_inputs,
            &limits,
            in_port,
        ) else {
            return Ok(MlStepOutcome::Failed(
                invalid_err("対象画像の大きさを解決できません").problem(),
            ));
        };
        let (tw, th) = match check_ml_dims(tw64, th64, "対象画像") {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        if !intersects_canvas(tw, th, cw, ch, body_offset) {
            return Ok(MlStepOutcome::Empty {
                message: empty_message(generator),
            });
        }
        let (img, input_digest) = match render_port_level0(&editor, st, &head, in_port, &mon) {
            Ok(ok) => ok,
            Err(EditorError::Canceled) => return Ok(MlStepOutcome::Canceled),
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let (actual_tw, actual_th) = match check_ml_dims(
            u64::from(img.px.width()),
            u64::from(img.px.height()),
            "対象画像",
        ) {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let cs = resolve_ml_color_space(head.working_color_space(), &img);
        let (params_json, sam_points) = if generator == MlGenerator::Sam2 {
            if body_offset != (IPoint { x: 0, y: 0 }) || actual_tw != cw || actual_th != ch {
                return Ok(MlStepOutcome::Failed(
                    invalid_err(
                        "画像サイズや配置が変わったため、クリック選択の元座標でマスクを作り直せません",
                    )
                    .problem(),
                ));
            }
            let saved_params = match editor.library.db().read(|c| {
                ml_assets::unique_params_json_by_hash(c, &root.hash.0, MlGenerator::Sam2.as_str())
            }) {
                Ok(UniqueParamsLookup::Unique(p)) => p,
                Ok(UniqueParamsLookup::Missing) => {
                    return Ok(MlStepOutcome::Failed(
                        invalid_err(
                            "クリック選択の元座標情報が見つからないため、マスクを作り直せません",
                        )
                        .problem(),
                    ));
                }
                Ok(UniqueParamsLookup::Ambiguous) => {
                    return Ok(MlStepOutcome::Failed(
                        invalid_err(
                            "同じマスク画像に複数のクリック選択条件が紐づいているため、元座標を一意に特定できずマスクを作り直せません",
                        )
                        .problem(),
                    ));
                }
                Err(e) => return Ok(MlStepOutcome::Failed(EditorError::from(e).problem())),
            };
            let parsed_params = match sam2::parse_sam2_params_json(&saved_params) {
                Ok(p) => p,
                Err(e) => return Ok(MlStepOutcome::Failed(invalid_err(e).problem())),
            };
            if parsed_params.width != actual_tw || parsed_params.height != actual_th {
                return Ok(MlStepOutcome::Failed(
                    invalid_err(
                        "画像サイズが変わったため、クリック選択の元座標でマスクを作り直せません",
                    )
                    .problem(),
                ));
            }
            let q_points = match sam2::quantize_sam_points(
                &parsed_params.points,
                actual_tw,
                actual_th,
            ) {
                Ok(pts) => pts,
                Err(_) => {
                    return Ok(MlStepOutcome::Failed(
                            invalid_err(
                                "画像サイズが変わったため、クリック選択の元座標でマスクを作り直せません",
                            )
                            .problem(),
                        ));
                }
            };
            let model_sha256 = manifest::manifest(MlModelId::Sam2).manifest_digest();
            let pj = match sam2::sam2_params_json(&q_points, actual_tw, actual_th, &model_sha256) {
                Ok(p) => p,
                Err(e) => return Ok(MlStepOutcome::Failed(invalid_err(e).problem())),
            };
            (pj, Some(q_points))
        } else {
            (
                canonical_params_json_for(generator, actual_tw, actual_th, cw, ch, body_offset),
                None,
            )
        };
        let outside_actual = !intersects_canvas(actual_tw, actual_th, cw, ch, body_offset);
        (
            PreparedMlInput {
                image: img,
                input_digest,
                input_key,
                params_json,
                color_space: cs,
                target_w: actual_tw,
                target_h: actual_th,
                canvas_w: cw,
                canvas_h: ch,
                body_offset,
                completely_outside: outside_actual,
            },
            generator,
            sam_points,
            st.session.rev(),
            st.session.head_rev(),
            RegenerateVerify {
                layer_id,
                root,
                input_key,
            },
        )
    };

    // Phase 2〜3: State ロックの外でキャッシュ照合・推論・埋込・台帳登録
    let provider = env.engine.ml_mask_provider();
    let arbiter = env.engine.ml_arbiter();
    let reject_prov_and_recipe = generator == MlGenerator::Sam2;
    let pre_check = || {
        let guard = editor.lock_state();
        let Some(st) = guard.as_ref() else {
            return Ok(false);
        };
        Ok(verify_regenerate_still_fresh(
            &editor,
            st,
            snap_rev,
            snap_head_rev,
            &verify,
            reject_prov_and_recipe,
        ))
    };
    let resolved = match if let Some(points) = sam_points {
        resolve_or_generate_sam2_mask(
            &editor,
            env.engine,
            arbiter,
            provider,
            PreparedSam2Input {
                image: Some(prepared.image),
                input_digest: prepared.input_digest,
                input_key: prepared.input_key,
                params_json: prepared.params_json,
                color_space: prepared.color_space,
                target_w: prepared.target_w,
                target_h: prepared.target_h,
                canvas_w: prepared.canvas_w,
                canvas_h: prepared.canvas_h,
                body_offset: prepared.body_offset,
                completely_outside: prepared.completely_outside,
            },
            &points,
            &mon,
            pre_check,
            || Ok(None),
        )
    } else {
        resolve_or_generate_mask(
            &editor, arbiter, provider, generator, prepared, &mon, pre_check,
        )
    } {
        Ok(r) => r,
        Err(EditorError::Canceled) => return Ok(MlStepOutcome::Canceled),
        Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
    };

    let (hit, decoded_val, decoded_stamp, lease) = match resolved {
        ResolvedMask::Ready(ready) => (
            ready.hit,
            ready.decoded_val,
            ready.decoded_stamp,
            ready.lease,
        ),
        ResolvedMask::Empty => {
            return Ok(MlStepOutcome::Empty {
                message: empty_message(generator),
            });
        }
        ResolvedMask::Canceled => return Ok(MlStepOutcome::Canceled),
        ResolvedMask::Superseded => return Ok(MlStepOutcome::Superseded),
    };

    // Phase 4: State ロックを再取得して最終検証 → ルート Fixed スロットのみ 1 操作で差し替え → 描画
    let mut redundant_pins: Vec<BlobPin> = Vec::new();
    let mut unused_pin: Option<BlobPin> = None;
    let mut evicted_pins: Vec<BlobPin> = Vec::new();
    let outcome = {
        let mut guard = editor.lock_state();
        if mon.canceled() {
            drop(lease);
            unused_pin = Some(hit.pin);
            Ok(MlStepOutcome::Canceled)
        } else if let Some(st) = guard.as_mut() {
            if !verify_regenerate_still_fresh(
                &editor,
                st,
                snap_rev,
                snap_head_rev,
                &verify,
                reject_prov_and_recipe,
            ) {
                drop(lease);
                unused_pin = Some(hit.pin);
                Ok(MlStepOutcome::Superseded)
            } else {
                let new_hash = Digest(hit.record.hash);
                if new_hash == verify.root.hash {
                    // 同じマスク PNG へ帰着：`edit_ml_asset_keys` へ現 input_key は登録済みなので
                    // 余分な Undo 履歴を追加せずに鮮度表示だけ最新化して返す。
                    // 異ハッシュ分岐と対称に、未確定の仮プレビュー（paint_stream / provisional）はここで確実に解除する。
                    st.paint_stream = None;
                    let cancel_res = if st.session.cancel_preview().is_some() {
                        editor.runtime.preview(|e| ensure_plan(e, st)).map_err(|e| {
                            EditorError::from_engine("計画を作れません", EngineError::Invalid(e))
                        })
                    } else {
                        Ok(())
                    };
                    match cancel_res {
                        Ok(()) => {
                            drop(lease);
                            if let Some(old) = st.ml_pins.insert(hit.record.hash, hit.pin) {
                                redundant_pins.push(old);
                            }
                            st.had_ml_activity = true;
                            st.ml_remembered_generators
                                .insert(layer_id, generator.as_str().to_string());
                            st.ml_remembered_hash_generators
                                .insert(new_hash, generator.as_str().to_string());
                            st.ml_meta_cache.clear();
                            let ticket = editor.latest.issue(editor.cancel.clone());
                            editor.latest.supersede(ticket.generation());
                            let step_res =
                                finish_ml_graph_step(&editor, env, st, Vec::new(), vp, &ticket);
                            evicted_pins = sync_ml_pins(st);
                            step_res.map(|step_out| MlStepOutcome::Applied(Box::new(step_out)))
                        }
                        Err(err) => {
                            drop(lease);
                            unused_pin = Some(hit.pin);
                            Ok(MlStepOutcome::Failed(err.problem()))
                        }
                    }
                } else {
                    match ensure_mask_in_fixed_pool(
                        &editor,
                        st,
                        new_hash,
                        hit.record.blob_id,
                        decoded_val,
                        &decoded_stamp,
                        lease,
                    ) {
                        Ok((pool_key, inserted_into_pool)) => {
                            let apply_res =
                                apply_regenerate_mask_graph(&editor, st, verify.root, new_hash);
                            match apply_res {
                                Ok(()) => {
                                    if let Some(old) = st.ml_pins.insert(hit.record.hash, hit.pin) {
                                        redundant_pins.push(old);
                                    }
                                    st.had_ml_activity = true;
                                    st.ml_remembered_generators
                                        .insert(layer_id, generator.as_str().to_string());
                                    st.ml_remembered_hash_generators
                                        .insert(new_hash, generator.as_str().to_string());
                                    st.ml_meta_cache.clear();
                                    let ticket = editor.latest.issue(editor.cancel.clone());
                                    editor.latest.supersede(ticket.generation());
                                    let step_res = finish_ml_graph_step(
                                        &editor,
                                        env,
                                        st,
                                        Vec::new(),
                                        vp,
                                        &ticket,
                                    );
                                    evicted_pins = sync_ml_pins(st);
                                    step_res
                                        .map(|step_out| MlStepOutcome::Applied(Box::new(step_out)))
                                }
                                Err(err) => {
                                    rollback_fixed_pool_insert(st, pool_key, inserted_into_pool);
                                    unused_pin = Some(hit.pin);
                                    Ok(MlStepOutcome::Failed(err.problem()))
                                }
                            }
                        }
                        Err(err) => {
                            unused_pin = Some(hit.pin);
                            Ok(MlStepOutcome::Failed(err.problem()))
                        }
                    }
                }
            }
        } else {
            drop(lease);
            unused_pin = Some(hit.pin);
            Ok(MlStepOutcome::Canceled)
        }
    };
    drop(redundant_pins);
    if let Some(pin) = unused_pin {
        discard_unused_pin(&editor.library, pin);
    }
    drop_ml_pins_outside_lock(&editor.library, evicted_pins);
    outcome
}

/// 単一 ML ルートの接続先 `root.consumer` の入力ポートだけを新固定素材スロットへ 1 操作で差し替える。
/// 下流の `mask.paint`・`mask.refine` はノード ID・引数ともそのまま保持する。
fn apply_regenerate_mask_graph(
    editor: &Editor,
    st: &mut State,
    root: SingleMlMaskRoot,
    new_hash: Digest,
) -> Result<(), EditorError> {
    st.paint_stream = None;
    let mut next_g = st.session.head().to_graph();
    let new_slot_id = ensure_fixed_slot_in_graph(&mut next_g, new_hash)?;
    let (consumer_node, consumer_port) = root.consumer;
    let node = next_g
        .nodes
        .iter_mut()
        .find(|n| n.id == consumer_node)
        .ok_or_else(|| invalid_err("マスクの接続先ノードが見つかりません"))?;
    let slot = node
        .inputs
        .get_mut(consumer_port)
        .ok_or_else(|| invalid_err("マスクの接続先ポートが見つかりません"))?;
    *slot = PortRef::Input { id: new_slot_id };
    prune_unreachable(&mut next_g, st.output);
    next_g
        .sort_dfs()
        .map_err(|e| EditorError::from_engine("グラフを整列できません", e))?;
    editor
        .runtime
        .preview(|e| commit_doc_checked(e, st, Edit::Replace { graph: next_g }, CommitMode::Step))
        .map_err(|e| EditorError::from_engine("マスクを作り直せません", e))?;
    Ok(())
}

/// ML グラフ適用後の共通後処理（下書き即時反映・表示描画・選択同期・`StepOutcome` 構築）。
fn finish_ml_graph_step(
    editor: &Editor,
    env: &EditorEnv<'_>,
    st: &mut State,
    created: Vec<NodeId>,
    vp: &Viewport,
    ticket: &kura_engine::monitor::Ticket,
) -> Result<StepOutcome, EditorError> {
    let mut notices = Vec::new();
    editor.sync_save(env, st, &mut notices);
    if !editor.autosave.is_off() {
        editor.schedule_draft_immediate(st);
    }
    #[cfg(test)]
    fire_test_before_finish_render_hook();
    let view = editor.render(st, vp, ticket)?;
    let ivp = vp.image();
    let selection = selection::sync_after_step(editor, st, &ivp);
    Ok(StepOutcome {
        status: Editor::status(st),
        created,
        rejected: None,
        doc: Editor::report_doc(st),
        view,
        notices,
        selection,
    })
}

// ===== M32b-2: Core ML LaMa512 内容に応じた修復（`coreml.lama/1`） =====

/// 任意の 9 画素形式 [`Image`] を、Core ML LaMa512 受け渡し用のストレート `Rgba8`
/// （行詰め `w * h * 4` バイト、`a == 0` は `[0, 0, 0, 0]`）へ変換する。
pub(crate) fn image_to_straight_rgba8(img: &Image) -> Result<Vec<u8>, EditorError> {
    let w = img.px.width();
    let h = img.px.height();
    let total = usize::try_from(u64::from(w) * u64::from(h) * 4)
        .map_err(|_| EditorError::TooLarge("入力画像が大きすぎます".into()))?;
    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| EditorError::TooLarge("入力画像用のメモリを確保できません".into()))?;
    out.resize(total, 0);
    let fmt = img.px.format();
    let palette = img.px.palette().map(|p| p.colors.as_slice());
    let w_usize = w as usize;
    for ty in 0..img.px.tiles_y() {
        for tx in 0..img.px.tiles_x() {
            let rect = img.px.tile_rect(tx, ty);
            let bytes = img.px.tile(tx, ty);
            let tw = rect.w as usize;
            let ox = rect.x as usize;
            let oy = rect.y as usize;
            let mut idx = 0usize;
            for_each_rgba8_key(fmt, palette, bytes, |key| {
                let [r, g, b, a] = key.to_be_bytes();
                let lx = idx % tw;
                let ly = idx / tw;
                idx += 1;
                if a > 0 {
                    let dst = ((oy + ly) * w_usize + (ox + lx)) * 4;
                    out[dst] = r;
                    out[dst + 1] = g;
                    out[dst + 2] = b;
                    out[dst + 3] = a;
                }
                true
            })
            .map_err(|e| EditorError::from_engine("入力画像を RGBA8 へ変換できません", e))?;
        }
    }
    Ok(out)
}

/// 等倍評価済み選択マスク [`PartialValue`] を `(w, h)` 行詰め `Gray8` へラスタライズする。
/// 全画素 0 のときは `Ok(None)` を返す。
fn partial_mask_to_gray8(
    pv: &PartialValue,
    w: u32,
    h: u32,
) -> Result<Option<Vec<u8>>, EditorError> {
    let total = usize::try_from(u64::from(w) * u64::from(h))
        .map_err(|_| EditorError::TooLarge("選択マスクが大きすぎます".into()))?;
    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| EditorError::TooLarge("選択マスク用のメモリを確保できません".into()))?;
    out.resize(total, 0);

    let (Some(rect), Some(valid)) = (pv.frame_rect(0), pv.valid(0)) else {
        return Ok(None);
    };
    let is_g16 = pv.format() == Some(PixelFormat::Gray16);
    let w_usize = w as usize;
    let mut non_zero = 0u64;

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
            for ly in 0..th {
                let dst_y = oy.saturating_add(ly);
                if dst_y >= h {
                    break;
                }
                let dst_row = (dst_y as usize) * w_usize;
                for lx in 0..tw {
                    let dst_x = ox.saturating_add(lx);
                    if dst_x >= w {
                        break;
                    }
                    let v = if is_g16 {
                        let off = ((ly as usize) * (tw as usize) + (lx as usize)) * 2;
                        if off + 1 >= bytes.len() {
                            break;
                        }
                        down16(u32::from(u16::from_le_bytes([bytes[off], bytes[off + 1]]))) as u8
                    } else {
                        let off = (ly as usize) * (tw as usize) + (lx as usize);
                        if off >= bytes.len() {
                            break;
                        }
                        bytes[off]
                    };
                    if v > 0 {
                        out[dst_row + (dst_x as usize)] = v;
                        non_zero += 1;
                    }
                }
            }
        }
    }
    if non_zero == 0 {
        Ok(None)
    } else {
        Ok(Some(out))
    }
}

/// 既存パッチ画像（ストレート `Rgba8` 等）のアルファチャンネルを `offset` 位置で
/// `(canvas_w, canvas_h)` の `Gray8` マスクへ再構成する（`ml_regenerate_patch` 用）。
fn patch_alpha_to_canvas_mask(
    patch: &Image,
    offset: IPoint,
    canvas_w: u32,
    canvas_h: u32,
) -> Result<Option<Vec<u8>>, EditorError> {
    let total = usize::try_from(u64::from(canvas_w) * u64::from(canvas_h))
        .map_err(|_| EditorError::TooLarge("修復マスクが大きすぎます".into()))?;
    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| EditorError::TooLarge("修復マスク用のメモリを確保できません".into()))?;
    out.resize(total, 0);

    let fmt = patch.px.format();
    let palette = patch.px.palette().map(|p| p.colors.as_slice());
    let cw_i = i64::from(canvas_w);
    let ch_i = i64::from(canvas_h);
    let cw_u = canvas_w as usize;
    let mut non_zero = 0u64;

    for ty in 0..patch.px.tiles_y() {
        for tx in 0..patch.px.tiles_x() {
            let rect = patch.px.tile_rect(tx, ty);
            let bytes = patch.px.tile(tx, ty);
            let tw = rect.w as usize;
            let mut idx = 0usize;
            for_each_rgba8_key(fmt, palette, bytes, |key| {
                let [_, _, _, a] = key.to_be_bytes();
                let lx = (idx % tw) as i64;
                let ly = (idx / tw) as i64;
                idx += 1;
                if a > 0 {
                    let gx = offset.x.saturating_add(rect.x).saturating_add(lx);
                    let gy = offset.y.saturating_add(rect.y).saturating_add(ly);
                    if gx >= 0 && gx < cw_i && gy >= 0 && gy < ch_i {
                        out[(gy as usize) * cw_u + (gx as usize)] = a;
                        non_zero += 1;
                    }
                }
                true
            })
            .map_err(|e| EditorError::from_engine("修復パッチのマスクを復元できません", e))?;
        }
    }
    if non_zero == 0 {
        Ok(None)
    } else {
        Ok(Some(out))
    }
}

struct PatchCacheKey {
    input_digest: [u8; 32],
    lookup_input_key: [u8; 32],
    store_input_key: [u8; 32],
    bbox: [u32; 4],
    params_json: String,
    color_space: MlColorSpace,
    width: u32,
    height: u32,
}

enum PatchMaskSource {
    Selection(PartialValue),
    ExistingPatch(Arc<Image>, IPoint),
}

struct ResolvedPatchReady {
    hit: MlAssetHit,
    bbox: [u32; 4],
    decoded_val: Value,
    decoded_stamp: kura_engine::codec::DecodeStamp,
    lease: Lease,
}

enum ResolvedPatch {
    Ready(Box<ResolvedPatchReady>),
    Empty,
    Canceled,
    Superseded,
}

fn raster_byte_len(img: &Image) -> u64 {
    u64::from(img.px.width())
        .saturating_mul(u64::from(img.px.height()))
        .saturating_mul(img.px.format().bytes_per_pixel() as u64)
}

fn decode_patch_png(
    editor: &Editor,
    png_bytes: &[u8],
    mon: &dyn Monitor,
) -> Result<(Value, kura_engine::codec::DecodeStamp), EditorError> {
    let limits = editor.runtime.preview(|e| e.limits().clone());
    editor
        .runtime
        .preview(|_| {
            editor.codecs.decode(
                &mut Cursor::new(png_bytes),
                "png",
                &DecodeOptions::default(),
                &limits,
                mon,
            )
        })
        .map_err(|e| EditorError::from_engine("修復パッチ PNG を読み込めません", e))
}

fn finalize_cached_patch_hit(
    editor: &Editor,
    hit: MlAssetHit,
    bbox: [u32; 4],
    mon: &CombinedCancel,
) -> Result<ResolvedPatch, EditorError> {
    if mon.canceled() {
        discard_unused_pin(&editor.library, hit.pin);
        return Ok(ResolvedPatch::Canceled);
    }
    let path = editor
        .library
        .layout()
        .content_path(&hit.record.hash, &hit.record.ext);
    let png_len = match std::fs::metadata(&path) {
        Ok(m) => m.len(),
        Err(err) => {
            discard_unused_pin(&editor.library, hit.pin);
            return Err(EditorError::Failed(format!(
                "キャッシュ済み修復パッチの情報を読めません: {err}"
            )));
        }
    };
    let patch_bytes = u64::from(bbox[2])
        .saturating_mul(u64::from(bbox[3]))
        .saturating_mul(4);
    let hit_budget = patch_bytes.saturating_add(png_len);
    let lease = match acquire_ml_budget(editor, hit_budget) {
        Ok(l) => l,
        Err(err) => {
            discard_unused_pin(&editor.library, hit.pin);
            return Err(err);
        }
    };
    let png_bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(err) => {
            drop(lease);
            discard_unused_pin(&editor.library, hit.pin);
            return Err(EditorError::Failed(format!(
                "キャッシュ済み修復パッチを読み込めません: {err}"
            )));
        }
    };
    let (decoded_val, decoded_stamp) = match decode_patch_png(editor, &png_bytes, mon) {
        Ok(pair) => pair,
        Err(err) => {
            drop(lease);
            discard_unused_pin(&editor.library, hit.pin);
            if matches!(err, EditorError::Canceled) || mon.canceled() {
                return Ok(ResolvedPatch::Canceled);
            }
            return Err(err);
        }
    };
    Ok(ResolvedPatch::Ready(Box::new(ResolvedPatchReady {
        hit,
        bbox,
        decoded_val,
        decoded_stamp,
        lease,
    })))
}

/// Phase 2〜3（`State` ロック非保持下）共通：正規キャッシュ照合（ヒット時は `Arbiter`・モデル確認スキップ）
/// → ミス時は `MemoryBudget` を一切保持せず `MlArbiter` を取得し、その直後に単一ピークリース
/// （`base_img` 実バイト + `canvas_pixels * 5` + `patch_bytes`）を確保して `generate_patch` を実行する。
#[allow(clippy::too_many_arguments)]
fn resolve_patch_miss<F>(
    editor: &Editor,
    arbiter: &MlArbiter,
    provider: Option<Arc<dyn MlMaskProvider>>,
    key: PatchCacheKey,
    base_img: Arc<Image>,
    mask_src: PatchMaskSource,
    mon: &CombinedCancel,
    pre_register_check: F,
) -> Result<ResolvedPatch, EditorError>
where
    F: Fn() -> Result<bool, EditorError>,
{
    if mon.canceled() {
        return Ok(ResolvedPatch::Canceled);
    }
    if !pre_register_check()? {
        return Ok(ResolvedPatch::Superseded);
    }

    // 1. キャッシュ照合（ヒット時は元画像・マスクを即解放してから予算取得・復号し、Arbiter もスキップ）
    if let Some(hit) = ml_assets::lookup_cached_verified_format(
        &editor.library,
        &key.input_digest,
        MlGenerator::Lama.as_str(),
        &key.params_json,
        &key.lookup_input_key,
        Some((key.bbox[2], key.bbox[3])),
        MlAssetFormat::Rgba8,
    )? {
        drop(base_img);
        drop(mask_src);
        return finalize_cached_patch_hit(editor, hit, key.bbox, mon);
    }

    // 2. キャッシュミス：統一ロック順（MlArbiter → MemoryBudget）。この時点でリース保持なし！
    let Some(provider) = provider.filter(|p| p.supports(MlGenerator::Lama)) else {
        return Err(EditorError::Unavailable(
            "この環境では内容に応じた修復（LaMa512）を利用できません".into(),
        ));
    };
    let ml_slot = match arbiter.acquire(MlPriority::Interactive, mon) {
        Ok(guard) => guard,
        Err(MlWorkerError::Canceled) => return Ok(ResolvedPatch::Canceled),
        Err(err) => return Err(worker_err_to_editor(err)),
    };
    if mon.canceled() {
        return Ok(ResolvedPatch::Canceled);
    }
    if !pre_register_check()? {
        return Ok(ResolvedPatch::Superseded);
    }

    let canvas_pixels = u64::from(key.width).saturating_mul(u64::from(key.height));
    let patch_bytes = u64::from(key.bbox[2])
        .saturating_mul(u64::from(key.bbox[3]))
        .saturating_mul(4);
    let base_bytes = raster_byte_len(&base_img);
    let peak_bytes = base_bytes
        .saturating_add(canvas_pixels.saturating_mul(5))
        .saturating_add(patch_bytes);
    let lease = acquire_ml_budget(editor, peak_bytes)?;

    if mon.canceled() {
        return Ok(ResolvedPatch::Canceled);
    }
    let mask_opt = match mask_src {
        PatchMaskSource::Selection(pv) => partial_mask_to_gray8(&pv, key.width, key.height)?,
        PatchMaskSource::ExistingPatch(old_img, old_off) => {
            patch_alpha_to_canvas_mask(&old_img, old_off, key.width, key.height)?
        }
    };
    let Some(mask_gray8) = mask_opt else {
        return Ok(ResolvedPatch::Empty);
    };
    if mon.canceled() {
        return Ok(ResolvedPatch::Canceled);
    }
    let rgba_straight = image_to_straight_rgba8(&base_img)?;
    drop(base_img);
    if mon.canceled() {
        return Ok(ResolvedPatch::Canceled);
    }

    let req = MlPatchRequest {
        generator: MlGenerator::Lama,
        color_space: key.color_space,
        width: key.width,
        height: key.height,
        rgba_straight,
        mask_gray8,
        staging_dir: editor.library.layout().staging_dir(),
    };
    let generated_res = provider.generate_patch(req, mon);
    // 推論完了直後に Arbiter 枠を解放
    drop(ml_slot);
    let generated = match generated_res {
        Ok(MlPatchOutcome::Generated(g)) => g,
        Ok(MlPatchOutcome::Empty) => return Ok(ResolvedPatch::Empty),
        Err(MlWorkerError::Canceled) => return Ok(ResolvedPatch::Canceled),
        Err(err) => {
            if mon.canceled() {
                return Ok(ResolvedPatch::Canceled);
            }
            return Err(worker_err_to_editor(err));
        }
    };
    if generated.bbox != key.bbox {
        return Err(EditorError::Failed(format!(
            "修復パッチ矩形 {:?} が期待矩形 {:?} と一致しません",
            generated.bbox, key.bbox
        )));
    }
    if mon.canceled() {
        return Ok(ResolvedPatch::Canceled);
    }
    if !pre_register_check()? {
        return Ok(ResolvedPatch::Superseded);
    }

    let (decoded_val, decoded_stamp) = match decode_patch_png(editor, &generated.png_bytes, mon) {
        Ok(pair) => pair,
        Err(err) if matches!(err, EditorError::Canceled) || mon.canceled() => {
            return Ok(ResolvedPatch::Canceled);
        }
        Err(err) => return Err(err),
    };
    if mon.canceled() {
        return Ok(ResolvedPatch::Canceled);
    }
    if !pre_register_check()? {
        return Ok(ResolvedPatch::Superseded);
    }

    let hit = ml_assets::register_png_with_dims(
        &editor.library,
        &generated.png_bytes,
        &NewMlAsset {
            generator: MlGenerator::Lama.as_str(),
            params_json: &key.params_json,
            input_digest: key.input_digest,
            input_key: key.store_input_key,
            os_version: &generated.os_version,
            compute_device: &generated.compute_device,
        },
        Some((key.bbox[2], key.bbox[3])),
    )?;

    #[cfg(test)]
    fire_test_after_register_png_hook();

    Ok(ResolvedPatch::Ready(Box::new(ResolvedPatchReady {
        hit,
        bbox: key.bbox,
        decoded_val,
        decoded_stamp,
        lease,
    })))
}

/// 現在の選択範囲を `coreml.lama/1` で内容に応じて修復し、`layer.blend` 修復パッチレイヤーを
/// 1 操作（Undo 1 操作でレイヤー除去＋選択範囲復元）で追加する（`edit_ml_inpaint` の本体。M32b-2）。
pub fn ml_inpaint(
    env: &EditorEnv<'_>,
    session: &str,
    vp: &Viewport,
) -> Result<MlStepOutcome, EditorError> {
    ml_inpaint_with_op(env, session, vp, None)
}

/// 操作 ID 紐付け付き [`ml_inpaint`]（M32b-2）。
pub fn ml_inpaint_with_op(
    env: &EditorEnv<'_>,
    session: &str,
    vp: &Viewport,
    op_id: Option<u64>,
) -> Result<MlStepOutcome, EditorError> {
    let editor = editor_of(env, session)?;
    let (_slot_guard, mon) = match acquire_ml_slot_with_op(&editor, op_id) {
        Ok(ok) => ok,
        Err(problem) => return Ok(MlStepOutcome::Failed(problem)),
    };

    // Phase 1: 短時間だけ State ロックを取り、仮状態・寸法確定・予算付きマスク計量（bbox/digest）とベース描画を取得
    let (
        patch_key,
        base_img,
        eval_value,
        saved_expr,
        snap_rev,
        snap_head_rev,
        snap_sel_seq,
        snap_full,
    ) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        if mon.canceled() {
            return Ok(MlStepOutcome::Canceled);
        }
        if st.audio.is_some() {
            return Ok(MlStepOutcome::Failed(
                invalid_err("音声のエディタでは内容に応じた修復を使えません").problem(),
            ));
        }
        if st.needs_reopen {
            return Ok(MlStepOutcome::Failed(
                EditorError::Conflict(
                    "バージョンに戻したので、エディタを開き直してください".into(),
                )
                .problem(),
            ));
        }
        if editor.recipe.is_some() {
            return Ok(MlStepOutcome::Failed(
                invalid_err("レシピ見本モードでは内容に応じた修復を実行できません").problem(),
            ));
        }
        if st.session.is_provisional() {
            return Ok(MlStepOutcome::Failed(
                EditorError::Conflict(
                    "確定していないプレビュー中は内容に応じた修復を実行できません".into(),
                )
                .problem(),
            ));
        }
        let head = st.session.head().clone();
        let out_port = match head.outputs().iter().find(|o| o.id == st.output) {
            Some(o) => o.from,
            None => {
                return Ok(MlStepOutcome::Failed(
                    EditorError::Failed("文書に出力がありません".into()).problem(),
                ));
            }
        };
        let (full, pre_rendered) = match image_size_status(st) {
            ImageSizeStatus::NotSingleImage => match require_single_image(st) {
                Ok((sz, _)) => (sz, None),
                Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
            },
            ImageSizeStatus::Exact(sz) => (sz, None),
            ImageSizeStatus::UnresolvedAtMost(_) => {
                let (img, digest) = match render_port_level0(&editor, st, &head, out_port, &mon) {
                    Ok(ok) => ok,
                    Err(EditorError::Canceled) => return Ok(MlStepOutcome::Canceled),
                    Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
                };
                let actual = (u64::from(img.px.width()), u64::from(img.px.height()));
                st.remember_resolved_size(st.session.rev(), actual);
                (actual, Some((img, digest)))
            }
        };
        let (w32, h32) = match check_ml_dims(full.0, full.1, "キャンバス画像") {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let Some(expr) = st.selection.effective_expr().cloned() else {
            return Ok(MlStepOutcome::Failed(
                invalid_err("修復したい範囲を選択してから実行してください").problem(),
            ));
        };
        let eval = match evaluate_selection_expr(&editor, st, &expr, full, 0, &mon) {
            Ok(ok) => ok,
            Err(EditorError::Canceled) => return Ok(MlStepOutcome::Canceled),
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let mask_bytes = u64::from(w32).saturating_mul(u64::from(h32));
        let p1_lease = match acquire_ml_budget_locked(&editor, st, mask_bytes) {
            Ok(l) => l,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let Some(mask_gray8) = (match partial_mask_to_gray8(&eval.value, w32, h32) {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        }) else {
            return Ok(MlStepOutcome::Empty {
                message: empty_message(MlGenerator::Lama),
            });
        };
        let Some(bbox) = inpaint::compute_inpaint_bbox(&mask_gray8, w32, h32) else {
            return Ok(MlStepOutcome::Empty {
                message: empty_message(MlGenerator::Lama),
            });
        };
        let mask_digest = *blake3::hash(&mask_gray8).as_bytes();
        // Phase 1 の一時マスクとリースは MlArbiter 待機前・ベース描画前に確実に解放する
        drop(mask_gray8);
        drop(p1_lease);

        let (head_plan, _) = match compile_head_plan(&editor, st, &head) {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let head_inputs = st.fingerprinted_inputs_for(&head);
        let plan_in = plan_inputs(&head_plan, &head_inputs);
        let fps = match editor
            .runtime
            .preview(|e| e.fingerprints(&head_plan, &plan_in))
        {
            Ok(f) => f,
            Err(e) => {
                return Ok(MlStepOutcome::Failed(
                    EditorError::from_engine("出力指紋を計算できません", e).problem(),
                ));
            }
        };
        let Some(out_fp) = fps.port(out_port) else {
            return Ok(MlStepOutcome::Failed(
                EditorError::Failed("出力ポートの指紋がありません".into()).problem(),
            ));
        };
        let (img, input_digest) = match pre_rendered {
            Some(pair) => pair,
            None => match render_port_level0(&editor, st, &head, out_port, &mon) {
                Ok(ok) => ok,
                Err(EditorError::Canceled) => return Ok(MlStepOutcome::Canceled),
                Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
            },
        };
        if img.px.width() != w32 || img.px.height() != h32 {
            return Ok(MlStepOutcome::Failed(
                invalid_err("選択範囲と画像の寸法が一致しないため修復を実行できません").problem(),
            ));
        }
        let cs = resolve_ml_color_space(head.working_color_space(), &img);
        let patch_offset = IPoint {
            x: i64::from(bbox[0]),
            y: i64::from(bbox[1]),
        };
        let input_key = compute_ml_input_key(out_fp, patch_offset, full);
        let model_sha256 = manifest::manifest(MlModelId::Lama).manifest_digest();
        let params_json = inpaint::inpaint_params_json(bbox, &mask_digest, &model_sha256);
        (
            PatchCacheKey {
                input_digest,
                lookup_input_key: input_key,
                store_input_key: input_key,
                bbox,
                params_json,
                color_space: cs,
                width: w32,
                height: h32,
            },
            img,
            eval.value,
            expr,
            st.session.rev(),
            st.session.head_rev(),
            st.selection.change_seq(),
            full,
        )
    };

    let check_inpaint_fresh = |st: &State| -> bool {
        if st.session.rev() != snap_rev
            || st.session.head_rev() != snap_head_rev
            || st.selection.change_seq() != snap_sel_seq
            || st.needs_reopen
            || st.session.is_provisional()
        {
            return false;
        }
        matches!(require_single_image(st), Ok((full, _)) if full == snap_full)
    };

    // Phase 2〜3: State ロックの外でキャッシュ照合・Arbiter 取得・推論・復号・台帳登録
    let provider = env.engine.ml_mask_provider();
    let arbiter = env.engine.ml_arbiter();
    let resolved = match resolve_patch_miss(
        &editor,
        arbiter,
        provider,
        patch_key,
        base_img,
        PatchMaskSource::Selection(eval_value),
        &mon,
        || {
            let guard = editor.lock_state();
            let Some(st) = guard.as_ref() else {
                return Ok(false);
            };
            Ok(check_inpaint_fresh(st))
        },
    ) {
        Ok(r) => r,
        Err(EditorError::Canceled) => return Ok(MlStepOutcome::Canceled),
        Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
    };

    let (hit, bbox, decoded_val, decoded_stamp, lease) = match resolved {
        ResolvedPatch::Ready(r) => (r.hit, r.bbox, r.decoded_val, r.decoded_stamp, r.lease),
        ResolvedPatch::Empty => {
            return Ok(MlStepOutcome::Empty {
                message: empty_message(MlGenerator::Lama),
            });
        }
        ResolvedPatch::Canceled => return Ok(MlStepOutcome::Canceled),
        ResolvedPatch::Superseded => return Ok(MlStepOutcome::Superseded),
    };

    // Phase 4: State ロック再取得 → 1 操作で「修復」レイヤー追加＋選択解除 → 描画
    let mut redundant_pins: Vec<BlobPin> = Vec::new();
    let mut unused_pin: Option<BlobPin> = None;
    let mut evicted_pins: Vec<BlobPin> = Vec::new();
    let outcome = {
        let mut guard = editor.lock_state();
        if mon.canceled() {
            drop(lease);
            unused_pin = Some(hit.pin);
            Ok(MlStepOutcome::Canceled)
        } else if let Some(st) = guard.as_mut() {
            if !check_inpaint_fresh(st) {
                drop(lease);
                unused_pin = Some(hit.pin);
                Ok(MlStepOutcome::Superseded)
            } else {
                let hash = Digest(hit.record.hash);
                match ensure_mask_in_fixed_pool(
                    &editor,
                    st,
                    hash,
                    hit.record.blob_id,
                    decoded_val,
                    &decoded_stamp,
                    lease,
                ) {
                    Ok((pool_key, inserted_into_pool)) => {
                        match apply_inpaint_graph(&editor, st, hash, bbox) {
                            Ok((committed, blend_id)) => {
                                selection::finish_selection_apply(
                                    &editor,
                                    st,
                                    snap_head_rev,
                                    committed,
                                    saved_expr,
                                    snap_full,
                                );
                                st.remember_resolved_size(st.session.rev(), snap_full);
                                if let Some(old) = st.ml_pins.insert(hit.record.hash, hit.pin) {
                                    redundant_pins.push(old);
                                }
                                st.had_ml_activity = true;
                                st.ml_remembered_generators
                                    .insert(blend_id, MlGenerator::Lama.as_str().to_string());
                                st.ml_remembered_hash_generators
                                    .insert(hash, MlGenerator::Lama.as_str().to_string());
                                st.ml_meta_cache.clear();
                                let ticket = editor.latest.issue(editor.cancel.clone());
                                editor.latest.supersede(ticket.generation());
                                let step_res = finish_ml_graph_step(
                                    &editor,
                                    env,
                                    st,
                                    vec![blend_id],
                                    vp,
                                    &ticket,
                                );
                                evicted_pins = sync_ml_pins(st);
                                step_res.map(|step_out| MlStepOutcome::Applied(Box::new(step_out)))
                            }
                            Err(err) => {
                                rollback_fixed_pool_insert(st, pool_key, inserted_into_pool);
                                unused_pin = Some(hit.pin);
                                Ok(MlStepOutcome::Failed(err.problem()))
                            }
                        }
                    }
                    Err(err) => {
                        unused_pin = Some(hit.pin);
                        Ok(MlStepOutcome::Failed(err.problem()))
                    }
                }
            }
        } else {
            drop(lease);
            unused_pin = Some(hit.pin);
            Ok(MlStepOutcome::Canceled)
        }
    };
    drop(redundant_pins);
    if let Some(pin) = unused_pin {
        discard_unused_pin(&editor.library, pin);
    }
    drop_ml_pins_outside_lock(&editor.library, evicted_pins);
    outcome
}

fn apply_inpaint_graph(
    editor: &Editor,
    st: &mut State,
    patch_hash: Digest,
    bbox: [u32; 4],
) -> Result<(Committed, NodeId), EditorError> {
    st.paint_stream = None;
    let mut next_g = st.session.head().to_graph();
    let prev_head = next_g
        .outputs
        .iter()
        .find(|o| o.id == st.output)
        .map(|o| o.from)
        .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?;
    let patch_slot_id = ensure_fixed_slot_in_graph(&mut next_g, patch_hash)?;
    let blend_params = serde_json::to_value(BlendParams {
        mode: LayerBlendMode::Normal,
        composite: LayerComposite::Over,
        opacity: 1.0,
        offset: IPoint {
            x: i64::from(bbox[0]),
            y: i64::from(bbox[1]),
        },
    })
    .map_err(|e| EditorError::Failed(format!("layer.blend の引数を直列化できません: {e}")))?;
    let blend_id = push_node(
        &mut next_g,
        "layer.blend",
        2,
        vec![prev_head, PortRef::Input { id: patch_slot_id }],
        blend_params,
        Some(NodeMeta {
            name: Some("修復".to_string()),
            locked: false,
            role: Some(LayerRole::Pixel),
        }),
    )?;
    if let Some(out) = next_g.outputs.iter_mut().find(|o| o.id == st.output) {
        out.from = PortRef::Node { id: blend_id };
    }
    prune_unreachable(&mut next_g, st.output);
    next_g
        .sort_dfs()
        .map_err(|e| EditorError::from_engine("グラフを整列できません", e))?;
    // 統合タイムラインは直後の `finish_selection_apply` が `TimelineEntry::Apply` 1 件だけを記録する
    let committed = editor
        .runtime
        .preview(|e| commit_checked(e, st, Edit::Replace { graph: next_g }, CommitMode::Step))
        .map_err(|e| EditorError::from_engine("修復レイヤーを追加できません", e))?;
    Ok((committed, blend_id))
}

#[derive(Debug, Clone)]
struct RegeneratePatchVerify {
    layer_id: NodeId,
    origin: MlPatchOrigin,
    old_offset: IPoint,
    old_dims: (u32, u32),
    input_key: [u8; 32],
}

fn verify_regenerate_patch_still_fresh(
    editor: &Editor,
    st: &State,
    snap_rev: Rev,
    snap_head_rev: Rev,
    verify: &RegeneratePatchVerify,
) -> bool {
    if st.session.rev() != snap_rev
        || st.session.head_rev() != snap_head_rev
        || st.needs_reopen
        || st.session.is_provisional()
    {
        return false;
    }
    let head = st.session.head();
    let g = head.to_graph();
    let Some(parsed) = parse_graph(&g, st.output) else {
        return false;
    };
    let Some(layer) = parsed.layer(verify.layer_id) else {
        return false;
    };
    if parsed.is_effectively_locked(verify.layer_id)
        || layer.offset != verify.old_offset
        || inspect_ml_patch_origin(&g, layer) != Some(verify.origin)
    {
        return false;
    }
    let Ok((head_plan, head_shapes)) = compile_head_plan(editor, st, head) else {
        return false;
    };
    let head_inputs = st.fingerprinted_inputs_for(head);
    let plan_in = plan_inputs(&head_plan, &head_inputs);
    let Ok(fps) = editor
        .runtime
        .preview(|e| e.fingerprints(&head_plan, &plan_in))
    else {
        return false;
    };
    let limits = editor.runtime.preview(|e| e.limits().clone());
    let Ok((base_port, patch_offset, (pw, ph))) = resolve_patch_base_spec(
        &g,
        &parsed,
        &head_plan,
        &head_shapes,
        &head_inputs,
        &limits,
        layer,
        st.resolved_size(st.session.rev()),
    ) else {
        return false;
    };
    if patch_offset != verify.old_offset {
        return false;
    }
    let Some(base_fp) = fps.port(base_port) else {
        return false;
    };
    compute_ml_input_key(base_fp, patch_offset, (pw, ph)) == verify.input_key
}

/// `coreml.lama/1` 修復パッチレイヤーを現在のベース画像に対して再推論し、
/// パッチのアルファチャンネルから復元したマスクを使って `inputs[1]` と `offset` のみを
/// 1 操作で差し替える（`edit_ml_regenerate_patch` の本体。M32b-2）。
pub fn ml_regenerate_patch(
    env: &EditorEnv<'_>,
    session: &str,
    layer_id: NodeId,
    vp: &Viewport,
) -> Result<MlStepOutcome, EditorError> {
    ml_regenerate_patch_with_op(env, session, layer_id, vp, None)
}

/// 操作 ID 紐付け付き [`ml_regenerate_patch`]（M32b-2）。
pub fn ml_regenerate_patch_with_op(
    env: &EditorEnv<'_>,
    session: &str,
    layer_id: NodeId,
    vp: &Viewport,
    op_id: Option<u64>,
) -> Result<MlStepOutcome, EditorError> {
    let editor = editor_of(env, session)?;
    let (_slot_guard, mon) = match acquire_ml_slot_with_op(&editor, op_id) {
        Ok(ok) => ok,
        Err(problem) => return Ok(MlStepOutcome::Failed(problem)),
    };

    // Phase 1: 対象パッチレイヤー検証・予算付きマスク計量（bbox/digest）・ベース画像描画
    let (patch_key, base_img, old_patch_img, snap_rev, snap_head_rev, verify) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        if mon.canceled() {
            return Ok(MlStepOutcome::Canceled);
        }
        if st.audio.is_some() {
            return Ok(MlStepOutcome::Failed(
                invalid_err("音声のエディタでは修復を作り直せません").problem(),
            ));
        }
        if st.needs_reopen {
            return Ok(MlStepOutcome::Failed(
                EditorError::Conflict(
                    "バージョンに戻したので、エディタを開き直してください".into(),
                )
                .problem(),
            ));
        }
        if editor.recipe.is_some() {
            return Ok(MlStepOutcome::Failed(
                invalid_err("レシピ見本モードでは内容に応じた修復を実行できません").problem(),
            ));
        }
        if st.session.is_provisional() {
            return Ok(MlStepOutcome::Failed(
                EditorError::Conflict("確定していないプレビュー中は修復を作り直せません".into())
                    .problem(),
            ));
        }
        if let Err(e) = require_single_image(st) {
            return Ok(MlStepOutcome::Failed(e.problem()));
        }
        let head = st.session.head().clone();
        let g = head.to_graph();
        let Some(parsed) = parse_graph(&g, st.output) else {
            return Ok(MlStepOutcome::Failed(
                invalid_err("この文書のレイヤー構造を解析できません").problem(),
            ));
        };
        let Some(layer) = parsed.layer(layer_id) else {
            return Ok(MlStepOutcome::Failed(
                invalid_err("対象の修復レイヤーが見つかりません").problem(),
            ));
        };
        if parsed.is_effectively_locked(layer_id) {
            return Ok(MlStepOutcome::Failed(
                invalid_err("ロックされた修復レイヤーは作り直せません").problem(),
            ));
        }
        let Some(origin) = inspect_ml_patch_origin(&g, layer) else {
            return Ok(MlStepOutcome::Failed(
                invalid_err("内容に応じた修復レイヤーではないため作り直せません").problem(),
            ));
        };
        let (head_plan, head_shapes) = match compile_head_plan(&editor, st, &head) {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let head_inputs = st.fingerprinted_inputs_for(&head);
        let plan_in = plan_inputs(&head_plan, &head_inputs);
        let fps = match editor
            .runtime
            .preview(|e| e.fingerprints(&head_plan, &plan_in))
        {
            Ok(f) => f,
            Err(e) => {
                return Ok(MlStepOutcome::Failed(
                    EditorError::from_engine("構造指紋を計算できません", e).problem(),
                ));
            }
        };
        let limits = editor.runtime.preview(|e| e.limits().clone());
        let (base_port, old_offset, (bw64, bh64), pre_rendered) = match resolve_patch_base_spec(
            &g,
            &parsed,
            &head_plan,
            &head_shapes,
            &head_inputs,
            &limits,
            layer,
            st.resolved_size(st.session.rev()),
        ) {
            Ok((bp, off, dims)) => (bp, off, dims, None),
            Err(PatchBaseError::UnsupportedStructure) => {
                return Ok(MlStepOutcome::Failed(
                    invalid_err("選択範囲の変形・クリッピング・独立レイヤーは作り直せません")
                        .problem(),
                ));
            }
            Err(PatchBaseError::BlankEnclosingGroup) => {
                return Ok(MlStepOutcome::Failed(
                    invalid_err("移動・変形された分離グループ内の修復レイヤーは作り直せません")
                        .problem(),
                ));
            }
            Err(PatchBaseError::UnresolvedDims) => {
                let effective_prev = resolve_effective_ml_prev(&parsed, layer);
                let (img, digest) =
                    match render_port_level0(&editor, st, &head, effective_prev, &mon) {
                        Ok(ok) => ok,
                        Err(EditorError::Canceled) => return Ok(MlStepOutcome::Canceled),
                        Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
                    };
                let dims = (u64::from(img.px.width()), u64::from(img.px.height()));
                st.remember_resolved_size(st.session.rev(), dims);
                (effective_prev, layer.offset, dims, Some((img, digest)))
            }
        };
        let (bw, bh) = match check_ml_dims(bw64, bh64, "ベース画像") {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let Some(base_fp) = fps.port(base_port) else {
            return Ok(MlStepOutcome::Failed(
                EditorError::Failed("ベースポートの指紋がありません".into()).problem(),
            ));
        };
        let lookup_input_key = compute_ml_input_key(base_fp, old_offset, (bw64, bh64));
        let resolved_gen = match editor.library.db().read(|c| {
            ml_assets::resolve_generator_by_hash(
                c,
                &origin.hash.0,
                &lookup_input_key,
                Some(MlGenerator::Lama.as_str()),
            )
        }) {
            Ok(Some((g_str, _))) => g_str,
            Ok(None) => {
                return Ok(MlStepOutcome::Failed(
                    invalid_err("内容に応じた修復レイヤーではないため作り直せません").problem(),
                ));
            }
            Err(e) => return Ok(MlStepOutcome::Failed(EditorError::from(e).problem())),
        };
        if resolved_gen != MlGenerator::Lama.as_str() {
            return Ok(MlStepOutcome::Failed(
                invalid_err("内容に応じた修復レイヤーではないため作り直せません").problem(),
            ));
        }

        let default_opt = match anchors::options_digest(&DecodeOptions::default()) {
            Ok(d) => d,
            Err(e) => return Ok(MlStepOutcome::Failed(EditorError::from(e).problem())),
        };
        let Some(loaded_patch_val) = st
            .fixed_pool
            .get(&(origin.hash, default_opt))
            .map(|f| f.input.value.clone())
        else {
            return Ok(MlStepOutcome::Failed(
                invalid_err("既存の修復パッチがセッションに読み込まれていません").problem(),
            ));
        };
        let Value::Image(old_patch_img) = loaded_patch_val else {
            return Ok(MlStepOutcome::Failed(
                invalid_err("既存の修復パッチが画像ではありません").problem(),
            ));
        };
        let old_dims = (old_patch_img.px.width(), old_patch_img.px.height());
        let mask_bytes = u64::from(bw).saturating_mul(u64::from(bh));
        let p1_lease = match acquire_ml_budget_locked(&editor, st, mask_bytes) {
            Ok(l) => l,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        let Some(mask_gray8) = (match patch_alpha_to_canvas_mask(&old_patch_img, old_offset, bw, bh)
        {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        }) else {
            return Ok(MlStepOutcome::Empty {
                message: empty_message(MlGenerator::Lama),
            });
        };
        let Some(bbox) = inpaint::compute_inpaint_bbox(&mask_gray8, bw, bh) else {
            return Ok(MlStepOutcome::Empty {
                message: empty_message(MlGenerator::Lama),
            });
        };
        let mask_digest = *blake3::hash(&mask_gray8).as_bytes();
        // Phase 1 の一時マスクとリースは MlArbiter 待機前に確実に解放する
        drop(mask_gray8);
        drop(p1_lease);

        let (base_img, input_digest) = match pre_rendered {
            Some(pair) => pair,
            None => match render_port_level0(&editor, st, &head, base_port, &mon) {
                Ok(ok) => ok,
                Err(EditorError::Canceled) => return Ok(MlStepOutcome::Canceled),
                Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
            },
        };
        let (actual_bw, actual_bh) = match check_ml_dims(
            u64::from(base_img.px.width()),
            u64::from(base_img.px.height()),
            "ベース画像",
        ) {
            Ok(ok) => ok,
            Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
        };
        if actual_bw != bw || actual_bh != bh {
            return Ok(MlStepOutcome::Failed(
                invalid_err("ベース画像の実寸が計画寸法と一致しないため修復を作り直せません")
                    .problem(),
            ));
        }
        let cs = resolve_ml_color_space(head.working_color_space(), &base_img);
        let store_input_key = compute_ml_input_key(
            base_fp,
            IPoint {
                x: i64::from(bbox[0]),
                y: i64::from(bbox[1]),
            },
            (bw64, bh64),
        );
        let model_sha256 = manifest::manifest(MlModelId::Lama).manifest_digest();
        let params_json = inpaint::inpaint_params_json(bbox, &mask_digest, &model_sha256);
        (
            PatchCacheKey {
                input_digest,
                lookup_input_key: store_input_key,
                store_input_key,
                bbox,
                params_json,
                color_space: cs,
                width: actual_bw,
                height: actual_bh,
            },
            base_img,
            old_patch_img,
            st.session.rev(),
            st.session.head_rev(),
            RegeneratePatchVerify {
                layer_id,
                origin,
                old_offset,
                old_dims,
                input_key: lookup_input_key,
            },
        )
    };

    // Phase 2〜3: State ロックの外でキャッシュ照合・Arbiter 取得・推論・復号・台帳登録
    let base_dims = (u64::from(patch_key.width), u64::from(patch_key.height));
    let provider = env.engine.ml_mask_provider();
    let arbiter = env.engine.ml_arbiter();
    let resolved = match resolve_patch_miss(
        &editor,
        arbiter,
        provider,
        patch_key,
        base_img,
        PatchMaskSource::ExistingPatch(old_patch_img, verify.old_offset),
        &mon,
        || {
            let guard = editor.lock_state();
            let Some(st) = guard.as_ref() else {
                return Ok(false);
            };
            Ok(verify_regenerate_patch_still_fresh(
                &editor,
                st,
                snap_rev,
                snap_head_rev,
                &verify,
            ))
        },
    ) {
        Ok(r) => r,
        Err(EditorError::Canceled) => return Ok(MlStepOutcome::Canceled),
        Err(e) => return Ok(MlStepOutcome::Failed(e.problem())),
    };

    let (hit, bbox, decoded_val, decoded_stamp, lease) = match resolved {
        ResolvedPatch::Ready(r) => (r.hit, r.bbox, r.decoded_val, r.decoded_stamp, r.lease),
        ResolvedPatch::Empty => {
            return Ok(MlStepOutcome::Empty {
                message: empty_message(MlGenerator::Lama),
            });
        }
        ResolvedPatch::Canceled => return Ok(MlStepOutcome::Canceled),
        ResolvedPatch::Superseded => return Ok(MlStepOutcome::Superseded),
    };

    // Phase 4: State ロック再取得 → inputs[1] と offset のみ 1 操作で差し替え → 描画
    let mut redundant_pins: Vec<BlobPin> = Vec::new();
    let mut unused_pin: Option<BlobPin> = None;
    let mut evicted_pins: Vec<BlobPin> = Vec::new();
    let outcome = {
        let mut guard = editor.lock_state();
        if mon.canceled() {
            drop(lease);
            unused_pin = Some(hit.pin);
            Ok(MlStepOutcome::Canceled)
        } else if let Some(st) = guard.as_mut() {
            if !verify_regenerate_patch_still_fresh(&editor, st, snap_rev, snap_head_rev, &verify) {
                drop(lease);
                unused_pin = Some(hit.pin);
                Ok(MlStepOutcome::Superseded)
            } else {
                let new_hash = Digest(hit.record.hash);
                let same_offset = verify.old_offset
                    == IPoint {
                        x: i64::from(bbox[0]),
                        y: i64::from(bbox[1]),
                    };
                let same_dims = verify.old_dims == (bbox[2], bbox[3]);
                if new_hash == verify.origin.hash && same_offset && same_dims {
                    st.paint_stream = None;
                    let cancel_res = if st.session.cancel_preview().is_some() {
                        editor.runtime.preview(|e| ensure_plan(e, st)).map_err(|e| {
                            EditorError::from_engine("計画を作れません", EngineError::Invalid(e))
                        })
                    } else {
                        Ok(())
                    };
                    match cancel_res {
                        Ok(()) => {
                            drop(lease);
                            st.remember_resolved_size(st.session.rev(), base_dims);
                            if let Some(old) = st.ml_pins.insert(hit.record.hash, hit.pin) {
                                redundant_pins.push(old);
                            }
                            st.had_ml_activity = true;
                            st.ml_remembered_generators
                                .insert(layer_id, MlGenerator::Lama.as_str().to_string());
                            st.ml_remembered_hash_generators
                                .insert(new_hash, MlGenerator::Lama.as_str().to_string());
                            st.ml_meta_cache.clear();
                            let ticket = editor.latest.issue(editor.cancel.clone());
                            editor.latest.supersede(ticket.generation());
                            let step_res =
                                finish_ml_graph_step(&editor, env, st, Vec::new(), vp, &ticket);
                            evicted_pins = sync_ml_pins(st);
                            step_res.map(|step_out| MlStepOutcome::Applied(Box::new(step_out)))
                        }
                        Err(err) => {
                            drop(lease);
                            unused_pin = Some(hit.pin);
                            Ok(MlStepOutcome::Failed(err.problem()))
                        }
                    }
                } else {
                    match ensure_mask_in_fixed_pool(
                        &editor,
                        st,
                        new_hash,
                        hit.record.blob_id,
                        decoded_val,
                        &decoded_stamp,
                        lease,
                    ) {
                        Ok((pool_key, inserted_into_pool)) => {
                            match apply_regenerate_patch_graph(
                                &editor, st, layer_id, new_hash, bbox,
                            ) {
                                Ok(()) => {
                                    st.remember_resolved_size(st.session.rev(), base_dims);
                                    if let Some(old) = st.ml_pins.insert(hit.record.hash, hit.pin) {
                                        redundant_pins.push(old);
                                    }
                                    st.had_ml_activity = true;
                                    st.ml_remembered_generators
                                        .insert(layer_id, MlGenerator::Lama.as_str().to_string());
                                    st.ml_remembered_hash_generators
                                        .insert(new_hash, MlGenerator::Lama.as_str().to_string());
                                    st.ml_meta_cache.clear();
                                    let ticket = editor.latest.issue(editor.cancel.clone());
                                    editor.latest.supersede(ticket.generation());
                                    let step_res = finish_ml_graph_step(
                                        &editor,
                                        env,
                                        st,
                                        Vec::new(),
                                        vp,
                                        &ticket,
                                    );
                                    evicted_pins = sync_ml_pins(st);
                                    step_res
                                        .map(|step_out| MlStepOutcome::Applied(Box::new(step_out)))
                                }
                                Err(err) => {
                                    rollback_fixed_pool_insert(st, pool_key, inserted_into_pool);
                                    unused_pin = Some(hit.pin);
                                    Ok(MlStepOutcome::Failed(err.problem()))
                                }
                            }
                        }
                        Err(err) => {
                            unused_pin = Some(hit.pin);
                            Ok(MlStepOutcome::Failed(err.problem()))
                        }
                    }
                }
            }
        } else {
            drop(lease);
            unused_pin = Some(hit.pin);
            Ok(MlStepOutcome::Canceled)
        }
    };
    drop(redundant_pins);
    if let Some(pin) = unused_pin {
        discard_unused_pin(&editor.library, pin);
    }
    drop_ml_pins_outside_lock(&editor.library, evicted_pins);
    outcome
}

fn apply_regenerate_patch_graph(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    new_hash: Digest,
    bbox: [u32; 4],
) -> Result<(), EditorError> {
    st.paint_stream = None;
    let mut next_g = st.session.head().to_graph();
    let new_slot_id = ensure_fixed_slot_in_graph(&mut next_g, new_hash)?;
    let node = next_g
        .nodes
        .iter_mut()
        .find(|n| n.id == layer_id)
        .ok_or_else(|| invalid_err("修復レイヤーのノードが見つかりません"))?;
    if node.op != "layer.blend" || node.inputs.len() < 2 {
        return Err(invalid_err("修復レイヤーの構成が不正です"));
    }
    node.inputs[1] = PortRef::Input { id: new_slot_id };
    let mut params: BlendParams = serde_json::from_value(node.params.clone())
        .map_err(|e| EditorError::Failed(format!("layer.blend の引数を読めません: {e}")))?;
    params.offset = IPoint {
        x: i64::from(bbox[0]),
        y: i64::from(bbox[1]),
    };
    node.params = serde_json::to_value(params)
        .map_err(|e| EditorError::Failed(format!("layer.blend の引数を直列化できません: {e}")))?;
    prune_unreachable(&mut next_g, st.output);
    next_g
        .sort_dfs()
        .map_err(|e| EditorError::from_engine("グラフを整列できません", e))?;
    editor
        .runtime
        .preview(|e| commit_doc_checked(e, st, Edit::Replace { graph: next_g }, CommitMode::Step))
        .map_err(|e| EditorError::from_engine("修復を作り直せません", e))?;
    Ok(())
}

// ===== M32b-3: Core ML SAM 2.1 tiny クリック選択（`coreml.sam2/1`） =====

/// SAM 2.1 用の入力スナップショット（2 回目以降の未変更クリックでは `image == None` でゼロ描画・ゼロ走査を実現。M3）。
struct PreparedSam2Input {
    image: Option<Arc<Image>>,
    input_digest: [u8; 32],
    input_key: [u8; 32],
    params_json: String,
    color_space: MlColorSpace,
    target_w: u32,
    target_h: u32,
    canvas_w: u32,
    canvas_h: u32,
    body_offset: IPoint,
    completely_outside: bool,
}

/// Phase 2〜3（`State` ロック非保持下）共通：
/// 1. `edit_ml_assets` キャッシュ照合（ヒット時は Arbiter・ワーカー・画素描画 0 回、`canvas_pixels + png_len` を厳密予約）
/// 2. ミス時は厳密ロック順 **`MlArbiter(Interactive) → MemoryBudget`** を守り、
///    `Sam2CacheUseGuard` 保持下で `staging/sam2-emb/<emb_key>/` を検証。健全なら Stage 1 エンコードと
///    画像描画/変換を完全スキップして Stage 2 デコードのみ実行する。ワーカー完了直後に `MlArbiter` 枠を解放し、
///    不要な PNG 複製なしで同時ピーク（復号マスク＋登録検証＋圧縮 PNG）を予約して復号・台帳登録を行う。
#[allow(clippy::too_many_arguments)]
fn resolve_or_generate_sam2_mask<F, R>(
    editor: &Editor,
    services: &Arc<EngineServices>,
    arbiter: &MlArbiter,
    provider: Option<Arc<dyn MlMaskProvider>>,
    mut prepared: PreparedSam2Input,
    points: &[sam2::SamPoint],
    mon: &CombinedCancel,
    pre_register_check: F,
    render_on_demand: R,
) -> Result<ResolvedMask, EditorError>
where
    F: Fn() -> Result<bool, EditorError>,
    R: FnOnce() -> Result<Option<Arc<Image>>, EditorError>,
{
    if mon.canceled() {
        return Ok(ResolvedMask::Canceled);
    }
    if prepared.completely_outside {
        return Ok(ResolvedMask::Empty);
    }
    if !pre_register_check()? {
        return Ok(ResolvedMask::Superseded);
    }

    // 1. `edit_ml_assets` キャッシュ照合（同一画像・同一モデル・同一点列は Arbiter もワーカーも起動しない）
    if let Some(hit) = ml_assets::lookup_cached_verified_format(
        &editor.library,
        &prepared.input_digest,
        MlGenerator::Sam2.as_str(),
        &prepared.params_json,
        &prepared.input_key,
        Some((prepared.canvas_w, prepared.canvas_h)),
        MlAssetFormat::Gray8,
    )? {
        if mon.canceled() {
            discard_unused_pin(&editor.library, hit.pin);
            return Ok(ResolvedMask::Canceled);
        }
        let canvas_bytes =
            u64::from(prepared.canvas_w).saturating_mul(u64::from(prepared.canvas_h));
        drop(prepared.image.take());
        let path = editor
            .library
            .layout()
            .content_path(&hit.record.hash, &hit.record.ext);
        let png_len = match std::fs::metadata(&path) {
            Ok(m) => m.len(),
            Err(err) => {
                discard_unused_pin(&editor.library, hit.pin);
                return Err(EditorError::Failed(format!(
                    "キャッシュ済みクリック選択マスクを読み込めません: {err}"
                )));
            }
        };
        // キャッシュヒット時も復号 Gray8 + 読込 PNG バイト列の同時ピークを厳密予約（M3）
        let cache_peak = canvas_bytes.saturating_add(png_len).max(64 * 1024);
        let lease = match acquire_ml_budget(editor, cache_peak) {
            Ok(l) => l,
            Err(err) => {
                discard_unused_pin(&editor.library, hit.pin);
                return Err(err);
            }
        };
        let png_bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(err) => {
                drop(lease);
                discard_unused_pin(&editor.library, hit.pin);
                return Err(EditorError::Failed(format!(
                    "キャッシュ済みクリック選択マスクを読み込めません: {err}"
                )));
            }
        };
        let (decoded_val, decoded_stamp) = match decode_mask_png(editor, &png_bytes, mon) {
            Ok(pair) => pair,
            Err(err) => {
                drop(lease);
                discard_unused_pin(&editor.library, hit.pin);
                if matches!(err, EditorError::Canceled) || mon.canceled() {
                    return Ok(ResolvedMask::Canceled);
                }
                return Err(err);
            }
        };
        drop(png_bytes);
        return Ok(ResolvedMask::Ready(Box::new(ResolvedMaskReady {
            hit,
            decoded_val,
            decoded_stamp,
            lease,
        })));
    }

    // 2. キャッシュミス：統一ロック順（MlArbiter → MemoryBudget）。この時点でリース保持なし！
    let Some(provider) = provider.filter(|p| p.supports(MlGenerator::Sam2)) else {
        return Err(EditorError::Unavailable(
            "この環境では AI クリック選択（SAM 2.1）を利用できません".into(),
        ));
    };
    let ml_slot = match arbiter.acquire(MlPriority::Interactive, mon) {
        Ok(guard) => guard,
        Err(MlWorkerError::Canceled) => return Ok(ResolvedMask::Canceled),
        Err(err) => return Err(worker_err_to_editor(err)),
    };
    if mon.canceled() {
        return Ok(ResolvedMask::Canceled);
    }
    if !pre_register_check()? {
        return Ok(ResolvedMask::Superseded);
    }

    let staging_dir = editor.library.layout().staging_dir();
    // H3: 埋め込みキャッシュ検証・エンコード・デコード中は他セッション終了によるキャッシュ掃除を抑止する
    let sam2_cache_guard = services.acquire_sam2_cache_use(staging_dir.clone());

    let model_sha256 = manifest::manifest(MlModelId::Sam2).manifest_digest();
    let emb_key = sam2::embedding_cache_key(
        &prepared.input_digest,
        &model_sha256,
        prepared.target_w,
        prepared.target_h,
    );
    let candidate_emb_dir =
        sam2::embedding_entry_dir(&staging_dir, &emb_key).map_err(EditorError::Failed)?;
    let emb_cached = sam2::validate_cached_embedding(&candidate_emb_dir, &emb_key);

    let target_pixels = u64::from(prepared.target_w).saturating_mul(u64::from(prepared.target_h));
    let canvas_pixels = u64::from(prepared.canvas_w).saturating_mul(u64::from(prepared.canvas_h));
    let emb_dir = if emb_cached {
        // 2 回目以降のクリック：元画像参照も RGBA8 変換も Stage 1 エンコードも行わない
        drop(prepared.image.take());
        sam2::touch_embedding_entry(&candidate_emb_dir);
        candidate_emb_dir
    } else {
        let img = match prepared.image.take() {
            Some(img) => img,
            None => match render_on_demand()? {
                Some(img) => img,
                None => return Ok(ResolvedMask::Superseded),
            },
        };
        let base_bytes = raster_byte_len(&img);
        let encode_peak = base_bytes
            .saturating_add(target_pixels.saturating_mul(4))
            .max(64 * 1024);
        let encode_lease = acquire_ml_budget(editor, encode_peak)?;
        if mon.canceled() {
            return Ok(ResolvedMask::Canceled);
        }
        let rgba_straight = image_to_straight_rgba8(&img)?;
        drop(img);
        if mon.canceled() {
            return Ok(ResolvedMask::Canceled);
        }
        let enc_res = provider.sam_encode(
            MlSamEncodeRequest {
                color_space: prepared.color_space,
                width: prepared.target_w,
                height: prepared.target_h,
                rgba_straight,
                cache_key: emb_key,
                staging_dir: staging_dir.clone(),
            },
            mon,
        );
        // 入力バッファは子プロセス起動前に解放済みのため、Stage 1 完了直後にエンコード予算を解放する
        drop(encode_lease);
        let enc = match enc_res {
            Ok(ok) => ok,
            Err(MlWorkerError::Canceled) => return Ok(ResolvedMask::Canceled),
            Err(err) => {
                if mon.canceled() {
                    return Ok(ResolvedMask::Canceled);
                }
                return Err(worker_err_to_editor(err));
            }
        };
        if mon.canceled() {
            return Ok(ResolvedMask::Canceled);
        }
        if !pre_register_check()? {
            return Ok(ResolvedMask::Superseded);
        }
        enc.embedding_dir
    };

    let dec_res = provider.sam_decode(
        MlSamDecodeRequest {
            width: prepared.target_w,
            height: prepared.target_h,
            points: points.to_vec(),
            embedding_dir: emb_dir,
            staging_dir,
        },
        mon,
    );
    // 推論完了直後に埋め込み利用ガードと Arbiter 枠を解放し、復号・台帳登録を跨いで保持しない
    drop(sam2_cache_guard);
    drop(ml_slot);
    let generated = match dec_res {
        Ok(MlMaskOutcome::Generated(g)) => g,
        Ok(MlMaskOutcome::Empty) => return Ok(ResolvedMask::Empty),
        Err(MlWorkerError::Canceled) => return Ok(ResolvedMask::Canceled),
        Err(err) => {
            if mon.canceled() {
                return Ok(ResolvedMask::Canceled);
            }
            return Err(worker_err_to_editor(err));
        }
    };

    if mon.canceled() {
        return Ok(ResolvedMask::Canceled);
    }

    // M3: 等寸・原点配置では不要な PNG 複製（to_vec）を省き、復号マスク＋台帳検証＋圧縮 PNG の同時ピークを厳密予約する
    let needs_embed = prepared.body_offset != (IPoint { x: 0, y: 0 })
        || prepared.target_w != prepared.canvas_w
        || prepared.target_h != prepared.canvas_h;
    let (final_png, lease) = if !needs_embed {
        let png_len = generated.png_bytes.len() as u64;
        let post_peak = canvas_pixels
            .saturating_mul(2)
            .saturating_add(png_len)
            .max(64 * 1024);
        let lease = acquire_ml_budget(editor, post_peak)?;
        (generated.png_bytes, lease)
    } else {
        let png_len = generated.png_bytes.len() as u64;
        let embed_peak = canvas_pixels
            .saturating_mul(2)
            .saturating_add(target_pixels.max(png_len))
            .saturating_add(64 * 1024);
        let lease = acquire_ml_budget(editor, embed_peak)?;
        let embedded = match embed_mask_png_to_canvas(
            editor,
            &generated.png_bytes,
            (prepared.target_w, prepared.target_h),
            (prepared.canvas_w, prepared.canvas_h),
            prepared.body_offset,
            mon,
        )? {
            Some(bytes) => bytes,
            None => return Ok(ResolvedMask::Empty),
        };
        drop(generated.png_bytes);
        (embedded, lease)
    };

    if mon.canceled() {
        return Ok(ResolvedMask::Canceled);
    }
    if !pre_register_check()? {
        return Ok(ResolvedMask::Superseded);
    }

    let (decoded_val, decoded_stamp) = match decode_mask_png(editor, &final_png, mon) {
        Ok(pair) => pair,
        Err(err) if matches!(err, EditorError::Canceled) || mon.canceled() => {
            return Ok(ResolvedMask::Canceled);
        }
        Err(err) => return Err(err),
    };
    if mon.canceled() {
        return Ok(ResolvedMask::Canceled);
    }
    if !pre_register_check()? {
        return Ok(ResolvedMask::Superseded);
    }

    let hit = ml_assets::register_png_with_dims(
        &editor.library,
        &final_png,
        &NewMlAsset {
            generator: MlGenerator::Sam2.as_str(),
            params_json: &prepared.params_json,
            input_digest: prepared.input_digest,
            input_key: prepared.input_key,
            os_version: &generated.os_version,
            compute_device: &generated.compute_device,
        },
        Some((prepared.canvas_w, prepared.canvas_h)),
    )?;
    drop(final_png);

    #[cfg(test)]
    fire_test_after_register_png_hook();

    Ok(ResolvedMask::Ready(Box::new(ResolvedMaskReady {
        hit,
        decoded_val,
        decoded_stamp,
        lease,
    })))
}

/// 1 コマ静止画エディタで SAM 2.1 クリック選択（`1..=14` 点の positive/negative プロンプト）を実行し、
/// セッション基準選択 `S0` へ `combine` モードで合成する（`edit_ml_sam_select` の本体。M32b-3）。
pub fn ml_sam_select(
    env: &EditorEnv<'_>,
    session: &str,
    points: &[sam2::SamPoint],
    combine: SelectionCombineMode,
    vp: &ImageViewport,
) -> Result<MlSelectOutcome, EditorError> {
    ml_sam_select_with_op(env, session, points, combine, vp, None)
}

/// 操作 ID 紐付け付き [`ml_sam_select`]（M32b-3）。
pub fn ml_sam_select_with_op(
    env: &EditorEnv<'_>,
    session: &str,
    points: &[sam2::SamPoint],
    combine: SelectionCombineMode,
    vp: &ImageViewport,
    op_id: Option<u64>,
) -> Result<MlSelectOutcome, EditorError> {
    let editor = editor_of(env, session)?;
    let (_slot_guard, mon) = match acquire_ml_slot_with_op(&editor, op_id) {
        Ok(ok) => ok,
        Err(problem) => return Ok(MlSelectOutcome::Failed(problem)),
    };

    // Phase 1: 短時間だけ State ロックを取り、仮状態・レシピ見本・基準選択 S0・点数/座標検証・
    // 寸法確定・O(1) 指紋計算（未変更の 2 回目以降はゼロ描画メモ化で画素描画 0 回）を行う。
    let (prepared, q_points, base_expr, out_port, snap_rev, snap_head_rev, snap_sel_seq, snap_full) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        if mon.canceled() {
            return Ok(MlSelectOutcome::Canceled);
        }
        if st.audio.is_some() {
            return Ok(MlSelectOutcome::Failed(
                invalid_err("音声のエディタでは AI クリック選択を使えません").problem(),
            ));
        }
        if st.needs_reopen {
            return Ok(MlSelectOutcome::Failed(
                EditorError::Conflict(
                    "バージョンに戻したので、エディタを開き直してください".into(),
                )
                .problem(),
            ));
        }
        if editor.recipe.is_some() {
            return Ok(MlSelectOutcome::Failed(
                invalid_err("レシピ見本モードでは AI クリック選択を実行できません").problem(),
            ));
        }
        if st.session.is_provisional() {
            return Ok(MlSelectOutcome::Failed(
                EditorError::Conflict(
                    "確定していないプレビュー中は AI クリック選択を実行できません".into(),
                )
                .problem(),
            ));
        }
        let head = st.session.head().clone();
        let out_port = match head.outputs().iter().find(|o| o.id == st.output) {
            Some(o) => o.from,
            None => {
                return Ok(MlSelectOutcome::Failed(
                    EditorError::Failed("文書に出力がありません".into()).problem(),
                ));
            }
        };
        let (full, pre_rendered) = match image_size_status(st) {
            ImageSizeStatus::NotSingleImage => match require_single_image(st) {
                Ok((sz, _)) => (sz, None),
                Err(e) => return Ok(MlSelectOutcome::Failed(e.problem())),
            },
            ImageSizeStatus::Exact(sz) => (sz, None),
            ImageSizeStatus::UnresolvedAtMost(_) => {
                #[cfg(test)]
                bump_test_sam2_render_count();
                let (img, digest) = match render_port_level0(&editor, st, &head, out_port, &mon) {
                    Ok(ok) => ok,
                    Err(EditorError::Canceled) => return Ok(MlSelectOutcome::Canceled),
                    Err(e) => return Ok(MlSelectOutcome::Failed(e.problem())),
                };
                let actual = (u64::from(img.px.width()), u64::from(img.px.height()));
                st.remember_resolved_size(st.session.rev(), actual);
                (actual, Some((img, digest)))
            }
        };

        // H1: 進行中 SAM セッションの基準選択 S0 を引き継ぐ（同一 doc rev・寸法・合成モードなら S0 再利用）
        let base_expr = match st.selection.sam_session.as_ref() {
            Some(s)
                if s.base_doc_rev == st.session.rev()
                    && s.base_canvas == full
                    && s.combine == combine =>
            {
                s.base_expr.clone()
            }
            _ => st.selection.current_expr().cloned(),
        };
        if base_expr.is_none()
            && matches!(
                combine,
                SelectionCombineMode::Subtract | SelectionCombineMode::Intersect
            )
        {
            return Ok(MlSelectOutcome::Failed(
                invalid_err(
                    "選択範囲がないため、除外または重なりでの AI クリック選択は実行できません",
                )
                .problem(),
            ));
        }

        let (w32, h32) = match check_ml_dims(full.0, full.1, "キャンバス画像") {
            Ok(ok) => ok,
            Err(e) => return Ok(MlSelectOutcome::Failed(e.problem())),
        };
        let q_points = match sam2::quantize_sam_points(points, w32, h32) {
            Ok(pts) => pts,
            Err(e) => return Ok(MlSelectOutcome::Failed(invalid_err(e).problem())),
        };
        let (head_plan, _) = match compile_head_plan(&editor, st, &head) {
            Ok(ok) => ok,
            Err(e) => return Ok(MlSelectOutcome::Failed(e.problem())),
        };
        let head_inputs = st.fingerprinted_inputs_for(&head);
        let plan_in = plan_inputs(&head_plan, &head_inputs);
        let fps = match editor
            .runtime
            .preview(|e| e.fingerprints(&head_plan, &plan_in))
        {
            Ok(f) => f,
            Err(e) => {
                return Ok(MlSelectOutcome::Failed(
                    EditorError::from_engine("出力指紋を計算できません", e).problem(),
                ));
            }
        };
        let Some(port_fp) = fps.port(out_port) else {
            return Ok(MlSelectOutcome::Failed(
                EditorError::Failed("出力ポートの指紋がありません".into()).problem(),
            ));
        };

        // M3: 未変更文書での 2 回目以降クリックは O(1) 指紋一致により画素描画と全画素ダイジェスト走査を完全スキップ
        let (image, input_digest, cs) = if let Some((img, digest)) = pre_rendered {
            if img.px.width() != w32 || img.px.height() != h32 {
                return Ok(MlSelectOutcome::Failed(
                    invalid_err(
                        "画像の実寸が計画寸法と一致しないため AI クリック選択を実行できません",
                    )
                    .problem(),
                ));
            }
            let cs = resolve_ml_color_space(head.working_color_space(), &img);
            st.last_ml_head_digest = Some(super::MlHeadDigestMemo {
                port_fp,
                full,
                digest,
                color_space: cs,
            });
            (Some(img), digest, cs)
        } else if let Some(memo) = st.last_ml_head_digest
            && memo.port_fp == port_fp
            && memo.full == full
        {
            (None, memo.digest, memo.color_space)
        } else {
            #[cfg(test)]
            bump_test_sam2_render_count();
            let (img, digest) = match render_port_level0(&editor, st, &head, out_port, &mon) {
                Ok(ok) => ok,
                Err(EditorError::Canceled) => return Ok(MlSelectOutcome::Canceled),
                Err(e) => return Ok(MlSelectOutcome::Failed(e.problem())),
            };
            if img.px.width() != w32 || img.px.height() != h32 {
                return Ok(MlSelectOutcome::Failed(
                    invalid_err(
                        "画像の実寸が計画寸法と一致しないため AI クリック選択を実行できません",
                    )
                    .problem(),
                ));
            }
            let cs = resolve_ml_color_space(head.working_color_space(), &img);
            st.last_ml_head_digest = Some(super::MlHeadDigestMemo {
                port_fp,
                full,
                digest,
                color_space: cs,
            });
            (Some(img), digest, cs)
        };

        let input_key = compute_ml_input_key(port_fp, IPoint { x: 0, y: 0 }, full);
        let model_sha256 = manifest::manifest(MlModelId::Sam2).manifest_digest();
        let params_json = match sam2::sam2_params_json(&q_points, w32, h32, &model_sha256) {
            Ok(p) => p,
            Err(e) => return Ok(MlSelectOutcome::Failed(invalid_err(e).problem())),
        };
        (
            PreparedSam2Input {
                image,
                input_digest,
                input_key,
                params_json,
                color_space: cs,
                target_w: w32,
                target_h: h32,
                canvas_w: w32,
                canvas_h: h32,
                body_offset: IPoint { x: 0, y: 0 },
                completely_outside: false,
            },
            q_points,
            base_expr,
            out_port,
            st.session.rev(),
            st.session.head_rev(),
            st.selection.change_seq(),
            full,
        )
    };

    let check_sam_fresh = |st: &State| -> bool {
        if st.session.rev() != snap_rev
            || st.session.head_rev() != snap_head_rev
            || st.selection.change_seq() != snap_sel_seq
            || st.needs_reopen
            || st.session.is_provisional()
        {
            return false;
        }
        matches!(require_single_image(st), Ok((full, _)) if full == snap_full)
    };

    let expected_w32 = prepared.target_w;
    let expected_h32 = prepared.target_h;

    // Phase 2〜3: State ロックの外でキャッシュ照合・Arbiter 取得・2 段階推論・復号・台帳登録
    let provider = env.engine.ml_mask_provider();
    let arbiter = env.engine.ml_arbiter();
    let resolved = match resolve_or_generate_sam2_mask(
        &editor,
        env.engine,
        arbiter,
        provider,
        prepared,
        &q_points,
        &mon,
        || {
            let guard = editor.lock_state();
            let Some(st) = guard.as_ref() else {
                return Ok(false);
            };
            Ok(check_sam_fresh(st))
        },
        || {
            // メモ化ヒット後に埋め込みキャッシュが外部掃除等で消えていた場合だけオンデマンド描画する
            let mut guard = editor.lock_state();
            let Some(st) = guard.as_mut() else {
                return Ok(None);
            };
            if !check_sam_fresh(st) {
                return Ok(None);
            }
            let head = st.session.head().clone();
            #[cfg(test)]
            bump_test_sam2_render_count();
            let (img, _digest) = render_port_level0(&editor, st, &head, out_port, &mon)?;
            if img.px.width() != expected_w32 || img.px.height() != expected_h32 {
                return Err(invalid_err(
                    "画像の実寸が計画寸法と一致しないため AI クリック選択を実行できません",
                ));
            }
            Ok(Some(img))
        },
    ) {
        Ok(r) => r,
        Err(EditorError::Canceled) => return Ok(MlSelectOutcome::Canceled),
        Err(e) => return Ok(MlSelectOutcome::Failed(e.problem())),
    };

    let (hit, decoded_val, decoded_stamp, lease) = match resolved {
        ResolvedMask::Ready(ready) => (
            ready.hit,
            ready.decoded_val,
            ready.decoded_stamp,
            ready.lease,
        ),
        ResolvedMask::Empty => {
            return Ok(MlSelectOutcome::Empty {
                message: empty_message(MlGenerator::Sam2),
            });
        }
        ResolvedMask::Canceled => return Ok(MlSelectOutcome::Canceled),
        ResolvedMask::Superseded => return Ok(MlSelectOutcome::Superseded),
    };

    // Phase 4: State ロック再取得 → fixed_pool & ml_pins 登録 → 基準選択 S0 へ 1 操作合成
    let mut redundant_pins: Vec<BlobPin> = Vec::new();
    let mut unused_pin: Option<BlobPin> = None;
    let mut evicted_pins: Vec<BlobPin> = Vec::new();
    let outcome = {
        let mut guard = editor.lock_state();
        if mon.canceled() {
            drop(lease);
            unused_pin = Some(hit.pin);
            Ok(MlSelectOutcome::Canceled)
        } else if let Some(st) = guard.as_mut() {
            if !check_sam_fresh(st) {
                drop(lease);
                unused_pin = Some(hit.pin);
                Ok(MlSelectOutcome::Superseded)
            } else {
                let hash = Digest(hit.record.hash);
                let sel_ticket = editor.selection_latest.issue(editor.cancel.clone());
                editor.selection_latest.supersede(sel_ticket.generation());
                match ensure_mask_in_fixed_pool(
                    &editor,
                    st,
                    hash,
                    hit.record.blob_id,
                    decoded_val,
                    &decoded_stamp,
                    lease,
                ) {
                    Ok((pool_key, inserted_into_pool)) => {
                        match apply_fixed_mask_selection_from_base(
                            &editor,
                            st,
                            base_expr.clone(),
                            hash,
                            combine,
                            vp,
                            &mon,
                        ) {
                            Ok(summary) => {
                                st.selection.sam_session = Some(SamSelectionSession {
                                    base_expr,
                                    base_doc_rev: snap_rev,
                                    base_canvas: snap_full,
                                    combine,
                                });
                                st.remember_resolved_size(st.session.rev(), snap_full);
                                if let Some(old) = st.ml_pins.insert(hit.record.hash, hit.pin) {
                                    redundant_pins.push(old);
                                }
                                st.had_ml_activity = true;
                                st.ml_remembered_hash_generators
                                    .insert(hash, MlGenerator::Sam2.as_str().to_string());
                                st.ml_meta_cache.clear();
                                evicted_pins = sync_ml_pins(st);
                                Ok(MlSelectOutcome::Applied(Box::new(summary)))
                            }
                            Err(err) => {
                                rollback_fixed_pool_insert(st, pool_key, inserted_into_pool);
                                unused_pin = Some(hit.pin);
                                if matches!(err, EditorError::Canceled) || mon.canceled() {
                                    Ok(MlSelectOutcome::Canceled)
                                } else {
                                    Ok(MlSelectOutcome::Failed(err.problem()))
                                }
                            }
                        }
                    }
                    Err(err) => {
                        unused_pin = Some(hit.pin);
                        Ok(MlSelectOutcome::Failed(err.problem()))
                    }
                }
            }
        } else {
            drop(lease);
            unused_pin = Some(hit.pin);
            Ok(MlSelectOutcome::Canceled)
        }
    };
    drop(redundant_pins);
    if let Some(pin) = unused_pin {
        discard_unused_pin(&editor.library, pin);
    }
    drop_ml_pins_outside_lock(&editor.library, evicted_pins);
    outcome
}

/// 進行中の SAM 2.1 クリック選択プロンプトセッションを終了する（`edit_ml_sam_end` の本体。M32b-3・H1）。
/// - `restore_base == false`（確定・ツール切替）：現在の選択範囲を保持したまま `sam_session` を終了する。
/// - `restore_base == true`（全ピン削除・点をクリア・`Esc`）：開始前の基準選択 `S0` へ厳密に復元する。
pub fn ml_sam_end(
    env: &EditorEnv<'_>,
    session: &str,
    restore_base: bool,
    vp: &ImageViewport,
) -> Result<SelectionSummary, EditorError> {
    let editor = editor_of(env, session)?;
    let (res, evicted_pins) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        if st.audio.is_some() {
            return Err(invalid_err(
                "音声のエディタでは AI クリック選択セッションを操作できません",
            ));
        }
        let (full, _) = require_single_image(st)?;
        let sam_sess = st.selection.sam_session.take();
        if sam_sess.is_some() {
            st.selection.bump_change_seq();
        }
        let summary = if restore_base
            && let Some(sess) = sam_sess
            && sess.base_doc_rev == st.session.rev()
            && sess.base_canvas == full
        {
            let sel_ticket = editor.selection_latest.issue(editor.cancel.clone());
            editor.selection_latest.supersede(sel_ticket.generation());
            restore_selection_expr(&editor, st, sess.base_expr, vp, editor.cancel.as_ref())?
        } else {
            st.selection
                .summary(full, st.session.can_undo(), st.session.can_redo())
        };
        let evicted = sync_ml_pins(st);
        (Ok(summary), evicted)
    };
    drop_ml_pins_outside_lock(&editor.library, evicted_pins);
    res
}
