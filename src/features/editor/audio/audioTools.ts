/**
 * 音声エディタのツール（M13 の段 6。設計 §2.6）：選択 S・切り詰め T・フェード F・ループ R と、そのハンドルの編集操作。
 *
 * - 選択：ドラッグで選ぶ・⇧クリックで広げる・クリックはカーソル。ボタンで「選択の範囲に切り詰める」（末尾に切り詰めを
 *   足す。選択は今の出力の位置なので）・「選択をループにする」（ループ点のノードの引数にする）。
 * - 切り詰め：切り抜きと同じ流れ（`trim.ts`）。端をドラッグ・数の欄で直し、↵ で確定、esc・ほかのツール・ほかの編集操作でやめる。
 * - フェード：レーンの上の角の三角をドラッグして `handle{fadeIn|fadeOut, node, preview}`、離したら `commitPreview`。
 *   フェード・ループのドラッグは esc でやめられる（`cancelAudioDrag`。仮の値を捨てる）。
 * - ループ：目盛りの行のマーカー 2 本をドラッグして `handle{loop, preview}`。手元の値はストアに持ち、ループを試聴していれば
 *   次の折り返しから替える（サンプルは変わらないので Rust を待たない）。離したら、吸着がオンなら `edit_snap(frame,
 *   round(rate × 0.005))` で寄せた値を `preview` → `commitPreview` で送る。［ループ点を消す］は `handle{loop: null, step}`。
 * - I／O：今のツールの始め・終わりを、再生位置（鳴っていなければカーソル）にする。
 */

import { editorAudio } from '../../../i18n/ja/editor/audio';
import { type EditStepDto, findLoopPointsEdit, snapEdit } from '../../../ipc/edit';
import { notify } from '../../../stores/noticeStore';
import { onEditorResult, pushEditorSteps, useEditorStore, whenEditorSettled } from '../editorStore';
import {
  type AudioEditorState,
  type AudioTool,
  audioController,
  audioPlayer,
  audioPlayhead,
  bumpLoopIntent,
  cancelTrim,
  endTrim,
  fadeNodeOf,
  followLoopAudition,
  loopIntentGen,
  openedAudio,
  overlayOf,
  setAudioDragging,
  setAudioFace,
  setAudioLocal,
  setBandEditDraft,
  setBandSelection,
  setCursor,
  setSelection,
  useAudioStore,
} from './audioStore';
import {
  type BandEditChannel,
  clampSpectroBandFreqs,
  defaultChannelForSpectroLane,
  resolveBandChannelForChannels,
  yToSpectroFreq,
} from './bandEditMath';
import { specBands } from './spectrumMath';
import { usableSpectroChannels } from './spectrogramModel';
import {
  CANCEL_DRAG,
  COMMIT_DRAG,
  dragSteps,
  fadeInHandle,
  fadeOutHandle,
  handleStep,
  inOut,
  loopHandle,
  reusableLoopCrossfadeNode,
  SEAL,
  targetLoopNode,
  targetNode,
  trimHandle,
} from './handles';
import { timeText } from './timeText';
import { beginTrim, clampTrim, confirmTrimSteps } from './trim';
import type { FrameSpan } from './waveMath';

const t = editorAudio;

/** ゼロ交差を探す幅（秒）。 */
export const SNAP_SECONDS = 0.005;

function state(): AudioEditorState {
  return useAudioStore.getState();
}

function total(): number {
  return state().view?.frames ?? 0;
}

/** エディタ全体または無音自動トリム・ループ点探索の排他処理中か。 */
function isEditBusy(): boolean {
  const s = state();
  return useEditorStore.getState().mlBusy || s.autoTrimBusy || s.loopSnapBusy;
}

/** 編集操作を送って確定結果を待つ（受理されたら `'accepted'`、拒否／未応答は `'rejected'`、送信不可は `'notSent'`）。 */
function awaitStepOutcome(push: () => boolean): Promise<'accepted' | 'rejected' | 'notSent'> {
  let sawResult = false;
  let rejected = false;
  const unsub = onEditorResult((result, hadSteps) => {
    if (!hadSteps) return;
    sawResult = true;
    if (result.rejected) rejected = true;
  });
  const sent = push();
  if (!sent) {
    unsub();
    return Promise.resolve('notSent');
  }
  return whenEditorSettled()
    .then(() => {
      if (!sawResult) return 'rejected' as const;
      return rejected ? ('rejected' as const) : ('accepted' as const);
    })
    .finally(unsub);
}

/** 編集操作を送る（開いていなければ false）。 */
function send(steps: EditStepDto[], selectCreated = false): boolean {
  if (isEditBusy()) return false;
  return pushEditorSteps(steps, { selectCreated });
}

/** 今の位置（鳴っていれば再生位置、なければカーソル）。 */
function nowPos(): number {
  return audioPlayhead() ?? state().cursor;
}

// ===== ツール =====

/**
 * ツールを選ぶ（切り詰めは枠を出す。ほかのツールを選んだら切り詰めをやめる）。スペクトル・スペクトログラムの面で切り詰め・
 * フェード・ループを選んだら、波形に戻して替える（M17 段 5・8。キーとカプセルのボタンは同じ経路を通る）。
 */
export function selectAudioTool(tool: AudioTool): void {
  if (isEditBusy()) return;
  if (tool !== 'select' && state().face !== 'wave') {
    setAudioFace('wave');
    // ドラッグの途中で替えられなかった：ツールも替えない
    if (state().face !== 'wave') return;
  }
  if (tool === 'trim') {
    startTrim();
    return;
  }
  if (state().trim) cancelTrim();
  if (state().tool !== tool) useAudioStore.setState({ tool });
}

// ===== 切り詰め =====

/** 切り詰めのツールを始める（`trim.ts` の決め方）。 */
export function startTrim(): void {
  if (isEditBusy()) return;
  const rt = openedAudio();
  const s = state();
  const editor = useEditorStore.getState();
  if (!rt || editor.phase !== 'open' || s.trim || !s.view) return;
  const begin = beginTrim(editor.doc, editor.selected, s.view.nodes, s.view.frames);
  if (begin.kind === 'params') {
    useEditorStore.setState({ selected: begin.node, panel: 'ops' });
    notify(t.trimUseParams);
    return;
  }
  if (begin.trim.node !== null) useEditorStore.setState({ selected: begin.trim.node });
  useAudioStore.setState({ tool: 'trim', trim: begin.trim, selection: null });
  if (begin.preview) rt.ctx.send([{ step: begin.preview }]);
}

/** 切り詰めを確定する（↵）。新しく足す枠が全体のままなら何も足さない。 */
export function confirmTrim(): void {
  if (isEditBusy()) return;
  const trim = state().trim;
  if (!trim || trim.bounds === null) return;
  const { steps, create } = confirmTrimSteps(trim);
  endTrim(
    steps.map((step) => ({ step })),
    create,
  );
}

/** 枠を替える（ドラッグ・数の欄。入力の中の整数に収める）。 */
export function setTrimFrame(start: number, end: number): void {
  if (isEditBusy()) return;
  const trim = state().trim;
  if (!trim || trim.bounds === null) return;
  const next = clampTrim(start, end, trim.bounds);
  if (next.start !== trim.start || next.end !== trim.end) {
    useAudioStore.setState({ trim: { ...trim, ...next } });
  }
}

// ===== 選択 =====

/** 選択の範囲に切り詰める（末尾に切り詰めを足す）。 */
export function selectionToTrim(): void {
  const sel = state().selection;
  if (!sel || sel.end <= sel.start) return;
  if (send([handleStep(trimHandle(sel), null, 'step')], true)) {
    useAudioStore.setState({ selection: null, cursor: 0 });
  }
}

/** 選択をループにする（ループ点のノードの引数にする。なければ末尾に足す）。 */
export function selectionToLoop(): void {
  const sel = state().selection;
  if (!sel || sel.end <= sel.start) return;
  const editor = useEditorStore.getState();
  const node = targetLoopNode(editor.doc, editor.selected);
  if (send([handleStep(loopHandle(sel), node, 'step')], node === null)) {
    bumpLoopIntent();
  }
}

// ===== フェード・ループ（数の欄・ボタン） =====

/** フェードインの終わり・フェードアウトの始めを数の欄から（merge。Enter・離れたら `sealHandle`）。 */
export function setFade(
  which: 'in' | 'out',
  frame: number,
  mode: 'merge' | 'step' = 'merge',
): void {
  const editor = useEditorStore.getState();
  const node = targetNode(editor.doc, editor.selected, 'audio.fade');
  const f = Math.min(total(), Math.max(0, Math.round(frame)));
  send(
    [handleStep(which === 'in' ? fadeInHandle(f) : fadeOutHandle(f), node, mode)],
    node === null,
  );
}

/** ループの区間を数の欄から（merge）。 */
export function setLoop(span: FrameSpan, mode: 'merge' | 'step' = 'merge'): boolean {
  if (span.end <= span.start) return false;
  const editor = useEditorStore.getState();
  const node = targetLoopNode(editor.doc, editor.selected);
  const ok = send([handleStep(loopHandle(span), node, mode)], node === null);
  if (ok) bumpLoopIntent();
  return ok;
}

/** 数の欄のまとめを閉じる（Enter・欄を離れた）。 */
export function sealHandle(): void {
  send([SEAL]);
}

/** ［ループ点を消す］。 */
export function clearLoop(): void {
  const editor = useEditorStore.getState();
  const node = targetLoopNode(editor.doc, editor.selected);
  if (node === null && !state().view?.loop) return;
  if (send([handleStep(loopHandle(null), node, 'step')], node === null)) {
    bumpLoopIntent();
  }
}

let loopSnapGen = 0;
let loopCurveHintSeq = 0;
let loopCrossfadeGen = 0;
let loopCrossfadeSubmitting = false;

/** 現在のループまたは選択区間を起点に、最適ループ点を探索して 1 Undo 単位で吸着する（M34b）。 */
export async function findOptimalLoopPoints(): Promise<boolean> {
  const rt = openedAudio();
  const s = state();
  const ed = useEditorStore.getState();
  if (
    !rt ||
    !s.view ||
    s.view.solving !== null ||
    s.loopSnapBusy ||
    loopCrossfadeSubmitting ||
    isEditBusy() ||
    ed.phase !== 'open' ||
    ed.pendingSteps ||
    ed.lutBusy ||
    ed.status?.saving != null ||
    ed.status?.needsReopen ||
    ed.status?.provisional
  ) {
    return false;
  }
  const session = rt.ctx.session();
  const headRev = ed.status?.head;
  if (!session || headRev == null) return false;
  const loop = s.local && 'loop' in s.local ? (s.local.loop ?? null) : s.view.loop;
  const span = loop ?? s.selection;
  if (!span || span.end <= span.start) return false;
  const spanKind: 'loop' | 'selection' = loop ? 'loop' : 'selection';
  const startSpan = { start: Math.round(span.start), end: Math.round(span.end) };
  const targetNodeId = targetLoopNode(ed.doc, ed.selected);
  const intent = loopIntentGen();
  const rate = s.view.rate;
  const gen = ++loopSnapGen;
  useAudioStore.setState({ loopSnapBusy: true });
  try {
    const got = await findLoopPointsEdit(session, startSpan.start, startSpan.end, null);
    if (gen !== loopSnapGen || openedAudio() !== rt || rt.ctx.session() !== session) {
      return false;
    }
    const afterEd = useEditorStore.getState();
    const afterS = state();
    const afterLoop = afterS.view
      ? afterS.local && 'loop' in afterS.local
        ? (afterS.local.loop ?? null)
        : afterS.view.loop
      : null;
    const afterSpan = afterLoop ?? afterS.selection;
    const afterSpanKind: 'loop' | 'selection' = afterLoop ? 'loop' : 'selection';
    const afterTargetNodeId = targetLoopNode(afterEd.doc, afterEd.selected);
    if (
      afterEd.phase !== 'open' ||
      afterEd.pendingSteps ||
      afterEd.lutBusy ||
      afterEd.mlBusy ||
      afterEd.status?.saving != null ||
      afterEd.status?.needsReopen ||
      afterEd.status?.provisional ||
      afterEd.status?.head !== got.headRev ||
      got.headRev !== headRev ||
      !afterS.view ||
      afterS.view.solving !== null ||
      afterS.autoTrimBusy ||
      loopIntentGen() !== intent ||
      afterSpanKind !== spanKind ||
      !afterSpan ||
      Math.round(afterSpan.start) !== startSpan.start ||
      Math.round(afterSpan.end) !== startSpan.end ||
      afterTargetNodeId !== targetNodeId
    ) {
      notify(t.loopSnap.stale);
      return false;
    }
    if (got.end <= got.start) return false;
    const corr =
      typeof got.correlation === 'number' && Number.isFinite(got.correlation) ? got.correlation : 0;
    if (spanKind === 'loop' && got.start === startSpan.start && got.end === startSpan.end) {
      if (corr >= 0.85) {
        useAudioStore.setState({
          loopCurveHint: { curve: 'linear', seq: ++loopCurveHintSeq },
        });
      }
      notify(t.loopSnap.unchanged);
      return false;
    }
    const outcome = await awaitStepOutcome(() => {
      const nowEd = useEditorStore.getState();
      const nowS = state();
      if (nowEd.mlBusy || nowEd.lutBusy || nowS.autoTrimBusy) return false;
      return pushEditorSteps(
        [handleStep(loopHandle({ start: got.start, end: got.end }), targetNodeId, 'step')],
        { selectCreated: targetNodeId === null },
      );
    });
    if (gen !== loopSnapGen || openedAudio() !== rt || outcome !== 'accepted') {
      return false;
    }
    bumpLoopIntent();
    if (corr >= 0.85) {
      useAudioStore.setState({
        loopCurveHint: { curve: 'linear', seq: ++loopCurveHintSeq },
      });
    }
    const pct = `${Math.round(Math.max(0, Math.min(1, corr)) * 100)}%`;
    notify(t.loopSnap.applied(timeText(got.start, rate), timeText(got.end, rate), pct));
    return true;
  } catch (err) {
    if (gen !== loopSnapGen || openedAudio() !== rt) return false;
    const message =
      err && typeof err === 'object' && 'message' in err && typeof err.message === 'string'
        ? err.message
        : String(err);
    notify(t.loopSnap.failed(message));
    return false;
  } finally {
    if (gen === loopSnapGen) {
      useAudioStore.setState({ loopSnapBusy: false });
    }
  }
}

/**
 * 現在のループ（または選択区間）からシームレスループ（`audio.loop_crossfade` v1）を 1 Undo 単位で作成・更新する（M34b）。
 * 下流に有効な `audio.set_loop` や非恒等の `audio.trim`・`audio.resample` がない末尾側の有効な
 * `audio.loop_crossfade` があれば更新し、なければ末尾へ新規追加する。
 */
export function createSeamlessLoop(fadeMs: number, curve: 'equalPower' | 'linear'): boolean {
  const rt = openedAudio();
  const s = state();
  const ed = useEditorStore.getState();
  if (
    !rt ||
    !s.view ||
    s.view.solving !== null ||
    loopCrossfadeSubmitting ||
    isEditBusy() ||
    ed.phase !== 'open' ||
    ed.pendingSteps ||
    ed.lutBusy ||
    ed.status?.saving != null ||
    ed.status?.needsReopen ||
    ed.status?.provisional
  ) {
    return false;
  }
  const loop = s.local && 'loop' in s.local ? (s.local.loop ?? null) : s.view.loop;
  const span = loop ?? s.selection;
  if (!span || span.end <= span.start) return false;
  const safeFadeMs = Number.isFinite(fadeMs) ? Math.min(10_000, Math.max(0, fadeMs)) : 50;
  const params = {
    loop: { start: Math.round(span.start), end: Math.round(span.end) },
    fadeMs: safeFadeMs,
    curve,
  };
  const curveLabel = curve === 'equalPower' ? t.loopCrossfade.equalPower : t.loopCrossfade.linear;
  const existing = reusableLoopCrossfadeNode(ed.doc, s.view, s.source?.rate);
  const steps: EditStepDto[] =
    existing !== null
      ? [
          {
            type: 'commit',
            edit: { type: 'setParams', node: existing, params },
            mode: 'step',
          },
        ]
      : [
          {
            type: 'commit',
            edit: {
              type: 'addNode',
              at: ed.doc.order.length,
              op: 'audio.loop_crossfade',
              v: 1,
              params,
              seed: null,
              extraInputs: [],
            },
            mode: 'step',
          },
        ];
  const gen = ++loopCrossfadeGen;
  loopCrossfadeSubmitting = true;
  let dispatched = false;
  void awaitStepOutcome(() => {
    dispatched = send(steps, existing === null);
    return dispatched;
  })
    .then((outcome) => {
      if (gen !== loopCrossfadeGen || openedAudio() !== rt || outcome !== 'accepted') return;
      bumpLoopIntent();
      notify(
        existing !== null
          ? t.loopCrossfade.updated(safeFadeMs, curveLabel)
          : t.loopCrossfade.applied(safeFadeMs, curveLabel),
      );
    })
    .finally(() => {
      if (gen === loopCrossfadeGen) {
        loopCrossfadeSubmitting = false;
      }
    });
  return dispatched;
}

/** ゼロ交差に吸着するか。 */
export function setSnapZero(on: boolean): void {
  useAudioStore.setState({ snapZero: on });
}

// ===== I／O =====

/** I（始め）・O（終わり）：今のツールの始め・終わりを今の位置にする。 */
export function setInOut(which: 'in' | 'out'): void {
  if (isEditBusy()) return;
  const s = state();
  if (!s.view) return;
  const loop = overlayOf(s).loop;
  const target = inOut(s.tool, which, nowPos(), {
    total: s.view.frames,
    selection: s.selection,
    trim: s.trim && s.trim.bounds !== null ? { start: s.trim.start, end: s.trim.end } : null,
    loop,
  });
  if (!target) return;
  switch (target.kind) {
    case 'selection':
      setSelection(target.span);
      return;
    case 'trim':
      setTrimFrame(target.span.start, target.span.end);
      return;
    case 'fadeIn':
      setFade('in', target.end, 'step');
      return;
    case 'fadeOut':
      setFade('out', target.start, 'step');
      return;
    case 'loop':
      setLoop(target.span, 'step');
      return;
  }
}

// ===== ポインタ（波形の面のドラッグ） =====

/** 波形の面のポインタの扱い（x・y は面の中の CSS px。`down` が真ならドラッグをつかむ）。 */
export interface WavePointer {
  down(e: { shiftKey: boolean }, x: number, y: number): boolean;
  move(e: { shiftKey: boolean }, x: number, y: number): void;
  up(e: { shiftKey: boolean }, x: number, y: number, canceled: boolean): void;
  /** ポインタの形（`data-cursor`）。 */
  cursor(x: number, y: number): string | undefined;
}

type Drag =
  | { kind: 'select'; anchor: number; moved: boolean }
  | { kind: 'selEdge'; edge: 'start' | 'end' }
  | { kind: 'trim'; edge: 'start' | 'end' }
  | { kind: 'fade'; edge: 'in' | 'out'; node: number | null; frame: number; moved: boolean }
  | {
      kind: 'band';
      lane: number;
      anchorFrame: number;
      anchorHz: number;
      bands: number;
      nyquist: number;
      outputNyquist: number;
      channel: BandEditChannel;
      allChannelsFallback: boolean;
      moved: boolean;
      aboveMax: boolean;
    }
  | {
      kind: 'loop';
      edge: 'start' | 'end' | 'new';
      node: number | null;
      anchor: number;
      span: FrameSpan;
      moved: boolean;
    };

let drag: Drag | null = null;

/**
 * 今つかめるもの（ツールごと）。切り詰めの枠を出している間は、枠のほかのハンドル（ループのマーカー・フェードの三角）は
 * つかめない（表示は切り詰めを仮に外した入力の座標だが、編集操作は切り詰めを戻した出力の座標として読まれるため）。
 * スペクトログラムの面（M17 段 8）はツールが「選択」なので、選択とループのマーカー（目盛り）をつかめる。
 */
function hitScene(s: AudioEditorState) {
  // スペクトルの面の細いストリップは選択とカーソルだけ（ループのマーカー・フェード・切り詰めの枠はつかめない）
  if (s.face === 'spectrum') {
    return { loop: null, fade: null, trim: null, selection: s.selection };
  }
  const o = overlayOf(s);
  const trimming = s.trim !== null;
  const bandTool = s.face === 'spectrogram' && s.spectroTool === 'band';
  return {
    loop: !trimming && (s.tool === 'loop' || o.loop) ? o.loop : null,
    fade:
      !trimming && s.tool === 'fade' && o.fade
        ? { inEnd: o.fade.inEnd, outStart: o.fade.outStart }
        : null,
    trim: s.trim && s.trim.bounds !== null ? { start: s.trim.start, end: s.trim.end } : null,
    selection: !bandTool && s.tool === 'select' ? s.selection : null,
  };
}

/** 区間を 2 つの位置から（小さいほうが始め）。 */
function spanOf(a: number, b: number): FrameSpan {
  return { start: Math.min(a, b), end: Math.max(a, b) };
}

/** ループのドラッグの手元の値を出し、試聴していれば次の折り返しから替える。 */
function showLoop(span: FrameSpan, node: number | null): void {
  setAudioLocal({ ...state().local, loop: span });
  const player = audioPlayer();
  if (player?.looping) player.setLoop(span);
  if (span.end > span.start) send(dragSteps(loopHandle(span), node, 'move'));
}

/** ループのドラッグの番号（離したあと吸着の応答を待つ間に次のドラッグが始まったら、古い応答を捨てる）。 */
let loopGen = 0;
/** 離して吸着の応答を待っているループのドラッグ（その間は取り消しを止める）。 */
let finishing: { gen: number; span: FrameSpan; node: number | null } | null = null;

/**
 * 吸着の応答を待っているループのドラッグがあれば、待たずにその値で確定する（次のドラッグを始める前に。古い応答は番号で
 * 捨てる）。
 */
function settlePendingLoop(): void {
  const f = finishing;
  if (!f) return;
  finishing = null;
  loopGen++;
  send([handleStep(loopHandle(f.span), f.node, 'preview'), COMMIT_DRAG], f.node === null);
}

/**
 * ループのドラッグを終える（吸着がオンならゼロ交差に寄せた値で確定する）。吸着の応答を待って確定を送り終えるまでは
 * ドラッグの途中のまま（⌘Z・⇧⌘Z を止める）。
 */
async function finishLoop(d: Extract<Drag, { kind: 'loop' }>, canceled: boolean): Promise<void> {
  const gen = ++loopGen;
  const span = d.span;
  if (!d.moved) {
    setAudioDragging(false);
    setAudioLocal(null);
    return;
  }
  if (canceled || span.end <= span.start) {
    send(dragSteps(loopHandle(span), d.node, 'cancel'));
    setAudioDragging(false);
    setAudioLocal(null);
    // 試聴していれば、ドラッグの途中に替えた区間をやめて文書のループ点に戻す
    followLoopAudition();
    return;
  }
  let next = span;
  const rt = openedAudio();
  const s = state();
  const session = rt?.ctx.session();
  if (s.snapZero && session && s.view) {
    finishing = { gen, span, node: d.node };
    const radius = Math.max(1, Math.round(s.view.rate * SNAP_SECONDS));
    const snap = async (f: number) => {
      try {
        const got = await snapEdit(session, f, radius);
        return got.found ? got.frame : f;
      } catch {
        return f;
      }
    };
    const start = d.edge === 'end' ? span.start : await snap(span.start);
    const end = d.edge === 'start' ? span.end : await snap(span.end);
    // 次のドラッグが始まった（その前にこの値で確定した）・閉じた：古い応答は捨てる
    if (gen !== loopGen || openedAudio() !== rt) return;
    finishing = null;
    if (end > start) next = { start, end };
  }
  if (openedAudio() !== rt) return;
  setAudioLocal({ ...state().local, loop: next });
  audioPlayer()?.setLoop(next);
  send([handleStep(loopHandle(next), d.node, 'preview'), COMMIT_DRAG], d.node === null);
  setAudioDragging(false);
}

/**
 * フェードのドラッグを終える（離したら確定、やめたら仮の値を捨てる。動かさずに終えたら何も送らない）。
 */
function finishFade(d: Extract<Drag, { kind: 'fade' }>, canceled: boolean): void {
  setAudioDragging(false);
  if (!d.moved) {
    setAudioLocal(null);
    return;
  }
  if (canceled) {
    send([CANCEL_DRAG]);
    setAudioLocal(null);
  } else {
    send([COMMIT_DRAG], d.node === null);
  }
}

/** 波形の面のポインタ（ツールごとに振り分ける）。 */
export const AUDIO_POINTER: WavePointer = {
  down(e, x, y) {
    if (isEditBusy()) return false;
    const c = audioController();
    const s = state();
    if (!c || !s.view || !openedAudio()) return false;
    const hit = c.hit(x, y, hitScene(s));
    const f = c.frameAt(x);
    const editor = useEditorStore.getState();
    switch (hit.kind) {
      case 'loop': {
        settlePendingLoop();
        const loop = overlayOf(state()).loop;
        if (!loop) return false;
        const node = targetLoopNode(editor.doc, editor.selected);
        drag = { kind: 'loop', edge: hit.edge, node, anchor: f, span: loop, moved: false };
        setAudioDragging(true);
        return true;
      }
      case 'fade': {
        const node = targetNode(editor.doc, editor.selected, 'audio.fade');
        drag = { kind: 'fade', edge: hit.edge, node, frame: f, moved: false };
        setAudioDragging(true);
        return true;
      }
      case 'trim':
        drag = { kind: 'trim', edge: hit.edge };
        return true;
      case 'selection':
        drag = { kind: 'selEdge', edge: hit.edge };
        return true;
      case 'ruler':
        if (s.tool === 'loop') {
          settlePendingLoop();
          const node = targetLoopNode(editor.doc, editor.selected);
          drag = {
            kind: 'loop',
            edge: 'new',
            node,
            anchor: f,
            span: { start: f, end: f },
            moved: false,
          };
          setAudioDragging(true);
          return true;
        }
        return false;
      case 'lanes':
        if (s.face === 'spectrogram' && s.spectroTool === 'band') {
          const lane = c.spectroLaneAt(y);
          if (!lane) return false;
          const rate = s.spectroState?.rate ?? s.view.rate;
          const portCh = s.spectroState?.portChannels ?? s.view.channels;
          const outCh = s.view.channels;
          const bands = specBands(rate).length;
          const nyquist = rate / 2;
          const outputNyquist = s.view.rate / 2;
          const anchorHz = yToSpectroFreq(y, lane.top, lane.height, bands, nyquist);
          const mode = usableSpectroChannels(s.spectrogram.channels, portCh);
          const laneChannel = defaultChannelForSpectroLane(mode, lane.index, portCh);
          const channel = resolveBandChannelForChannels(
            s.bandChannelAuto ? laneChannel : s.bandEditDraft.channel,
            outCh,
          );
          const allChannelsFallback = outCh > 2 && mode.type === 'split' && lane.index >= 2;
          if (s.bandChannelAuto || s.bandEditDraft.channel !== channel) {
            setBandEditDraft({ channel });
          }
          drag = {
            kind: 'band',
            lane: lane.index,
            anchorFrame: f,
            anchorHz,
            bands,
            nyquist,
            outputNyquist,
            channel,
            allChannelsFallback,
            moved: false,
            aboveMax: false,
          };
          setAudioDragging(true);
          return true;
        }
        if (s.tool === 'select') {
          if (e.shiftKey) {
            // ⇧クリック：選択（なければカーソル）から広げる
            const base = s.selection ?? { start: s.cursor, end: s.cursor };
            const anchor =
              Math.abs(f - base.start) > Math.abs(f - base.end) ? base.start : base.end;
            drag = { kind: 'select', anchor, moved: true };
            setSelection(spanOf(anchor, f));
          } else {
            drag = { kind: 'select', anchor: f, moved: false };
          }
          return true;
        }
        return false;
      default:
        return false;
    }
  },
  move(_e, x, y) {
    const c = audioController();
    const d = drag;
    if (!c || !d) return;
    const f = c.frameAt(x);
    const s = state();
    switch (d.kind) {
      case 'band': {
        const lane = c.spectroLane(d.lane) ?? c.spectroLaneAt(y);
        if (!lane) return;
        const hz = yToSpectroFreq(y, lane.top, lane.height, d.bands, d.nyquist);
        const startFrame = Math.min(d.anchorFrame, f);
        const endFrame = Math.max(d.anchorFrame, f);
        const rawLo = Math.min(d.anchorHz, hz);
        const rawHi = Math.max(d.anchorHz, hz);
        if (endFrame <= startFrame || rawHi <= rawLo) {
          d.aboveMax = false;
          setBandSelection(null);
          return;
        }
        const clamped = clampSpectroBandFreqs(d.anchorHz, hz, d.nyquist, d.outputNyquist);
        if (!clamped) {
          d.moved = true;
          d.aboveMax = true;
          setBandSelection(null);
          return;
        }
        d.moved = true;
        d.aboveMax = false;
        setBandSelection({
          startFrame,
          endFrame,
          lowHz: clamped.lowHz,
          highHz: clamped.highHz,
          lane: d.lane,
          channel: d.channel,
          clampedToMaxHz: clamped.clamped,
          allChannelsFallback: d.allChannelsFallback,
        });
        return;
      }
      case 'select':
        if (f !== d.anchor) d.moved = true;
        if (d.moved) setSelection(spanOf(d.anchor, f));
        return;
      case 'selEdge': {
        const sel = s.selection;
        if (!sel) return;
        const other = d.edge === 'start' ? sel.end : sel.start;
        setSelection(spanOf(other, f));
        if ((d.edge === 'start' && f > other) || (d.edge === 'end' && f < other)) {
          d.edge = d.edge === 'start' ? 'end' : 'start';
        }
        return;
      }
      case 'trim': {
        const trim = s.trim;
        if (!trim) return;
        if (d.edge === 'start') setTrimFrame(Math.min(f, trim.end - 1), trim.end);
        else setTrimFrame(trim.start, Math.max(f, trim.start + 1));
        return;
      }
      case 'fade': {
        d.frame = f;
        d.moved = true;
        setAudioLocal({ ...s.local, ...(d.edge === 'in' ? { fadeIn: f } : { fadeOut: f }) });
        send(dragSteps(d.edge === 'in' ? fadeInHandle(f) : fadeOutHandle(f), d.node, 'move'));
        return;
      }
      case 'loop': {
        let span: FrameSpan;
        if (d.edge === 'new') span = spanOf(d.anchor, f);
        else if (d.edge === 'start') span = { start: Math.min(f, d.span.end - 1), end: d.span.end };
        else span = { start: d.span.start, end: Math.max(f, d.span.start + 1) };
        d.span = span;
        d.moved = true;
        showLoop(span, d.node);
        return;
      }
    }
  },
  up(_e, x, y, canceled) {
    const c = audioController();
    const d = drag;
    drag = null;
    if (!c || !d) return;
    const f = c.frameAt(x);
    switch (d.kind) {
      case 'band': {
        setAudioDragging(false);
        if (canceled) {
          setBandSelection(null);
          return;
        }
        const lane = c.spectroLane(d.lane) ?? c.spectroLaneAt(y);
        if (!lane) {
          setBandSelection(null);
          return;
        }
        const hz = yToSpectroFreq(y, lane.top, lane.height, d.bands, d.nyquist);
        const startFrame = Math.min(d.anchorFrame, f);
        const endFrame = Math.max(d.anchorFrame, f);
        const rawLo = Math.min(d.anchorHz, hz);
        const rawHi = Math.max(d.anchorHz, hz);
        if (endFrame <= startFrame || rawHi <= rawLo) {
          setBandSelection(null);
          return;
        }
        const clamped = clampSpectroBandFreqs(d.anchorHz, hz, d.nyquist, d.outputNyquist);
        if (!clamped) {
          setBandSelection(null);
          notify(t.bandEdit.aboveFreqMaxNotice);
          return;
        }
        setBandSelection({
          startFrame,
          endFrame,
          lowHz: clamped.lowHz,
          highHz: clamped.highHz,
          lane: d.lane,
          channel: d.channel,
          clampedToMaxHz: clamped.clamped,
          allChannelsFallback: d.allChannelsFallback,
        });
        return;
      }
      case 'select':
        if (!d.moved) {
          setSelection(null);
          setCursor(f);
        }
        return;
      case 'selEdge':
      case 'trim':
        return;
      case 'fade':
        finishFade(d, canceled);
        return;
      case 'loop':
        // ドラッグの途中のまま（取り消しを止める）、吸着と確定を終えたら外す
        void finishLoop(d, canceled);
        return;
    }
  },
  cursor(x, y) {
    const c = audioController();
    const s = state();
    if (!c || !s.view) return undefined;
    const hit = c.hit(x, y, hitScene(s));
    if (
      hit.kind === 'loop' ||
      hit.kind === 'fade' ||
      hit.kind === 'trim' ||
      hit.kind === 'selection'
    ) {
      return 'ew';
    }
    if (hit.kind === 'overview') return 'grab';
    if (hit.kind === 'lanes' && s.face === 'spectrogram' && s.spectroTool === 'band') {
      return 'crosshair';
    }
    if (hit.kind === 'lanes' && s.tool === 'select') return 'text';
    return undefined;
  },
};

/**
 * フェード・ループのドラッグの途中ならやめる（esc。design.md §6）：フェードは仮の値を捨て、ループは試聴も文書の
 * ループ点に戻す（ポインタを離したときに canceled で終えるのと同じ）。そのあとのポインタの動き・離したときは何も
 * 送らない。やめたら true（ほかのドラッグ・ドラッグしていなければ false）。
 */
export function cancelAudioDrag(): boolean {
  const d = drag;
  if (d?.kind === 'band') {
    drag = null;
    setAudioDragging(false);
    setBandSelection(null);
    return true;
  }
  if (d?.kind === 'fade') {
    drag = null;
    finishFade(d, true);
    return true;
  }
  if (d?.kind === 'loop') {
    drag = null;
    void finishLoop(d, true);
    return true;
  }
  return false;
}

/** ドラッグをやめる（閉じた・開き直した）。 */
export function resetAudioDrag(): void {
  drag = null;
  finishing = null;
  loopGen++;
  loopSnapGen++;
  loopCrossfadeGen++;
  loopCrossfadeSubmitting = false;
  bumpLoopIntent();
  if (useAudioStore.getState().loopSnapBusy) {
    useAudioStore.setState({ loopSnapBusy: false });
  }
}

/** フェードの対象の長さ（右パネル・カプセルの欄）。 */
export function fadeLengths(): { fadeIn: number; fadeOut: number } {
  const s = state();
  const view = s.view;
  if (!view) return { fadeIn: 0, fadeOut: 0 };
  const node = fadeNodeOf(s);
  const marks = node?.marks?.type === 'fade' ? node.marks : null;
  const inEnd = s.local?.fadeIn ?? marks?.inEnd ?? 0;
  const outStart = s.local?.fadeOut ?? marks?.outStart ?? view.frames;
  return { fadeIn: Math.max(0, inEnd), fadeOut: Math.max(0, view.frames - outStart) };
}
