/**
 * エディタのカーネルの状態と操作（M12 の段 5。M13 の段 6a で画像の部分を `image/imageStore.ts` へ分けた。docs/editing.md
 * §12.8・§12.12、design.md §3.1「画像エディタ」）。
 *
 * - カーネルが持つのは種類によらないもの：セッション・文書・状態・保存・シート・選んだ操作・指摘・結果が確定した編集操作の番号
 *   （`acked`）・応答の来ていない編集操作（`pendingSteps`）・種類（`kind`）。表示（タイル・波形・ズーム・ツール）は種類ごとの
 *   `EditorAdapter` が持ち、カーネルはその関数だけを呼ぶ。画面に出すものは Zustand に置き、要求は `RequestQueue`（1 つだけ出す）。
 *   開くたびにアダプタを作り、閉じたら捨てる（`dispose`）。
 * - 開く（`openEditorAs`）：前のエディタは閉じる。下書きがあれば下書きのシート（段 5b）。同じアイテムの前の保存が終わって
 *   いなければ Rust が拒否するので、開かずに `waiting` で止める（ADR-189）。種類からアダプタを選ぶ関数は
 *   `editorKinds.ts` の `openEditor`。閉じる（`closeEditor`）：必ず `edit_close` を呼ぶ（開いている途中でセッションがまだ
 *   なければ、Rust の開く途中を `edit_cancel_open` で止める）。未保存で閉じるときのシート・保存の流れは `editorSave.ts`。
 *   ライブラリを切り替える・閉じるときも閉じる（App）。
 * - 右パネル（段 5b）：選んだ操作・操作の並びの編集操作（有効・並べ替え・消す・足す）・引数の編集操作（送り方は `paramSend.ts`）・
 *   出力の形式。引数の欄は、送った編集操作の番号（`sendParam` の戻り値）と、結果が確定した番号（`acked`）を比べて手元の値を
 *   やめる。
 * - 応答の来ていない文書の編集操作（送った・ためた編集操作）があれば `pendingSteps`（未保存に数える。閉じる・保存する前に待つ）。
 */

import { create } from 'zustand';

import {
  cancelExportEditPsd,
  cancelOpenEdit,
  closeEdit,
  discardEditDraft,
  type EditChainTargetDto,
  type EditDocDeltaDto,
  type EditDraftDto,
  type EditLayerImportWarningDto,
  type EditNodeDto,
  type EditOpenedDto,
  type EditProblemDto,
  type EditSaveModeDto,
  type EditSelectionDto,
  type EditSourceDto,
  type EditStatusDto,
  type EditStepDto,
  type EditStepResultDto,
  type EditViewDto,
  type EditViewportDto,
  type EditWritableFormatDto,
  type FormatChoice,
  type Issue,
  type JsonValue,
  listEditFormats,
  type OpDescriptor,
  openEdit,
  openEditRecipe,
  type OutputSpec,
  stepEdit,
  viewEdit,
} from '../../ipc/edit';
import type { ItemSummaryDto } from '../../ipc/items';
import type { JobProgress } from '../../ipc/jobs';
import { IpcError, isIpcError } from '../../ipc/result';
import { notify } from '../../stores/noticeStore';
import { useSettingsStore } from '../../stores/settingsStore';
import {
  backboneRepIds,
  findUnitForNode,
  insertionBackboneIndex,
  parseBackboneUnits,
} from './backboneUnits';
import { outputChoice } from './formats';
import { type EditorKind, formatsFor } from './kindTraits';
import { defaultParams, opSpec, type ParamValues } from './opsCatalog';
import {
  addSteps,
  applyPresetSteps,
  enableSteps,
  moveSteps,
  moveToSteps,
  outputSteps,
  type ParamGesture,
  paramSteps,
  paramsSteps,
  removeSteps,
  resetNodeSteps,
  sameChoice,
  whiteBalancePickSteps,
} from './paramSend';
import { type QueuedStep, RequestQueue, type SentRequest } from './requestQueue';

/**
 * エディタの段階。`waiting` は、同じアイテムの前の保存が終わっていないので開いていない間（Rust の `SavePending`。セッションはなく、
 * 「前の保存が終わっていません」のシートを出す。終わる・中止すると開き直す。ADR-189）。
 */
export type EditorPhase = 'closed' | 'opening' | 'waiting' | 'open' | 'error';
export type EditorPanel = 'ops' | 'info';

/** 文書の要約（ノードの並びと、各ノードの要約・出力）。 */
export interface EditorDoc {
  order: number[];
  nodes: Record<number, EditNodeDto>;
  outputs: OutputSpec[];
}

/** 保存の向き。 */
export type SaveMode = 'overwrite' | 'saveAs' | 'revert';

/** 閉じたあとにすること（未保存で閉じるときのシートの続き）。 */
export type AfterClose = 'none' | 'library' | 'window';

/** エディタの上に出すシート（`EditorSheets.tsx`）。 */
export type EditorSheet =
  | { kind: 'draft' }
  /** 前の保存が終わっていない（`waiting` の間。ジョブは jobsStore の表で見る）。 */
  | { kind: 'pendingSave' }
  | { kind: 'unsaved'; then: AfterClose }
  | { kind: 'saveWarnings'; closeAfter: AfterClose | null }
  | { kind: 'saveAs' }
  /** レシピとして保存…（エディタの ▾）・レシピを保存（見本で編集）・プリセットとして保存（M19 段 7）。 */
  | { kind: 'saveRecipe'; closeAfter: AfterClose | null; presetDefaults?: boolean }
  | { kind: 'revert' }
  | { kind: 'versions' }
  | { kind: 'restore'; version: number }
  | { kind: 'saveFailed'; mode: SaveMode; code: string | null; message: string }
  | {
      /** ライブラリから画像レイヤーを追加するピッカー（M22 段 5）。 */
      kind: 'addImageLayer';
      target?: EditChainTargetDto;
      at?: number | null;
    }
  | {
      /** 未保存編集がある状態で「合成済み 1 枚画像として開き直す」ときの確認（M22 段 6）。 */
      kind: 'reopenFlattened';
    }
  | {
      /** 保存が FormatUnavailable で拒否された：書ける形式を選んで、同じ向きで再投入する（M13）。 */
      kind: 'format';
      /** 拒否された保存の向き（上書き・別名。別名は名前つき）。 */
      mode: EditSaveModeDto;
      /** 閉じる前の保存なら、保存が終わってから閉じる。 */
      closeAfter: AfterClose | null;
      /** 書ける形式の一覧（Rust の `edit_formats`。形式の表の順）。 */
      formats: EditWritableFormatDto[];
      /** 代わりの既定（音声は Ogg Vorbis、画像は PNG）。 */
      fallback: string | null;
      /** 書けなかった形式（分からなければ null）。 */
      unavailable: string | null;
    };

/** ジョブの状態。 */
type JobStateDto = JobProgress['state'];

/**
 * アイテムの大きさ（上書き・バージョンに戻すで変わったかを見る）。画像は幅と高さ、音声はフレームとレート（ms の長さは丸めるので、
 * レート変換や 1 ms 未満の切り詰めで前後が同じになる。素材の設定の区間はフレームで持つ）。
 */
export type ItemSize =
  { kind: 'image'; w: number; h: number } | { kind: 'audio'; frames: number; rate: number };

/** 動いている保存のジョブ（ボタンの中の進捗・終わったときの通知）。 */
export interface EditorSave {
  job: number;
  mode: SaveMode;
  /** 投入時の確定したヘッド（このヘッドのままなら、閉じても保存は続く）。 */
  rev: number;
  state: JobStateDto;
  progress: number | null;
  /** 最初の段（予算の確保を含む）から進まない（「エディタを閉じると進みます」）。 */
  slow: boolean;
  /** 別名で保存の名前。 */
  title: string | null;
  /** 投入時のアイテム（今）の大きさ（素材の設定が新しい大きさに合うかを通知する）。 */
  before: ItemSize | null;
  /**
   * 投入時に分かる保存のあとの大きさ（音声。`edit_save` の `lengths`）。null なら、終わってからアイテムの概要で見る
   * （画像）。
   */
  after: ItemSize | null;
  /** 画像の上書き・バージョンに戻すで、出力寸法が変わらない非可逆変形（`SpaceMap::Reset`）により素材設定の確認が必要か（M24 段 4）。 */
  spaceReset?: boolean;
}

/** 失敗（開けなかった・表示できなかった・要求が通らなかった）。 */
export interface EditorFailure {
  kind: 'open' | 'view' | 'request';
  code: string | null;
  message: string;
}

import type { PreAnalysisStep } from '../../ipc/recipes';

/** レシピの見本のモード（M14 段 7。見本の元にレシピを末尾に連結して開いた。アイテムには保存しない）。 */
export interface EditorRecipe {
  id: number;
  name: string;
  description: string;
  /** レシピの結び付け（ノードはエディタの文書の ID）。 */
  bindings: EditRecipeBinding[];
  /** レシピが出力の形式を決めている。 */
  withFormat: boolean;
  /** レシピの事前解析ステップ（無音自動トリムなど。M32a）。 */
  preSteps: PreAnalysisStep[];
  /** レシピに保存したヘッドの rev（開いたとき・レシピを保存したとき）。違えば保存していない変更がある。 */
  savedHead: number | null;
  /** 開いたとき・レシピを保存したときの文書の出力の形式（「元と同じ」は null。見本で形式を変えたかを見る）。 */
  savedFormat: string | null;
}

/** 文書の出力の形式（指定していれば。「元と同じ」は null）。 */
function outputFormatOf(outputs: readonly OutputSpec[] | null | undefined): string | null {
  const f = outputs?.[0]?.format;
  return f && f.type === 'to' ? f.format : null;
}

/** レシピの結び付け（エディタの文書のノード）。 */
export type EditRecipeBinding = NonNullable<EditOpenedDto['recipe']>['bindings'][number];

export interface EditorState {
  phase: EditorPhase;
  /** 開くたびに増える（表示の面をつなぎ直す）。 */
  openId: number;
  /** 開いているエディタの種類（アダプタ・画面の部品・キー・表示メニューを選ぶ）。閉じていれば null。 */
  kind: EditorKind | null;
  item: ItemSummaryDto | null;
  session: string | null;
  source: EditSourceDto | null;
  /**
   * 元のファイルの形式（Rust の `originalFormat`。出力の形式の「元と同じ」が書く形式）。元と違う形式で保存したアイテムでは
   * アイテムの今の拡張子と違う。開き終えるまでは null（`originalFormatOf`）。
   */
  originalFormat: string | null;
  status: EditStatusDto | null;
  doc: EditorDoc;
  failure: EditorFailure | null;
  draft: EditDraftDto | null;
  warnings: Issue[];
  panel: EditorPanel;
  /** 右パネルで選んだ操作（ノード ID）。 */
  selected: number | null;
  /**
   * 何で選んだか（ポインタ・キーでたどった・足した）。音声エディタは、イコライザをポインタで選んだ・足したときだけ
   * スペクトルの面へ替える（↑↓ でたどって通っただけでは替えない。M17 段 5）。
   */
  selectedBy: 'pointer' | 'key' | 'created';
  sheet: EditorSheet | null;
  save: EditorSave | null;
  /** 拒否された編集操作の指摘（引数の欄の下に出す）。 */
  issues: Issue[];
  /** 応答の来ていない文書の編集操作（送った・ためた編集操作）がある（未保存に数える）。 */
  pendingSteps: boolean;
  /** 結果が確定した編集操作の番号（拒否された・失敗した・仮でない結果が届いた。引数の欄が手元の値をやめる）。 */
  acked: number;
  /**
   * この環境で今の出力の形を書けるか（Rust の `edit_formats` の行。開いたとき・設定のシートを閉じたとき・編集操作を含む確定の結果の
   * あと・形式を選ぶシートを出すときに読む）。読めていなければ null で、出力の行は形式の表だけで組む。
   */
  writableFormats: EditWritableFormatDto[] | null;
  /** レシピの見本のモードで開いていれば、そのレシピ。 */
  recipe: EditorRecipe | null;
  /** PSD / 1 コマ Aseprite をレイヤー展開して開いたか（M22 段 6）。 */
  layersUnfolded: boolean;
  /** レイヤー展開時に検出した未対応要素警告（閉じるボタンで UI 非表示にできる。M22 段 6）。 */
  layerImportWarnings: EditLayerImportWarningDto[];
  /** エディタからのレイヤー付き PSD 書き出し実行状態（M22 段 6）。 */
  psdExport: { running: boolean; path: string | null; cancelRequested?: boolean } | null;
  /** 機械学習の選択・背景削除・マスク作り直しを実行中か（M26 段 4。競合操作抑止用）。 */
  mlBusy: boolean;
  /** 3D LUT（.cube）の読み込み・書き出しを実行中か（M33b。競合操作抑止用）。 */
  lutBusy: boolean;
}

const EMPTY_DOC: EditorDoc = { order: [], nodes: {}, outputs: [] };

function closedState(panel: EditorPanel, openId: number): EditorState {
  return {
    phase: 'closed',
    openId,
    kind: null,
    item: null,
    session: null,
    source: null,
    originalFormat: null,
    status: null,
    doc: EMPTY_DOC,
    failure: null,
    draft: null,
    warnings: [],
    panel,
    selected: null,
    selectedBy: 'pointer',
    sheet: null,
    save: null,
    issues: [],
    pendingSteps: false,
    acked: 0,
    writableFormats: null,
    recipe: null,
    layersUnfolded: false,
    layerImportWarnings: [],
    psdExport: null,
    mlBusy: false,
    lutBusy: false,
  };
}

export const useEditorStore = create<EditorState>(() => closedState('ops', 0));

// ===== 種類ごとの関数 =====

/** 表示が出たときに添えるもの。 */
export interface EditorViewInfo {
  /** その結果の要求の通し番号。 */
  seq: number;
  /** その要求に添えた表示の要求。 */
  viewport: EditViewportDto;
  /** 結果が仮の値（preview）を含むか。 */
  provisional: boolean;
  /** この結果で新規作成されたノード ID 列（レイヤー選択の優先追従に使う。M22 段 5）。 */
  created?: readonly number[];
}

/**
 * 種類ごとの違い（画像・音声。開くたびに作り、閉じたら捨てる）。カーネルは文書・状態・保存を持ち、表示はアダプタが持つ。
 *
 * 呼ぶ順：作る（`EditorAdapterFactory`）→ `begin`（開き始め。応答の前）→ `initialViewport`（開く要求）→ `opened`
 * （セッションが届いた）→ 結果ごとに `onRejected`（拒否された編集操作があれば）→ `applyView`（表示が出た）か `onFailed`（表示
 * できなかった）→ `settle`（必ず最後。文書の差分を適用したあと）。要求そのものが通らなければ `onFailed` だけ。閉じる・
 * 開き直すと `dispose`。`Tag` は編集操作に付けるマーク（画像は仮のストローク）。
 */
export interface EditorAdapter<Tag = unknown> {
  /** 開き始め（カーネルの状態を「開いている途中」にしたあと。仮の表示を置く）。 */
  begin?(): void;
  /** 開く要求に添える表示の要求（ウインドウの大きさから見積もる）。 */
  initialViewport(): EditViewportDto;
  /** 開いた（セッション・元の大きさ）。 */
  opened(opened: EditOpenedDto): void;
  /** 今の表示の要求（編集操作・表示の要求に添える）。 */
  viewport(): EditViewportDto;
  /** 要求を送った（仮のストロークに通し番号を付ける）。 */
  sent?(req: SentRequest<Tag>): void;
  /** 編集操作が拒否された（`index` は要求の中の編集操作の位置）。 */
  onRejected(seq: number, index: number): void;
  /** 表示が出た。 */
  applyView(view: EditViewDto, info: EditorViewInfo): void;
  /** 結果に添えられた選択範囲の状態を反映する（M21 段 5）。 */
  applySelection?(
    selection: EditSelectionDto | null,
    info: { seq: number; hadSteps: boolean },
  ): void;
  /** 表示できなかった・要求が通らなかった。 */
  onFailed(seq: number): void;
  /** 表示が新しい要求に取って代わられた（適用した編集操作は残る）。 */
  onSuperseded?(seq: number): void;
  /** 結果を受け終えた（`doc` は差分を適用したあとの文書）。 */
  settle(doc: EditorDoc): void;
  /** 編集操作を送る前（切り抜きの途中ならやめる）。`EditorAdapterContext.send` では呼ばない。 */
  beforeSteps?(): void;
  /**
   * 終了待機中ストリーム（`finishingRetouch`）や保留 FIFO 排出中に届いた後続ステップ群を到着順 FIFO へ保留する。
   * `true` を返した場合はアダプタ側で保留済み（`RequestQueue` へ直接積まない）。
   */
  deferSteps?(steps: QueuedStep<Tag>[], options?: StepSendOptions): boolean;
  /** アダプタ側 FIFO に保留中のステップがあるか（`pendingSteps` 整合用）。 */
  hasDeferredSteps?(pred?: (step: EditStepDto) => boolean): boolean;
  /** アダプタ側 FIFO で確実に `RequestQueue.push` される未送出バッチ数（楽観チケット下界算出用。R3-m1）。 */
  deferredPushCount?(): number;
  /** 取り消す・やり直すを止めている（描いている途中）。 */
  busy?(): boolean;
  /** 取り消す・やり直すを統合履歴（`unifiedUndo` / `unifiedRedo`）へ送るか（画像エディタ M21 段 5）。 */
  unifiedHistory?: boolean;
  /** `edit_step` / `edit_view` の IPC をアダプタ側の直列化キューへ通す（確定選択操作との追い越し防止）。 */
  runSerialized?<R>(fn: () => Promise<R>, options?: { supersedePreview?: boolean }): Promise<R>;
  /** 足す操作の引数の既定値（`atEnd` は末尾に足すか）。なければ `defaultParams(desc, null)`。 */
  newParams?(desc: OpDescriptor, atEnd: boolean): ParamValues;
  /** 捨てる（`closing` は閉じたか。偽なら別のアイテムを開き直した）。 */
  dispose(closing: boolean): void;
}

/** 編集操作を送る際のオプション（作成ノード選択・保留ゲート素通り）。 */
export interface StepSendOptions {
  selectCreated?: boolean;
  selectCreatedOp?: string | null;
  /** `deferSteps` 保留ゲートを素通りさせる（終了待機中ストリーム自身の確定・エラー掃除・FIFO 排出専用）。 */
  bypassGate?: boolean;
}

/** アダプタからカーネルを呼ぶ API（開いたエディタ 1 つ分。閉じた・開き直したあとは何もしない）。 */
export interface EditorAdapterContext<Tag = unknown> {
  /** このエディタが今のものか。 */
  current(): boolean;
  /** セッション（開くまで・閉じたあとは null）。 */
  session(): string | null;
  /** 表示を要求する（前に送ったものと同じなら送らない。`force` なら同じでも送る：バックグラウンド処理を進める再要求）。 */
  requestView(viewport: EditViewportDto, force?: boolean): void;
  /** 編集操作を送る（先に `beforeSteps`）。送れなければ false。`selectCreated` なら足したノードを選ぶ（`selectCreatedOp` 指定時は該当操作ノード優先）。 */
  push(
    steps: QueuedStep<Tag>[],
    options?: { selectCreated?: boolean; selectCreatedOp?: string | null },
  ): boolean;
  /** 編集操作を送る（`beforeSteps` を呼ばない。切り抜きの仮の値を出す・捨てるとき）。送れなければ false。 */
  send(steps: QueuedStep<Tag>[], options?: StepSendOptions): boolean;
  /** `RequestQueue` に投入された編集操作の通し番号（保留中バッチ下界を含む。`acked` と比較して楽観表示を解除する）。 */
  pushedCount(): number;
  /** アダプタ側の保留状態変化に合わせて `pendingSteps` を即時再同期する（`finishingRetouch` 遷移用）。 */
  syncPending(): void;
  /** 機械学習の推論実行状態をカーネルストアへ同期する（保存・ショートカット・右パネルの競合抑止用。M26 段 4）。 */
  setMlBusy(busy: boolean): void;
  /** キュー外 IPC（`edit_ml_remove_background` / `edit_ml_regenerate_mask`）が返した確定ステップ結果をカーネルストア・アダプタへ一括反映する。 */
  applyExternalResult(
    result: EditStepResultDto,
    viewport: EditViewportDto,
    options?: { selectCreated?: boolean; selectCreatedOp?: string | null },
  ): void;
}

/** 種類ごとのアダプタの作り方。 */
export interface EditorAdapterFactory<Tag = unknown> {
  kind: EditorKind;
  create(item: ItemSummaryDto, ctx: EditorAdapterContext<Tag>): EditorAdapter<Tag>;
}

// ===== 純粋な関数 =====

/** 文書の差分を適用する（`base` が null なら全体。変わっていなければ同じものを返す）。 */
export function applyDocDelta(doc: EditorDoc, delta: EditDocDeltaDto): EditorDoc {
  const sameOrder =
    delta.order.length === doc.order.length && delta.order.every((id, i) => doc.order[i] === id);
  if (delta.base !== null && delta.nodes.length === 0 && sameOrder && !delta.outputs) return doc;
  const known: Record<number, EditNodeDto> = delta.base === null ? {} : { ...doc.nodes };
  for (const n of delta.nodes) known[n.id] = n;
  const nodes: Record<number, EditNodeDto> = {};
  for (const id of delta.order) {
    const n = known[id];
    if (n) nodes[id] = n;
  }
  return { order: [...delta.order], nodes, outputs: delta.outputs ?? doc.outputs };
}

/**
 * 保存していない変更があるか（閉じるときに確認する）。応答の来ていない文書の編集操作（送った・ためた編集操作）も数える。保存のジョブが
 * 今のヘッドを保存している途中なら、閉じても保存は続くので含めない（一時停止中も、閉じたあとにカプセルから再開できるので含めない）。
 */
export function hasUnsavedChanges(
  s: Pick<EditorState, 'status' | 'save'> & {
    pendingSteps?: boolean;
    recipe?: EditorRecipe | null;
  },
): boolean {
  if (s.pendingSteps) return true;
  const st = s.status;
  // レシピの見本：レシピに保存した先頭から変わっていれば未保存（アイテムの保存とは関係しない）
  if (s.recipe) return !!st && st.head !== s.recipe.savedHead;
  if (!st?.dirty) return false;
  const save = s.save;
  return !(
    save &&
    save.mode === 'overwrite' &&
    save.rev === st.head &&
    save.state !== 'failed' &&
    save.state !== 'canceled'
  );
}

/**
 * 元のファイルの形式（出力の形式の「元と同じ」が書く形式）：Rust の `originalFormat`。開き終える前（まだ分からない）だけ、
 * アイテムの今の拡張子から推す。`source.format` は画素の形式（rgba8 など）で、ファイルの形式ではない。アイテムの今の形式
 * （保存したあとの拡張子・上部の「PNG」）の意味では `item.ext` を使う。
 */
export function originalFormatOf(
  s: Pick<EditorState, 'item'> & Partial<Pick<EditorState, 'originalFormat'>>,
): string | null {
  return s.originalFormat ?? formatsFor(s.item)?.formatOfExt(s.item?.ext) ?? null;
}

/**
 * 保存（上書き）できるか：開いていて、保存の途中でなく（一時停止中を含む）、保存していない変更がある（応答の来ていない編集操作も）か、
 * 元の形式に書けず形式を変えて保存するとき（ボタン・⌘S・ファイル › 保存）。
 */
export function canSaveEditor(
  s: Pick<EditorState, 'phase' | 'save' | 'status' | 'pendingSteps' | 'doc' | 'item'> &
    Partial<Pick<EditorState, 'originalFormat' | 'recipe' | 'mlBusy' | 'lutBusy'>>,
): boolean {
  // レシピの見本はアイテムに保存しない（⌘S・保存はレシピを保存のシート）
  if (s.recipe) return false;
  if (s.phase !== 'open' || s.save || !s.status || s.mlBusy || s.lutBusy) return false;
  if (s.status.dirty || s.pendingSteps) return true;
  const formats = formatsFor(s.item);
  if (!formats) return false;
  return formats.effectiveFormat(outputChoice(s.doc.outputs), originalFormatOf(s)).forced;
}

/** 文書を変える編集操作か（まとめを閉じる・仮の値の編集操作・ストリーミング仮描画は文書を変えない）。 */
export function isDocStep(step: EditStepDto): boolean {
  if (
    step.type === 'seal' ||
    step.type === 'preview' ||
    step.type === 'cancelPreview' ||
    step.type === 'paintStream'
  ) {
    return false;
  }
  if (
    (step.type === 'setLayerTransform' ||
      step.type === 'setLayerBlend' ||
      step.type === 'updateTextLayer' ||
      step.type === 'updateShapeLayer' ||
      step.type === 'setLayerEffects') &&
    step.commitMode === 'preview'
  ) {
    return false;
  }
  if (step.type === 'handle' && step.mode === 'preview') {
    return false;
  }
  return true;
}

/** 失敗の内容（IPC のエラーは code つき）。 */
export function failureOf(kind: EditorFailure['kind'], error: unknown): EditorFailure {
  if (error instanceof IpcError) return { kind, code: error.code, message: error.message };
  return { kind, code: null, message: error instanceof Error ? error.message : String(error) };
}

function problemFailure(kind: EditorFailure['kind'], p: EditProblemDto): EditorFailure {
  return { kind, code: p.code, message: p.message };
}

// ===== React の外の持ち物 =====

interface Runtime {
  token: number;
  /** 開いたアイテム（開いている途中に閉じたら、これで Rust の開く途中を止める）。 */
  itemId: number;
  session: string | null;
  adapter: EditorAdapter;
  queue: RequestQueue | null;
  returnFocus: HTMLElement | null;
  /** 続けて `superseded` になった数（再要求を繰り返さない）。 */
  superseded: number;
  /** 次に足したノードを選ぶ（「操作を追加」・切り抜きの確定・選択適用）。 */
  selectCreated: boolean;
  /** `selectCreated` 時に優先して選ぶ操作 ID（マスク付き調整では `layer.blend` ではなく調整本体を選ぶ）。 */
  selectCreatedOp: string | null;
  /** 書ける形式の要求の番号（最新の要求の応答だけを使う）。 */
  formatsAsked: number;
}

/** 結果を受けたあとに呼ぶもの（保存の流れ。`hadSteps` は編集操作を含む要求の結果か）。 */
type ResultHook = (result: EditStepResultDto, hadSteps: boolean) => void;
const resultHooks = new Set<ResultHook>();

/** 結果を受けたあとに呼ぶものを足す（戻り値で外す）。 */
export function onEditorResult(hook: ResultHook): () => void {
  resultHooks.add(hook);
  return () => {
    resultHooks.delete(hook);
  };
}

/** `superseded` のあとに表示を再要求する回数の上限（続けて取って代わられたら、次の操作を待つ）。 */
const SUPERSEDED_RETRIES = 2;

let runtime: Runtime | null = null;
let openToken = 0;
/**
 * 応答の来ていない開く途中の中止（`edit_cancel_open`）。次の `edit_open` はこれを待ってから送る（中止が遅れて届くと、同じ
 * アイテムを開き直した新しい開く途中を止めてしまうため）。
 */
let pendingCancel: Promise<void> | null = null;
/** 最後に開いた種類の関数（開き直すときに使う）。 */
let lastFactory: EditorAdapterFactory | null = null;
/** 最後に開いたレシピの見本のレシピ（開き直すときに同じモードで開く）。 */
let lastRecipe: number | null = null;

/** 書ける形式の行が同じか（変わるのは書けるかとツールだけ。同じなら行を差し替えず、編集操作のたびに描き直さない）。 */
function sameWritable(
  a: readonly EditWritableFormatDto[] | null,
  b: readonly EditWritableFormatDto[],
): boolean {
  return (
    a !== null &&
    a.length === b.length &&
    a.every((row, i) => {
      const other = b[i];
      return (
        row.format === other?.format &&
        row.available === other.available &&
        row.missingTool === other.missingTool
      );
    })
  );
}

/**
 * この環境で今の出力の形を書けるか（`edit_formats`）を読む（最新の要求の応答だけを、そのエディタが今のものなら置く。読めな
 * ければ今の値のまま：開いたときは null で、出力の行は形式の表だけ）。呼び出し側は待たない。開く・閉じるの流れを止めないよう、
 * エラーはここで飲む。
 */
async function readWritableFormats(rt: Runtime): Promise<void> {
  const session = rt.session;
  if (!session) return;
  const asked = ++rt.formatsAsked;
  try {
    const list = await listEditFormats(session);
    if (runtime !== rt || rt.formatsAsked !== asked) return;
    if (!sameWritable(useEditorStore.getState().writableFormats, list.formats)) {
      useEditorStore.setState({ writableFormats: list.formats });
    }
  } catch {
    // 読めない：形式の表だけで組む（保存のときに拒否されたら、形式を選ぶシートが読み直す）
  }
}

// 設定のシート（外部ツールの場所）を閉じたら、開いているエディタの書ける形式を読み直す（ffmpeg を指定した・外したあと）
useSettingsStore.subscribe((now, before) => {
  if (before.open && !now.open && runtime && useEditorStore.getState().phase === 'open') {
    void readWritableFormats(runtime);
  }
});

function activeElement(): HTMLElement | null {
  return typeof document !== 'undefined' && document.activeElement instanceof HTMLElement
    ? document.activeElement
    : null;
}

function disposeRuntime(
  rt: Runtime,
  closing: boolean,
  discardDraftOf: number | null = null,
): Promise<void> {
  rt.queue?.close();
  rt.adapter.dispose(closing);
  if (!rt.session) {
    // 開いている途中（edit_open がまだ返らない）：閉じるなら Rust の開く途中を止める（直接読めない形式の長い音声の作業用の
    // ファイルを最後まで書かせない）。止められた edit_open の Conflict は openEditorAs が捨てる。ほかを開くときは、次の
    // edit_open が前のエディタを止めるので送らない。開けなかった（失敗のカード）あとは止めるものがない（閉じるときの
    // ストアはまだこのエディタの状態）
    const opening = useEditorStore.getState().phase === 'opening';
    return closing && opening ? cancelOpening(rt.itemId) : Promise.resolve();
  }
  return (
    closeEdit(rt.session)
      // 閉じるときに待っている下書きを置くので、捨てるのは閉じ終えてから
      .then(() => (discardDraftOf !== null ? discardEditDraft(discardDraftOf) : false))
      .then(
        () => undefined,
        (error: unknown) => console.warn('エディタを閉じられませんでした', error),
      )
  );
}

/** 開く途中のエディタを止める（応答まで `pendingCancel` に置く）。 */
function cancelOpening(itemId: number): Promise<void> {
  const canceling = cancelOpenEdit(itemId).then(
    () => undefined,
    (error: unknown) => console.warn('開く途中のエディタを止められませんでした', error),
  );
  pendingCancel = canceling;
  void canceling.then(() => {
    if (pendingCancel === canceling) pendingCancel = null;
  });
  return canceling;
}

/** アダプタからカーネルを呼ぶ API を作る（`rt` が今のものでなければ何もしない）。 */
function contextFor<Tag>(holder: { rt: Runtime | null }): EditorAdapterContext<Tag> {
  const live = (): Runtime | null => {
    const rt = holder.rt;
    return rt !== null && runtime === rt ? rt : null;
  };
  return {
    current: () => live() !== null,
    session: () => live()?.session ?? null,
    requestView: (viewport, force = false) => {
      live()?.queue?.view(viewport, force);
    },
    push: (steps, options = {}) => {
      const rt = live();
      if (!rt?.queue) return false;
      return pushSteps(steps as QueuedStep<unknown>[], options);
    },
    send: (steps, options = {}) => {
      const rt = live();
      if (!rt?.queue || steps.length === 0) return false;
      queueSteps(rt, steps as QueuedStep<unknown>[], options);
      return true;
    },
    pushedCount: () => {
      const rt = live();
      return rt ? pushedTicket(rt) : 0;
    },
    syncPending: () => {
      const rt = live();
      if (!rt) return;
      const pending = pendingOf(rt);
      if (useEditorStore.getState().pendingSteps !== pending) {
        useEditorStore.setState({ pendingSteps: pending });
      }
    },
    setMlBusy: (busy) => {
      if (!live()) return;
      if (useEditorStore.getState().mlBusy !== busy) {
        useEditorStore.setState({ mlBusy: busy });
      }
    },
    applyExternalResult: (result, viewport, options = {}) => {
      const rt = live();
      if (!rt) return;
      const seq = rt.queue?.nextExternalSeq() ?? 0;
      if (rt.queue && !rt.queue.busy) rt.queue.assumeSent(viewport);
      if (options.selectCreated) {
        rt.selectCreated = true;
        rt.selectCreatedOp = options.selectCreatedOp ?? null;
      }
      applyResult(rt, result, seq, viewport, true, rt.queue?.pushedCount ?? null);
      // 作成ノードが空だった場合に後続の通常ステップへ selectCreated が漏れないよう確実に消費する
      if (options.selectCreated) {
        rt.selectCreated = false;
        rt.selectCreatedOp = null;
      }
    },
  };
}

/** 今開いているエディタの表示範囲（閉じていれば null）。 */
export function currentEditorViewport(): EditViewportDto | null {
  return runtime?.adapter.viewport() ?? null;
}

/** 今開いているエディタの送信済み通し番号（`RequestQueue.pushedCount`。閉じていれば null）。 */
export function currentEditorPushedCount(): number | null {
  return runtime?.queue?.pushedCount ?? null;
}

/** 外部コマンド（3D LUT 読込等）の結果を現セッションへ反映する（M33b）。 */
export function applyEditorExternalResult(
  session: string,
  result: EditStepResultDto,
  viewport: EditViewportDto,
  options: { selectCreated?: boolean; selectCreatedOp?: string | null; upto?: number | null } = {},
): void {
  const rt = runtime;
  if (!rt || useEditorStore.getState().session !== session) return;
  const seq = rt.queue?.nextExternalSeq() ?? 0;
  if (rt.queue && !rt.queue.busy) rt.queue.assumeSent(viewport);
  if (options.selectCreated) {
    rt.selectCreated = true;
    rt.selectCreatedOp = options.selectCreatedOp ?? null;
  }
  const upto = options.upto !== undefined ? options.upto : (rt.queue?.pushedCount ?? null);
  applyResult(rt, result, seq, viewport, true, upto);
  if (options.selectCreated) {
    rt.selectCreated = false;
    rt.selectCreatedOp = null;
  }
}

/** エディタを開く（種類の関数 `factory` で。前のエディタは閉じる）。 */
export async function openEditorAs<Tag>(
  factory: EditorAdapterFactory<Tag>,
  item: ItemSummaryDto,
  options: { fromDraft?: boolean; recipe?: number | null; flattenLayers?: boolean } = {},
): Promise<void> {
  lastFactory = factory as EditorAdapterFactory;
  lastRecipe = options.recipe ?? null;
  const recipeId = lastRecipe;
  const previous = runtime;
  const returnFocus = previous?.returnFocus ?? activeElement();
  if (previous) void disposeRuntime(previous, false);
  const token = ++openToken;
  const holder: { rt: Runtime | null } = { rt: null };
  const adapter = factory.create(item, contextFor<Tag>(holder)) as EditorAdapter;
  const rt: Runtime = {
    token,
    itemId: item.id,
    session: null,
    adapter,
    queue: null,
    returnFocus,
    superseded: 0,
    selectCreated: false,
    selectCreatedOp: null,
    formatsAsked: 0,
  };
  holder.rt = rt;
  runtime = rt;
  const panel = useEditorStore.getState().panel;
  useEditorStore.setState({
    ...closedState(panel, token),
    phase: 'opening',
    kind: factory.kind,
    item,
  });
  adapter.begin?.();
  const viewport = adapter.initialViewport();
  try {
    if (pendingCancel) {
      await pendingCancel;
      if (runtime !== rt) return;
    }
    const opened =
      recipeId === null
        ? options.flattenLayers !== undefined
          ? await openEdit(item.id, viewport, options.fromDraft ?? null, options.flattenLayers)
          : await openEdit(item.id, viewport, options.fromDraft ?? null)
        : await openEditRecipe(item.id, viewport, recipeId);
    if (runtime !== rt) {
      // 閉じた・替えたあとに開き終えた（開く途中の中止が間に合わなかった）
      closeEdit(opened.session).catch(() => undefined);
      return;
    }
    rt.session = opened.session;
    adapter.opened(opened);
    rt.queue = new RequestQueue(
      {
        step: (steps, vp) =>
          adapter.runSerialized
            ? adapter.runSerialized(() => stepEdit(opened.session, steps, vp), {
                supersedePreview: true,
              })
            : stepEdit(opened.session, steps, vp),
        view: (vp) =>
          adapter.runSerialized
            ? adapter.runSerialized(() => viewEdit(opened.session, vp), {
                supersedePreview: false,
              })
            : viewEdit(opened.session, vp),
      },
      {
        sent: (req) => adapter.sent?.(req),
        done: (req, result) => {
          if (runtime === rt) {
            applyResult(rt, result, req.seq, req.viewport, req.steps.length > 0, req.upto);
          }
        },
        error: (req, error) => {
          if (runtime === rt) requestFailed(rt, req, error);
        },
      },
    );
    rt.queue.assumeSent(viewport);
    useEditorStore.setState({
      phase: 'open',
      session: opened.session,
      source: opened.source,
      originalFormat: opened.originalFormat,
      draft: opened.draft,
      // 下書きがあれば、捨てるか下書きから開くかを聞く（下書きから開いたあとは聞かない。レシピの見本は下書きを持たない）
      sheet:
        opened.draft.exists && !opened.draft.opened && !opened.recipe ? { kind: 'draft' } : null,
      recipe: opened.recipe
        ? {
            id: opened.recipe.id,
            name: opened.recipe.name,
            description: opened.recipe.description,
            bindings: opened.recipe.bindings,
            withFormat: opened.recipe.withFormat,
            preSteps: opened.recipe.preSteps,
            savedHead: opened.result.status.head,
            savedFormat: outputFormatOf(opened.result.doc.outputs),
          }
        : null,
      layersUnfolded: opened.layersUnfolded ?? false,
      layerImportWarnings: opened.layerImportWarnings ?? [],
      psdExport: null,
    });
    applyResult(rt, opened.result, 0, viewport, false, null);
    // 開いたあとの実際の大きさ・倍率で再要求する（見積もりと同じなら送らない）
    rt.queue.view(adapter.viewport());
    // この環境で書ける形式（右パネルの出力の行が、書けない形式を押せなくする）
    void readWritableFormats(rt);
  } catch (error) {
    // 閉じた・替えたあとの失敗（開く途中の中止で返った Conflict を含む）は出さない
    if (runtime !== rt) return;
    if (isIpcError(error, 'SavePending')) {
      // 前の保存が終わっていない：開かずにシートで止める（セッションがないので編集操作は届かない。終わったら editorSave が開き直す）
      useEditorStore.setState({ phase: 'waiting', sheet: { kind: 'pendingSave' } });
      return;
    }
    useEditorStore.setState({ phase: 'error', failure: failureOf('open', error) });
  }
}

/** 同じ種類の関数で開き直す（バージョンに戻したあと・下書きから開く・合成済み 1 枚画像として開き直す。開いたことがなければ何もしない）。 */
export function reopenEditorWith(
  item: ItemSummaryDto,
  options: { fromDraft?: boolean; flattenLayers?: boolean } = {},
): Promise<void> {
  // レシピの見本は同じレシピで開き直す
  return lastFactory
    ? openEditorAs(lastFactory, item, { ...options, recipe: lastRecipe })
    : Promise.resolve();
}

/** PSD 未対応要素バナーを閉じる（文書自体は変えない）。 */
export function dismissLayerImportWarnings(): void {
  if (useEditorStore.getState().layerImportWarnings.length > 0) {
    useEditorStore.setState({ layerImportWarnings: [] });
  }
}

/** 開き直す（失敗のあと・Rust がセッションを閉じたあと）。 */
export function reopenEditor(): void {
  const item = useEditorStore.getState().item;
  if (item) void reopenEditorWith(item);
}

/**
 * エディタを閉じる（必ず `edit_close` を呼ぶ。開いている途中なら `edit_cancel_open` で開く途中を止める。未保存かは確認しない：
 * 確認するのは `requestCloseEditor`）。`discardDraft` なら閉じ終えてから下書きを捨てる（「保存しない」）。
 */
export function closeEditor(options: { discardDraft?: boolean } = {}): Promise<void> {
  const rt = runtime;
  runtime = null;
  openToken++;
  const s = useEditorStore.getState();
  if (!rt && s.phase === 'closed') return Promise.resolve();
  const closing = rt
    ? // レシピの見本は見本のアイテムの下書きに触れない
      disposeRuntime(rt, true, options.discardDraft && s.item && !s.recipe ? s.item.id : null)
    : Promise.resolve();
  useEditorStore.setState(closedState(s.panel, s.openId));
  const focus = rt?.returnFocus;
  if (focus && focus.isConnected) focus.focus();
  return closing;
}

/** 楽観 UI 待機用の現在チケット番号（`RequestQueue.pushedCount` ＋ 確実に後送される保留バッチ数）。 */
function pushedTicket(rt: Runtime): number {
  return (rt.queue?.pushedCount ?? 0) + (rt.adapter.deferredPushCount?.() ?? 0);
}

/** 応答の来ていない文書の編集操作があるか（ストアに合わせる）。 */
function pendingOf(rt: Runtime): boolean {
  return (
    (rt.queue?.holds(isDocStep) ?? false) || (rt.adapter.hasDeferredSteps?.(isDocStep) ?? false)
  );
}

/** 編集操作と表示の結果を受ける（`hadSteps` は編集操作を含む要求の結果か、`upto` はその要求に入れた編集操作の番号の上限）。 */
function applyResult(
  rt: Runtime,
  result: EditStepResultDto,
  seq: number,
  viewport: EditViewportDto,
  hadSteps: boolean,
  upto: number | null,
): void {
  const s = useEditorStore.getState();
  const doc = applyDocDelta(s.doc, result.doc);
  const patch: Partial<EditorState> = { status: result.status, doc };
  // 当該応答に対する selectCreated / selectCreatedOp を onRejected / settle より前に確定・消費する
  // （onRejected / settle 内で次バッチが新しく設定する selectCreated を誤消去しない。R3-M1）
  const selectCreated = hadSteps && rt.selectCreated;
  const preferredOp = selectCreated ? rt.selectCreatedOp : null;
  if (selectCreated && (result.created.length > 0 || result.rejected)) {
    rt.selectCreated = false;
    rt.selectCreatedOp = null;
  }
  // 拒否された・仮でない結果が届いたら、その要求までの編集操作の結果は確定（引数の欄は手元の値をやめて文書の値を出す）
  if (
    hadSteps &&
    upto !== null &&
    upto > s.acked &&
    (result.rejected || !result.status.provisional)
  ) {
    patch.acked = upto;
  }
  for (const n of result.notices) notify(n);
  if (result.rejected) {
    rt.adapter.onRejected(seq, result.rejected.index);
    notify(result.rejected.problem.message);
  }
  // 指摘は編集操作を送るたびに替える（表示だけの要求では消さない）
  if (hadSteps) patch.issues = result.rejected?.problem.issues ?? [];
  // 選んだ操作：足したノードを選ぶ・消えたら外す
  let selected = s.selected;
  if (selectCreated && result.created.length > 0) {
    let matched: number | undefined;
    if (preferredOp !== null) {
      const revCreated = [...result.created].reverse();
      matched = revCreated.find((id) => doc.nodes[id]?.op === preferredOp);
      if (matched === undefined) {
        // 実 Rust の apply_selection_adjust は created = [blend_id] を返すため、layer.blend の inputs[1] から調整本体ノードを引く
        for (const id of revCreated) {
          const node = doc.nodes[id];
          if (node?.op !== 'layer.blend') continue;
          const topRef = node.inputs[1];
          if (topRef?.from === 'node' && doc.nodes[topRef.id]?.op === preferredOp) {
            matched = topRef.id;
            break;
          }
        }
      }
    }
    selected = matched ?? result.created[result.created.length - 1] ?? selected;
  }
  if (selected !== null && !doc.order.includes(selected)) selected = null;
  if (selected !== s.selected) {
    patch.selected = selected;
    patch.selectedBy = 'created';
  }
  const outcome = result.view;
  if (outcome.type !== 'superseded') rt.superseded = 0;
  if (outcome.type === 'shown') {
    rt.adapter.applyView(outcome.view, {
      seq,
      viewport,
      provisional: result.status.provisional,
      created: hadSteps ? result.created : [],
    });
    patch.warnings = outcome.view.warnings;
    if (s.failure?.kind !== 'open') patch.failure = null;
  } else if (outcome.type === 'superseded') {
    rt.adapter.onSuperseded?.(seq);
    // 適用した編集操作は残る。新しい要求の結果を待つ（出していなければ表示を再要求する）
    rt.superseded++;
    if (rt.superseded <= SUPERSEDED_RETRIES) rt.queue?.view(rt.adapter.viewport(), true);
  } else {
    rt.adapter.onFailed(seq);
    patch.failure = problemFailure('view', outcome.problem);
  }
  rt.adapter.applySelection?.(result.selection, { seq, hadSteps });
  rt.adapter.settle(doc);
  // onRejected / settle 内で sendStreamFinish や保留 FIFO が新規投入した編集操作を取りこぼさないよう、ここで再計算する（R3-M2）
  patch.pendingSteps = pendingOf(rt);
  useEditorStore.setState(patch);
  for (const hook of resultHooks) hook(result, hadSteps);
  // 編集操作で出力の形（レート・チャンネル数・大きさ）が変わると、書ける形式も変わる。確定の結果だけを見る（Rust は確定したヘッドで
  // 応答する）。続けて編集操作を送っている間は読まない（最後の結果のあとに読む。編集操作とロックを競らない）
  if (hadSteps && !result.status.provisional && !pendingOf(rt)) void readWritableFormats(rt);
}

function requestFailed(rt: Runtime, req: SentRequest<unknown>, error: unknown): void {
  rt.adapter.onFailed(req.seq);
  const s = useEditorStore.getState();
  useEditorStore.setState({
    failure: failureOf('request', error),
    pendingSteps: pendingOf(rt),
    // 届かなかった編集操作の結果も確定（引数の欄は文書の値に戻す）
    ...(req.steps.length > 0 && req.upto > s.acked ? { acked: req.upto } : {}),
  });
  // 編集操作の結果のあとに読まずにいた分（続けて編集操作を送っていた）を、最後の編集操作が届かなかったときに読む
  if (req.steps.length > 0 && !pendingOf(rt)) void readWritableFormats(rt);
}

/** 編集操作をためて送り、応答の来ていない文書の編集操作があるかをストアに合わせる。 */
function queueSteps(
  rt: Runtime,
  steps: QueuedStep<unknown>[],
  options: StepSendOptions = {},
): void {
  if (!rt.queue || steps.length === 0) return;
  if (!options.bypassGate && rt.adapter.deferSteps?.(steps, options)) {
    const pending = pendingOf(rt);
    if (useEditorStore.getState().pendingSteps !== pending) {
      useEditorStore.setState({ pendingSteps: pending });
    }
    return;
  }
  if (options.selectCreated) {
    rt.selectCreated = true;
    rt.selectCreatedOp = options.selectCreatedOp ?? null;
  }
  rt.queue.push(steps, rt.adapter.viewport());
  const pending = pendingOf(rt);
  if (useEditorStore.getState().pendingSteps !== pending) {
    useEditorStore.setState({ pendingSteps: pending });
  }
}

/** 編集操作を送る（開いていなければ false）。先にアダプタの片付け（切り抜きの途中なら、切り抜きをやめて仮の値を捨てる）。 */
function pushSteps(steps: QueuedStep<unknown>[], options: StepSendOptions = {}): boolean {
  const rt = runtime;
  const s = useEditorStore.getState();
  if (!rt?.queue || s.mlBusy || s.lutBusy) return false;
  rt.adapter.beforeSteps?.();
  queueSteps(rt, steps, options);
  return true;
}

/** 編集操作を送る（右パネル・保存の流れから。`selectCreated` なら足したノードを選ぶ）。開いていなければ false。 */
export function pushEditorSteps(
  steps: EditStepDto[],
  options: { selectCreated?: boolean } = {},
): boolean {
  const rt = runtime;
  const s = useEditorStore.getState();
  if (!rt?.queue || steps.length === 0 || s.mlBusy || s.lutBusy) return false;
  return pushSteps(
    steps.map((step) => ({ step })),
    options,
  );
}

/** 状態を取り直す（保存のジョブのイベントのあと。同じビューポートでも要求する）。 */
export function refreshEditorView(): void {
  const rt = runtime;
  rt?.queue?.view(rt.adapter.viewport(), true);
}

/** 今のセッション（開いていなければ null）。 */
export function editorSession(): string | null {
  return runtime?.session ?? null;
}

/** 応答の来ていない編集操作（送った・ためた編集操作）の結果が届くのを待つ（閉じたら解ける。保存を投入前に）。 */
export function whenEditorSettled(): Promise<void> {
  return runtime?.queue?.settled() ?? Promise.resolve();
}

/** 保存を投入した結果の状態・文書の差分を適用する（出力の形式を変える編集操作を確定したときの文書）。 */
export function applyEditorStatus(status: EditStatusDto, delta: EditDocDeltaDto | null): void {
  const s = useEditorStore.getState();
  useEditorStore.setState({
    status,
    doc: delta ? applyDocDelta(s.doc, delta) : s.doc,
  });
}

// ===== 取り消し =====

/**
 * 取り消す（⌘Z。描いている途中は何もしない。切り抜きの途中なら切り抜きをやめてから。取り消せる編集操作がなければ Rust が
 * 何もしない）。
 */
export function editorUndo(): void {
  const rt = runtime;
  const s = useEditorStore.getState();
  if (!rt || s.mlBusy || s.lutBusy || rt.adapter.busy?.()) return;
  const step: EditStepDto = rt.adapter.unifiedHistory ? { type: 'unifiedUndo' } : { type: 'undo' };
  pushSteps([{ step }]);
}

/** やり直す（⇧⌘Z）。 */
export function editorRedo(): void {
  const rt = runtime;
  const s = useEditorStore.getState();
  if (!rt || s.mlBusy || s.lutBusy || rt.adapter.busy?.()) return;
  const step: EditStepDto = rt.adapter.unifiedHistory ? { type: 'unifiedRedo' } : { type: 'redo' };
  pushSteps([{ step }]);
}

// ===== 右パネル：操作の並び =====

/** 操作を選ぶ（null で外す。`by` は何で選んだか）。 */
export function selectNode(id: number | null, by: 'pointer' | 'key' = 'pointer'): void {
  const s = useEditorStore.getState();
  const next = id !== null && s.doc.order.includes(id) ? id : null;
  if (next !== s.selected) useEditorStore.setState({ selected: next, selectedBy: by });
}

/** 上・下の操作を選ぶ（↑↓。メインチェーン単位ベースで移動し、選んでいなければ ↓ は先頭、↑ は末尾）。 */
export function selectAdjacent(delta: number): void {
  const { doc, selected } = useEditorStore.getState();
  const units = parseBackboneUnits(doc);
  if (units.length === 0) return;
  const cur = findUnitForNode(units, selected);
  const i = cur ? cur.index : -1;
  const next =
    i < 0 ? (delta > 0 ? 0 : units.length - 1) : Math.min(units.length - 1, Math.max(0, i + delta));
  selectNode(units[next]?.primaryId ?? null, 'key');
}

/** 有効・無効を替える。 */
export function setNodeEnabled(id: number, enabled: boolean): void {
  pushSteps(enableSteps(id, enabled).map((step) => ({ step })));
}

/** 操作を消す（メインチェーン単位代表ノードを渡しプライベートブランチごと 1 手回収。選んでいたら次・前の単位を選ぶ）。 */
export function removeNode(id: number): void {
  const { doc, selected, mlBusy, lutBusy } = useEditorStore.getState();
  if (mlBusy || lutBusy || !doc.order.includes(id)) return;
  const units = parseBackboneUnits(doc);
  const unit = findUnitForNode(units, id);
  const targetId = unit?.repId ?? id;
  if (unit && selected !== null && unit.memberIds.includes(selected)) {
    const next = units[unit.index + 1]?.primaryId ?? units[unit.index - 1]?.primaryId ?? null;
    useEditorStore.setState({ selected: next, selectedBy: 'key' });
  } else if (selected === id) {
    const i = doc.order.indexOf(id);
    const next = doc.order[i + 1] ?? doc.order[i - 1] ?? null;
    useEditorStore.setState({ selected: next, selectedBy: 'key' });
  }
  pushSteps(removeSteps(targetId).map((step) => ({ step })));
}

/** 選んだ操作を消す（⌫）。 */
export function removeSelected(): void {
  const id = useEditorStore.getState().selected;
  if (id !== null) removeNode(id);
}

/** 操作を前・後ろへ動かす（メインチェーン単位代表・メインチェーンインデックス基準）。 */
export function moveNode(id: number, delta: number): void {
  const doc = useEditorStore.getState().doc;
  const units = parseBackboneUnits(doc);
  const unit = findUnitForNode(units, id);
  const targetId = unit?.repId ?? id;
  const order = unit ? backboneRepIds(units) : doc.order;
  const steps = moveSteps(order, targetId, delta);
  if (steps.length > 0) pushSteps(steps.map((step) => ({ step })));
}

/** 操作を指定メインチェーン位置 `to` へ 1 操作で動かす（ドラッグ並べ替え用。M7・M21 段 6）。 */
export function moveNodeTo(id: number, to: number): void {
  const doc = useEditorStore.getState().doc;
  const units = parseBackboneUnits(doc);
  const unit = findUnitForNode(units, id);
  const targetId = unit?.repId ?? id;
  const order = unit ? backboneRepIds(units) : doc.order;
  const steps = moveToSteps(order, targetId, to);
  if (steps.length > 0) pushSteps(steps.map((step) => ({ step })));
}

/** 操作の引数を既定値へ 1 操作で戻す（M19 段 7）。 */
export function resetNodeParams(id: number): boolean {
  const s = useEditorStore.getState();
  const node = s.doc.nodes[id];
  if (!node || node.log || node.op === 'paint.actions') return false;
  const desc = opSpec(node.op);
  if (!desc) return false;
  return pushSteps(resetNodeSteps(id, defaultParams(desc, null)).map((step) => ({ step })));
}

/** プリセット（レシピ）を選んだメインチェーン単位の直後（未選択は末尾）へ 1 操作で挿入する（M19 段 7・M21 段 6）。 */
export function applyPreset(recipeId: number): boolean {
  const s = useEditorStore.getState();
  if (s.recipe) return false;
  const units = parseBackboneUnits(s.doc);
  const at = insertionBackboneIndex(units, s.selected);
  return pushEditorSteps(applyPresetSteps(recipeId, at), { selectCreated: true });
}

/** ホワイトバランスのグレー点スポイト（1 操作で色温度・色かぶりを設定。M19 段 7）。 */
export function applyWhiteBalancePick(
  node: number,
  frame: number,
  x: number,
  y: number,
  inNodeSpace: boolean,
): boolean {
  return pushEditorSteps(whiteBalancePickSteps(node, frame, x, y, inNodeSpace));
}

/** 選んだ操作を前・後ろへ動かす（⌥⌘↑↓）。 */
export function moveSelected(delta: number): void {
  const id = useEditorStore.getState().selected;
  if (id !== null) moveNode(id, delta);
}

/**
 * 操作を足す（選んだメインチェーン単位の直後、選んでいなければ末尾。足したら選ぶ）。引数の既定値はアダプタが決める（画像は末尾に足す
 * ときだけ今の出力の大きさを既定にする）。
 */
export function addOp(id: string): void {
  const desc = opSpec(id);
  const { doc, selected } = useEditorStore.getState();
  if (!desc) return;
  const units = parseBackboneUnits(doc);
  const at = insertionBackboneIndex(units, selected);
  const rt = runtime;
  const params = rt?.adapter.newParams
    ? rt.adapter.newParams(desc, at === units.length)
    : defaultParams(desc, null);
  pushSteps(
    addSteps(at, desc.id, desc.version, params).map((step) => ({ step })),
    { selectCreated: true, selectCreatedOp: null },
  );
}

/**
 * 引数の欄の操作を送る（送り方は `paramSend.ts`）。送った編集操作の番号を返す（`acked` がこれ以上になったら結果が確定。
 * 送れなければ null）。
 */
export function sendParam(node: number, key: string, gesture: ParamGesture): number | null {
  if (!pushSteps(paramSteps(node, key, gesture).map((step) => ({ step })))) return null;
  return runtime ? pushedTicket(runtime) : null;
}

/**
 * 引数のいくつかを同時に替える（`values` は替える引数だけ。今の引数に重ねて全体を送る。M18 段 5）。送った編集操作の番号を返す。
 */
export function sendParams(
  node: number,
  values: { [key: string]: JsonValue },
  gesture: ParamGesture['kind'],
): number | null {
  const params = (useEditorStore.getState().doc.nodes[node]?.params ?? {}) as {
    [key: string]: JsonValue;
  };
  const g: ParamGesture =
    gesture === 'drag' || gesture === 'nudge' || gesture === 'set'
      ? { kind: gesture, value: values }
      : gesture === 'release'
        ? { kind: 'release' }
        : gesture === 'cancel'
          ? { kind: 'cancel' }
          : { kind: 'seal' };
  if (!pushSteps(paramsSteps(node, params, g).map((step) => ({ step })))) return null;
  return runtime ? pushedTicket(runtime) : null;
}

/**
 * レベル補正・ホワイトバランスの［自動］ボタン（M19 段 5）：対象ノードの入力を等倍で解析して
 * 通常の `SetParams`（取り消し 1 操作）として書き込む。`RequestQueue` を通すので保存待機・切り抜き解除と整合する。
 */
export function autoAdjustNode(node: number): boolean {
  return pushEditorSteps([{ type: 'autoAdjust', node }]);
}

/** 出力の形式を替える（同じなら何もしない）。 */
export function setOutputFormat(format: FormatChoice): void {
  const outputs = useEditorStore.getState().doc.outputs;
  const now = outputs[0]?.format;
  if (now && sameChoice(now, format)) return;
  const steps = outputSteps(outputs, format);
  if (steps.length > 0) pushSteps(steps.map((step) => ({ step })));
}

// ===== 表示 =====

/** プリセットとして保存…（右パネルのプリセット下部。調整・効果を既定選択、出力形式はオフ。M19 段 7）。 */
export function openSavePreset(): void {
  const s = useEditorStore.getState();
  if (s.phase !== 'open' || s.sheet || s.recipe || s.mlBusy || s.lutBusy) return;
  useEditorStore.setState({
    sheet: { kind: 'saveRecipe', closeAfter: null, presetDefaults: true },
  });
}

/** 右パネルの「情報」を切り替える（⌘I）。 */
export function toggleEditorInfo(): void {
  const s = useEditorStore.getState();
  // レシピの見本は見本のアイテムの情報を出さない
  if (s.recipe || s.mlBusy || s.lutBusy) return;
  useEditorStore.setState({ panel: s.panel === 'info' ? 'ops' : 'info' });
}

/** 合成済み 1 枚画像として開き直す（未対応 PSD 要素バナーから。M22 段 6）。 */
export function reopenFlattenedLayers(): void {
  const s = useEditorStore.getState();
  if (s.phase !== 'open' || !s.item || s.sheet || s.recipe || s.mlBusy || s.lutBusy) return;
  if (hasUnsavedChanges(s)) {
    useEditorStore.setState({ sheet: { kind: 'reopenFlattened' } });
    return;
  }
  const item = s.item;
  void reopenEditorWith(item, { flattenLayers: true });
}

/** 実行中のエディタ PSD 書き出しを中止する（M22 段 6）。 */
export function cancelPsdExport(): void {
  const session = editorSession();
  const cur = useEditorStore.getState().psdExport;
  if (!session || !cur?.running) return;
  useEditorStore.setState({ psdExport: { ...cur, cancelRequested: true } });
  void cancelExportEditPsd(session).catch(() => undefined);
}
