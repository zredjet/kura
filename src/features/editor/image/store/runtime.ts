/**
 * 画像エディタのランタイム保持・直列化キュー・共通シーケンス／タイマー状態。
 */

import type {
  EditLiquifyEdgeDto,
  EditPaintTargetDto,
  EditSelectionDto,
  EditSelectionOpDto,
  EditStepDto,
  EditWarpFilterDto,
} from '../../../../ipc/edit';
import type { Point } from '../../../../lib/paint';
import type { EditorAdapterContext } from '../../editorStore';
import type { QueuedStep } from '../../requestQueue';
import type { CanvasController, ControllerInfo } from '../canvasController';
import type { Bounds } from '../crop';
import type { LiquifyStreamBuilder } from '../liquifyStream';
import type { RetouchStreamBuilder, StreamingRetouchTool } from '../retouchStream';
import type { PendingStroke } from '../stroke';

import {
  type FloatingEditorTab,
  type ImageEditorState,
  type SelectionDraft,
  targetPixelFormat,
  useImageStore,
} from './state';

// ===== React の外の持ち物 =====

interface PendingPreviewSlot {
  op: EditSelectionOpDto;
  seq: number;
  resolve: (value: EditSelectionDto | null) => void;
}

/** 画像エディタが `RequestQueue` の各ステップに付ける識別タグ（仮描画オーバーレイ／ストリーミング世代／切り抜き仮プレビュー／自由変形・ワープ・遠近の補正仮プレビュー／保留 FIFO ゲート）。 */
export type ImageStepTag =
  | { kind: 'overlay'; pending: PendingStroke; gateId?: number }
  | { kind: 'retouchStream'; gen: number; phase: 'chunk' | 'finish' }
  | { kind: 'cropPreview'; gen: number; gateId?: number }
  | { kind: 'freeTransformPreview'; gen: number; gateId?: number }
  | { kind: 'perspectivePreview'; gen: number; unwarpedGen?: number; gateId?: number }
  | { kind: 'textPreview'; gen: number; gateId?: number }
  | { kind: 'shapePreview'; gen: number; gateId?: number }
  | { kind: 'effectsPreview'; gen: number; gateId?: number }
  | { kind: 'wrapMaskedForEffects'; layerId: number; tab: FloatingEditorTab; gateId?: number }
  | { kind: 'deferredGate'; gateId: number };

interface DeferredStepBatch {
  steps: QueuedStep<ImageStepTag>[];
  options: { selectCreated?: boolean; selectCreatedOp?: string | null };
}

export type RetouchStreamEntry =
  | {
      kind: 'retouch';
      tool: StreamingRetouchTool;
      builder: RetouchStreamBuilder;
      target: EditPaintTargetDto;
      gen: number;
      /** このストリームのチャンクまたは確定要求が飛行中（あるいは送信待ち）か。 */
      inFlight: boolean;
      /** Rust 側へ 1 回以上 `paintStream` をキュー投入したか（失敗・取消時の `cancelPreview` 掃除判定）。 */
      provisionalDirty: boolean;
      /** 正常完了（`settle`）済みの `paintStream` チャンク数（`onRejected` 時の `cancelPreview` 判定）。 */
      completedChunks: number;
      /** `pointerup` 到着済みで先行チャンク完了を待っている（または最終 `finish` 完了待ち）か。 */
      finishing: boolean;
      /** 最終 `[tail?, commitPreview(step)]` をキューへ送出済みか。 */
      finishSent: boolean;
      /** `cloneStamp` キャンセル／失敗時に初回確定前の `cloneSource.delta` を復元するための退避値。 */
      prevCloneDelta: Point | null;
      cloneSourcePoint: Point | null;
    }
  | {
      kind: 'liquify';
      builder: LiquifyStreamBuilder;
      target: EditPaintTargetDto;
      filter: EditWarpFilterDto;
      edge: EditLiquifyEdgeDto;
      gen: number;
      inFlight: boolean;
      provisionalDirty: boolean;
      completedChunks: number;
      finishing: boolean;
      finishSent: boolean;
    };

export interface ImageRuntime {
  ctx: EditorAdapterContext<ImageStepTag>;
  controller: CanvasController;
  /** 自己点検（VITE_KURA_CHECK）にタイルを渡したか。 */
  checked: boolean;
  /** 結果 1 つ分の変更（`settle` で適用する）。 */
  patch: Partial<ImageEditorState>;
  /** この結果の確定後に表示用ヒストグラムをバックグラウンドで取り直すか。 */
  wantHistogram: boolean;
  /** 比較表示中にパン・ズーム・コマ送りが起きて通常表示の再取得が必要か（C3）。 */
  compareDirtyMainView: boolean;
  /**
   * 選択操作（プレビュー含む）と文書の編集操作（`edit_step` / `edit_view`）を厳密に FIFO 直列化するチェーン。
   * 待機中（null）なら同期発火して余分なマイクロタスク遅延を入れず、実行中のみ FIFO で連結する（M21 段 5）。
   */
  serialTail: Promise<void> | null;
  /** 単一スロット最新合流の未送信プレビュー選択操作（C3：新しいプレビュー／確定操作で古い未送信分を即破棄）。 */
  pendingPreview: PendingPreviewSlot | null;
  /** `pendingPreview` を消化するタスクが `serialTail` に予約済みか。 */
  previewScheduled: boolean;
  /** `dropPendingPreview` ごとに進めるランナー世代（古いランナーが後続プレビューを追い越すのを防ぐ。R2-M2）。 */
  previewRunnerGen: number;
  /** 選択範囲応答の単調世代（古いプレビューや `view` が新しい確定選択を上書きするのを防ぐ）。 */
  selectionSeq: number;
  /** 直近に選択マスクを評価した表示スケール（レベル変更時のみ `view` 再評価するための記録）。 */
  lastSelectionScale: number | null;
  /** 筆開始時に検証・確定した送信先ターゲット（M23 段 5）。 */
  pendingPaintTarget: EditPaintTargetDto | null;
  /** グラデーション開始時に検証・確定した送信先ターゲット（M23 段 5）。 */
  pendingGradientTarget: EditPaintTargetDto | null;
  /** 現在ポインタドラッグ中の修正ストリーミング（`!finishing`。M23 段 6）。 */
  activeRetouch: RetouchStreamEntry | null;
  /** `pointerup` 済みで先行チャンク完了または最終 `[tail?, commitPreview]` 完了を待つ修正ストリーミング（C1/C2）。 */
  finishingRetouch: RetouchStreamEntry | null;
  /** `finishingRetouch` 完了待ち・排出中に到着した全後続要求の単一 FIFO 保留キュー（各要求を別バッチで保持し混載しない。R2-C1/R2-M1）。 */
  deferredBatches: DeferredStepBatch[];
  /** 保留 FIFO バッチを 1 件ずつ排出中で応答待ちか。 */
  deferredInFlight: boolean;
  /** 現在排出飛行中の保留 FIFO バッチ ID。 */
  deferredActiveGateId: number | null;
  /** 保留 FIFO バッチの単調通し番号。 */
  deferredGateSeq: number;
  /** `sent(req)` で記録した排出飛行中の保留 FIFO バッチ ID（`req.seq -> gateId`）。 */
  deferredFlyingBySeq: Map<number, number>;
  /** `sent(req)` で記録した飛行中リタッチ要求タグ（`req.seq -> [{ gen, phase }]`。厳密タグ照合用）。 */
  retouchFlyingBySeq: Map<number, { gen: number; phase: 'chunk' | 'finish' }[]>;
  /** ストリーミング世代番号（単調増加）。 */
  retouchStreamGen: number;
  /** `startCrop()` で送出する仮プレビューの世代番号（R3-C1）。 */
  cropPreviewGen: number;
  /** 応答待機中の現世代 `cropPreview`（`cancelCrop`／`confirmCrop`／応答完了で null）。 */
  activeCropPreviewGen: number | null;
  /** `superseded` 応答後に後続 `edit_view` で枠確定を許可する確認済み `cropPreview` 世代。 */
  cropPreviewConfirmedGen: number | null;
  /** `sent(req)` で記録した飛行中 `cropPreview` 世代（`req.seq -> gen`）。 */
  cropPreviewFlyingBySeq: Map<number, number>;
  /** 最新の `applyResult` 通し番号（変形プレビュー飛行完了判定に使う）。 */
  lastResultSeq: number;
  /** 未送信の最新 `SetLayerTransform(preview)` 単一スロット（IPC 氾濫・順序逆転防止）。 */
  pendingTransformPreview: { step: EditStepDto; gen: number } | null;
  /** 変形プレビューを含む要求が飛行中か。 */
  transformPreviewInFlight: boolean;
  /** 飛行中の変形プレビュー要求の通し番号。 */
  transformPreviewFlyingSeq: number | null;
  /** 変形プレビュー世代（確定・キャンセル・別の編集操作で進める）。 */
  transformPreviewGen: number;
  /** 進行中ドラッグで 1 回以上 `SetLayerTransform(preview)` を送ったか。 */
  transformHasPreviewed: boolean;
  /** 矢印キー・数値欄の `merge` 変形の編集操作が未封印か。 */
  transformMergePending: boolean;
  /** 確定／merge 変形操作の送信世代番号（最新送信の応答完了時のみ `pendingTransformRect` を解放する）。 */
  transformCommitSeq: number;
  /** 飛行中の確定／merge 変形の編集操作を含む要求の `(req.seq, commitSeq)`。 */
  transformCommitFlying: { reqSeq: number; commitSeq: number } | null;
  /** 未送信の最新自由変形／ワープ仮更新（単一スロット最新合流。M24 段 5）。 */
  pendingFreeTransformPreview: { step: EditStepDto; gen: number } | null;
  /** 自由変形／ワープ仮更新を含む要求が飛行中か。 */
  freeTransformPreviewInFlight: boolean;
  /** 飛行中の自由変形／ワープ仮更新要求の通し番号。 */
  freeTransformPreviewFlyingSeq: number | null;
  /** 自由変形／ワープ仮更新の世代番号（確定・取消・切替・別の編集操作で単調増加）。 */
  freeTransformPreviewGen: number;
  /** 現セッションで 1 回以上 Rust へ自由変形／ワープ仮更新を送ったか。 */
  freeTransformHasPreviewed: boolean;
  /** 現セッションの自由変形／ワープ仮更新が 1 回以上 `RequestQueue` へ直接投入（または保留 FIFO から送出）されたか。 */
  freeTransformQueuedDirect: boolean;
  /** 未送信の最新遠近の補正仮更新（単一スロット最新合流。M24 段 6）。 */
  pendingPerspectivePreview: { step: EditStepDto; gen: number; unwarpedGen?: number } | null;
  /** 遠近の補正仮更新を含む要求が飛行中か。 */
  perspectivePreviewInFlight: boolean;
  /** 飛行中の遠近の補正仮更新要求の通し番号。 */
  perspectivePreviewFlyingSeq: number | null;
  /** 遠近の補正仮更新の世代番号（確定・取消・切替・別の編集操作で単調増加）。 */
  perspectivePreviewGen: number;
  /** 現セッションで 1 回以上 Rust へ遠近の補正仮更新を送ったか。 */
  perspectiveHasPreviewed: boolean;
  /** 現セッションの遠近の補正仮更新が 1 回以上 `RequestQueue` へ直接投入（または保留 FIFO から送出）されたか。 */
  perspectiveQueuedDirect: boolean;
  /** `quad` 方式の未変形入力表示リクエスト世代番号（単調増加。C1）。 */
  perspectiveUnwarpedGen: number;
  /** 応答待機中の未変形入力表示リクエスト世代（完了・取消で null。C1）。 */
  activePerspectiveUnwarped: { gen: number; expectProvisional: boolean } | null;
  /** `superseded` 応答後に後続 `edit_view` で `quadBounds` 確定を許可する確認済み世代（C1）。 */
  perspectiveUnwarpedConfirmed: { gen: number; expectProvisional: boolean } | null;
  /** `sent(req)` で記録した飛行中の未変形入力表示世代（`req.seq -> unwarpedGen`。C1）。 */
  perspectiveUnwarpedFlyingBySeq: Map<number, number>;
  /** 直前の確定応答での `view.spaceReset`（`false → true` 初回確定トースト判定用。M24 段 6）。 */
  prevCommittedSpaceReset: boolean;
  /** この編集セッション内で `SpaceMap::Reset` 初回確定トーストをすでに 1 回表示したか。 */
  spaceResetToastShown: boolean;
  /** 開いている画像アイテム ID（初回 `spaceReset: true` 時の遅延 `getAsset` 取得用。M24 段 6）。 */
  itemId: number | null;
  /** DB 素材設定（格子・ピボット）の遅延取得プロミス（`spaceReset: true` 初回観測時のみ 1 回呼ぶ）。 */
  assetSettingsPromise: Promise<boolean> | null;
  /** 未送信の最新 `SetLayerBlend(preview)` 単一スロット（不透明度スライダーの IPC 氾濫防止。M22 段 6）。 */
  pendingBlendPreview: { step: EditStepDto; gen: number } | null;
  /** 不透明度プレビューを含む要求が飛行中か。 */
  blendPreviewInFlight: boolean;
  /** 飛行中の不透明度プレビュー要求の通し番号。 */
  blendPreviewFlyingSeq: number | null;
  /** 不透明度プレビュー世代。 */
  blendPreviewGen: number;
  /** 進行中ドラッグで 1 回以上 `SetLayerBlend(preview)` を送ったか。 */
  blendHasPreviewed: boolean;
  /** 不透明度数値欄・キーボード操作で未封印の `merge` があるか（M22 段 6 M3）。 */
  blendMergePending: boolean;
  /** 次の初回 `applyView` で `rightTab` を文書構造に合わせて自動決定済みか。 */
  rightTabInitialized: boolean;
  /** 次に作成されたレイヤーで案 L4 フローティング編集パネルを自動オープンする指定（調整・文字・マスク追加直後）。 */
  openFloatingOnCreated: FloatingEditorTab | null;
  /** 未送信の最新 `UpdateTextLayer(preview)` 単一スロット（インライン文字編集・L4 文字スライダー用。M25 段 5）。 */
  pendingTextPreview: { step: EditStepDto; gen: number } | null;
  /** 文字仮更新を含む要求が飛行中か。 */
  textPreviewInFlight: boolean;
  /** 飛行中の文字仮更新要求の通し番号。 */
  textPreviewFlyingSeq: number | null;
  /** 文字仮更新世代（確定・取消・別の編集操作で単調増加）。 */
  textPreviewGen: number;
  /** 現セッションで 1 回以上 Rust へ文字仮更新を送ったか。 */
  textHasPreviewed: boolean;
  /** 文字仮更新が 1 回以上 `RequestQueue` へ直接投入されたか。 */
  textQueuedDirect: boolean;
  /** L4 文字欄で未封印の `merge` があるか。 */
  textMergePending: boolean;
  /** 未送信の最新 `UpdateShapeLayer(preview)` 単一スロット（図形ハンドル・ベクターペン・L4 図形スライダー用。M25 段 6）。 */
  pendingShapePreview: { step: EditStepDto; gen: number } | null;
  /** 図形仮更新を含む要求が飛行中か。 */
  shapePreviewInFlight: boolean;
  /** 飛行中の図形仮更新要求の通し番号。 */
  shapePreviewFlyingSeq: number | null;
  /** 図形仮更新世代（確定・取消・別の編集操作で単調増加）。 */
  shapePreviewGen: number;
  /** 現セッションで 1 回以上 Rust へ図形仮更新を送ったか。 */
  shapeHasPreviewed: boolean;
  /** 図形仮更新が 1 回以上 `RequestQueue` へ直接投入されたか。 */
  shapeQueuedDirect: boolean;
  /** L4 図形・カプセル欄で未封印の `merge` があるか。 */
  shapeMergePending: boolean;
  /** 未送信の最新 `SetLayerEffects(preview)` 単一スロット（L4 効果スライダー用。M25 段 6）。 */
  pendingEffectsPreview: { step: EditStepDto; gen: number } | null;
  /** 効果仮更新を含む要求が飛行中か。 */
  effectsPreviewInFlight: boolean;
  /** 飛行中の効果仮更新要求の通し番号。 */
  effectsPreviewFlyingSeq: number | null;
  /** 効果仮更新世代（確定・取消・別の編集操作で単調増加）。 */
  effectsPreviewGen: number;
  /** 現セッションで 1 回以上 Rust へ効果仮更新を送ったか。 */
  effectsHasPreviewed: boolean;
  /** 効果仮更新が 1 回以上 `RequestQueue` へ直接投入されたか。 */
  effectsQueuedDirect: boolean;
  /** L4 効果欄で未封印の `merge` があるか。 */
  effectsMergePending: boolean;
  /** 実行中・送信待ちの `wrapMaskedLayerForEffects`（同一レイヤーの連打抑止用。M27-2）。 */
  wrapInFlight: { layerId: number; reqSeq: number | null } | null;
  /** `sent(req)` で記録した飛行中 `wrapMaskedLayerForEffects` のタブ遷移要求（`req.seq -> { layerId, tab }`。M27-2）。 */
  wrapFlyingBySeq: Map<number, { layerId: number; tab: FloatingEditorTab }>;
  /** 機械学習推論の単調通し番号（遅延応答・再オープン後の旧応答破棄用。M26 段 4）。 */
  mlSeq: number;
  /** 利用者が明示キャンセルした ML 推論の通し番号。 */
  mlCanceledSeq: number;
  /** 現在実行中の ML 推論が紐づくセッション（閉鎖・切替時の `edit_cancel_ml` 用）。 */
  activeMlSession: string | null;
  /** Rust 側 `SelectionState.sam_session`（基準選択 `S0` スナップショット）が開いているか（M32b-3 H1）。 */
  samSessionActive: boolean;
  /** ステージトーストの自動消去タイマー。 */
  stageToastTimer: ReturnType<typeof setTimeout> | null;
}

/** 未送信の待機プレビューを破棄し、予約済み旧ランナーを世代無効化する（C3・R2-M2）。 */
export function dropPendingPreview(img: ImageRuntime): void {
  img.previewRunnerGen++;
  img.previewScheduled = false;
  if (!img.pendingPreview) return;
  const dropped = img.pendingPreview;
  img.pendingPreview = null;
  dropped.resolve(null);
}

/** 内部直列化キューへ投入する（待機プレビューの破棄や世代更新は呼び出し側で制御する）。 */
export function enqueueSerialRaw<R>(img: ImageRuntime, fn: () => Promise<R>): Promise<R> {
  const prev = img.serialTail;
  const next = prev ? prev.then(fn, fn) : fn();
  const done = next.then(
    () => {
      if (img.serialTail === done) img.serialTail = null;
    },
    () => {
      if (img.serialTail === done) img.serialTail = null;
    },
  );
  img.serialTail = done;
  return next;
}

/**
 * 確定選択操作と `RequestQueue` の IPC を単一 FIFO チェーンへ直列化する（空なら同期発火）。
 * `supersedePreview` が真のときは未送信の待機プレビューを即破棄し世代を進めて、
 * 送信済み in-flight プレビューの完了後に確定操作を送ることで Rust への到達順逆転を防ぐ（C3）。
 */
export function enqueueSerial<R>(
  img: ImageRuntime,
  fn: () => Promise<R>,
  supersedePreview = true,
): Promise<R> {
  if (supersedePreview) {
    img.selectionSeq++;
    dropPendingPreview(img);
  }
  return enqueueSerialRaw(img, fn);
}

/** ポインタドラッグ中の選択仮描画か（多角形のクリック待ちは含まない）。 */
export function isDraggingSelectionDraft(draft: SelectionDraft | null): boolean {
  return draft !== null && draft.kind !== 'polygon';
}

let current: ImageRuntime | null = null;

/** スポイトの問い合わせの番号（最後にクリックした画素の応答だけを使う）。 */
let sampleSeq = 0;

/** 出力ヒストグラムの問い合わせの番号（ノード入力用とは完全に独立。M3）。 */
let outputHistSeq = 0;

/** ノード入力ヒストグラムの問い合わせの番号（出力用とは完全に独立。M3）。 */
let nodeHistSeq = 0;

/** 比較表示の問い合わせの番号（`RequestQueue` とは完全に独立。C1/C2）。 */
let compareSeq = 0;

/** 確定済みマスクのキャンバスオーバーレイ表示問い合わせ番号（M21 段 6）。 */
let nodeMaskSeq = 0;

/** supersede (`null`) 時の短い自動再試行タイマー（最大 3 回）。 */
let outputHistTimer: ReturnType<typeof setTimeout> | null = null;

let nodeHistTimer: ReturnType<typeof setTimeout> | null = null;

/** 同一 (rev, frame, node) の重複送信防止。 */
let nodeHistInFlight: { rev: number; frame: number; node: number } | null = null;

export const HIST_RETRY_MAX = 3;

export const HIST_RETRY_MS = 120;

export function clearOutputHistTimer(): void {
  if (outputHistTimer !== null) {
    clearTimeout(outputHistTimer);
    outputHistTimer = null;
  }
}

export function clearNodeHistTimer(): void {
  if (nodeHistTimer !== null) {
    clearTimeout(nodeHistTimer);
    nodeHistTimer = null;
  }
}

/** タイルの形式の自己点検（dev。VITE_KURA_CHECK=1 のときだけ読み込む）。 */
let tileCheckHook: ((controller: CanvasController, session: string) => void) | null = null;

/** 今のキャンバスの制御（開いていなければ null）。 */
export function editorController(): CanvasController | null {
  return current?.controller ?? null;
}

/** 今のエディタの画像の持ち物（コアが閉じた・開き直したあとは null）。 */
export function live(): ImageRuntime | null {
  return current?.ctx.current() ? current : null;
}

/** 開いていて編集操作を送れる画像の持ち物（セッションがまだなら null）。 */
export function opened(): ImageRuntime | null {
  const img = live();
  return img?.ctx.session() ? img : null;
}

export function setInfo(info: ControllerInfo): void {
  useImageStore.setState({
    zoom: info.zoom,
    ready: info.ready,
    // 仮の画像を置く矩形は、画像が出そろうまでだけ要る
    imageRect: info.ready ? null : info.imageRect,
  });
}

/** 今の出力の大きさ（足す操作の既定値に使う）。 */
export function outputSize(): Bounds | null {
  const v = useImageStore.getState().view;
  return v ? { w: v.fullWidth, h: v.fullHeight } : null;
}

// ===== 描画のツール =====

/** 現在の描画ターゲットがパレット画像か。 */
export function indexedNow(): boolean {
  const s = useImageStore.getState();
  return targetPixelFormat(s.view, s.selectedLayerId) === 'indexed8';
}

/** `finishingRetouch` または保留 FIFO 排出が進行中で、後続要求を単一 FIFO へ保留すべきか（R2-C1/R2-M1）。 */
export function isRetouchGateActive(img: ImageRuntime): boolean {
  return img.finishingRetouch !== null || img.deferredBatches.length > 0 || img.deferredInFlight;
}

export function setCurrentRuntime(img: ImageRuntime): void {
  current = img;
}

export function clearCurrentRuntimeIf(img: ImageRuntime): void {
  if (current === img) current = null;
}

export function nextSampleSeq(): number {
  return ++sampleSeq;
}

export function isSampleSeqCurrent(seq: number): boolean {
  return seq === sampleSeq;
}

export function nextOutputHistSeq(): number {
  return ++outputHistSeq;
}

export function isOutputHistSeqCurrent(seq: number): boolean {
  return seq === outputHistSeq;
}

export function nextNodeHistSeq(): number {
  return ++nodeHistSeq;
}

export function isNodeHistSeqCurrent(seq: number): boolean {
  return seq === nodeHistSeq;
}

export function nextCompareSeq(): number {
  return ++compareSeq;
}

export function isCompareSeqCurrent(seq: number): boolean {
  return seq === compareSeq;
}

export function nextNodeMaskSeq(): number {
  return ++nodeMaskSeq;
}

export function isNodeMaskSeqCurrent(seq: number): boolean {
  return seq === nodeMaskSeq;
}

export function setOutputHistTimer(timer: ReturnType<typeof setTimeout> | null): void {
  outputHistTimer = timer;
}

export function setNodeHistTimer(timer: ReturnType<typeof setTimeout> | null): void {
  nodeHistTimer = timer;
}

export function getNodeHistInFlight(): { rev: number; frame: number; node: number } | null {
  return nodeHistInFlight;
}

export function setNodeHistInFlight(
  value: { rev: number; frame: number; node: number } | null,
): void {
  nodeHistInFlight = value;
}

export function registerTileCheckHook(
  hook: ((controller: CanvasController, session: string) => void) | null,
): void {
  tileCheckHook = hook;
}

export function hasTileCheckHook(): boolean {
  return tileCheckHook !== null;
}

export function invokeTileCheckHook(controller: CanvasController, session: string): void {
  tileCheckHook?.(controller, session);
}
