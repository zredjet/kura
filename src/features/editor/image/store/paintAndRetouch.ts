/**
 * 画像エディタの描画ストローク・レタッチストリーミング・グラデーション・塗りつぶし。
 */

import type { EditStepDto } from '../../../../ipc/edit';
import { formatCount } from '../../../../lib/format';
import type { Point } from '../../../../lib/paint';
import { notify } from '../../../../stores/noticeStore';
import { useEditorStore } from '../../editorStore';
import type { QueuedStep } from '../../requestQueue';
import { isLayerDocument, pixelLayerPaintBounds, resolvePaintTarget } from '../layerTransform';
import {
  type HealStrokeSpec,
  RetouchStreamBuilder,
  type RetouchStreamSpec,
  type StreamingRetouchTool,
} from '../retouchStream';
import {
  fillAction,
  type GradientSpec,
  snapGradientEnd,
  type SoftStrokeSpec,
  type StrokeSpec,
} from '../stroke';
import { useToolStore } from '../toolStore';
import type { Rect } from '../viewMath';

import { imageLifecycle } from './lifecycle';
import {
  type ImageRuntime,
  type ImageStepTag,
  indexedNow,
  isRetouchGateActive,
  live,
  opened,
  type RetouchStreamEntry,
} from './runtime';
import {
  canUseEraser,
  eraserUnavailableReason,
  type ImageEditorState,
  isChromaticRgba,
  isGrayFormat,
  isMultiFrameImage,
  type RetouchSourceState,
  t,
  targetPixelFormat,
  useImageStore,
} from './state';

/** 描く色を使えるか：パレットの画像は、この画像でスポイトで取得した番号の色だけで描く（なければ取得するよう通知する）。 */
function paletteColorReady(): boolean {
  if (!indexedNow() || useToolStore.getState().color.index !== null) return true;
  notify(t.indexedPick);
  return false;
}

/** ブラシの条件（ツール・ブラシ・色・フレーム）。描けなければ null。 */
function strokeSpec(
  img: ImageRuntime,
  tool: 'pen' | 'eraser',
  boundsOverride: Rect | null = null,
  layered = false,
): StrokeSpec | null {
  const bounds = boundsOverride ?? img.controller.frameBounds();
  if (!bounds) return null;
  const tools = useToolStore.getState();
  return {
    tool,
    color: tool === 'pen' ? tools.color : null,
    blend: tools.blend,
    brush: { shape: tools.shape, size: tools.size },
    pixelPerfect: tools.pixelPerfect,
    frame: useImageStore.getState().frame,
    bounds,
    indexed: indexedNow(),
    layered,
  };
}

/** ブラシを描き始める（⇧ なら、最後に描いたブラシの終わりからの直線）。 */
export function strokeStart(p: Point, shift: boolean): boolean {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const tool = useToolStore.getState().tool === 'eraser' ? 'eraser' : 'pen';
  const decision = resolvePaintTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(t.layers.paintBlocked[decision.reason]);
    return false;
  }
  if (tool === 'eraser' && !canUseEraser(s.view, s.selectedLayerId)) {
    notify(eraserUnavailableReason(s.view, s.selectedLayerId) ?? t.eraserUnavailable);
    return false;
  }
  if (tool === 'pen' && !paletteColorReady()) return false;
  const canvasBounds = img.controller.frameBounds();
  if (!canvasBounds) return false;
  let paintBounds = canvasBounds;
  const layered = isLayerDocument(s.view?.layers);
  if (decision.target.type === 'layer') {
    const clipped = pixelLayerPaintBounds(s.view?.layers, decision.target.node, canvasBounds);
    if (!clipped) {
      notify(t.layers.paintBlocked.outsideCanvas);
      return false;
    }
    paintBounds = clipped;
  }
  const spec = strokeSpec(img, tool, paintBounds, layered);
  if (!spec) return false;
  img.pendingPaintTarget = decision.target;
  const start = shift ? img.controller.lineStart(spec.frame) : null;
  img.controller.beginStroke(spec, start ?? p);
  if (start) img.controller.extendStroke([p]);
  useImageStore.setState({ drawing: true });
  return true;
}

/** 点を足す。 */
export function strokeMove(points: readonly Point[]): void {
  live()?.controller.extendStroke(points);
}

/** 描き終えて送る（1 操作。レイヤー文書では選択中レイヤー／背景へルーティングする）。 */
export function strokeEnd(): void {
  const img = live();
  if (!img) return;
  const target = img.pendingPaintTarget;
  img.pendingPaintTarget = null;
  if (img.controller.drawingHeal) {
    const curHeal = useImageStore.getState().healSource;
    const done = img.controller.endHealStroke();
    useImageStore.setState({
      drawing: false,
      ...(curHeal && curHeal.delta !== null
        ? { healSource: { point: curHeal.point, delta: null } }
        : {}),
    });
    if (!done) return;
    const step: EditStepDto = {
      type: 'paint',
      actions: [done.action],
      target: target ?? { type: 'backboneTail' },
    };
    const pushed = img.ctx.push([{ step, tag: { kind: 'overlay', pending: done.pending } }]);
    if (!pushed) {
      img.controller.dropPendingOverlay(done.pending);
    }
    return;
  }
  if (img.controller.drawingSoft) {
    const done = img.controller.endSoftStroke();
    useImageStore.setState({ drawing: false });
    if (!done) return;
    const step: EditStepDto = {
      type: 'paint',
      actions: [done.action],
      target: target ?? { type: 'backboneTail' },
    };
    const pushed = img.ctx.push([{ step, tag: { kind: 'overlay', pending: done.pending } }]);
    if (!pushed) {
      img.controller.dropPendingOverlay(done.pending);
      return;
    }
    if (done.action.tool === 'brush') {
      const tools = useToolStore.getState();
      tools.rememberColor(tools.color);
    }
    return;
  }
  const done = img.controller.endStroke();
  useImageStore.setState({ drawing: false });
  if (!done) return;
  const step: EditStepDto =
    target?.type === 'layer'
      ? { type: 'paint', actions: [done.action], targetLayer: target.node }
      : target?.type === 'background'
        ? { type: 'paint', actions: [done.action], target }
        : { type: 'paint', actions: [done.action] };
  const pushed = img.ctx.push([{ step, tag: { kind: 'overlay', pending: done.pending } }]);
  if (!pushed) {
    img.controller.dropPendingOverlay(done.pending);
    return;
  }
  if (done.action.tool === 'pen') {
    const tools = useToolStore.getState();
    tools.rememberColor(tools.color);
  }
}

/**
 * 柔らかいブラシ・柔らかい消しゴムを描き始める（M23 段 5。`fixedPt` は `1/256 px` 固定小数点）。
 * - `PulledStringStabilizer`（0..=100px）＋共有整数カーネルで 60fps 仮描画する。
 * - `pointerup`（`strokeEnd`）で `PaintAction::SoftStroke` を `EditPaintTargetDto` へ確定する。
 */
export function softStrokeStart(fixedPt: Point, shift: boolean): boolean {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const tools = useToolStore.getState();
  const isEraser = tools.tool === 'eraser';
  const targetFmt = targetPixelFormat(s.view, s.selectedLayerId);
  if (targetFmt === 'indexed8') {
    notify(isEraser ? t.brush.indexedSoftEraserUnavailable : t.brush.indexedSoftBrushUnavailable);
    return false;
  }
  const decision = resolvePaintTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(t.layers.paintBlocked[decision.reason]);
    return false;
  }
  if (isEraser && !canUseEraser(s.view, s.selectedLayerId)) {
    notify(eraserUnavailableReason(s.view, s.selectedLayerId) ?? t.eraserUnavailable);
    return false;
  }
  if (!isEraser && isGrayFormat(targetFmt) && isChromaticRgba(tools.color.rgba)) {
    notify(t.brush.grayChromaticColorUnavailable);
    return false;
  }
  const canvasBounds = img.controller.frameBounds();
  if (!canvasBounds) return false;
  let paintBounds = canvasBounds;
  const layered = isLayerDocument(s.view?.layers);
  if (decision.target.type === 'layer') {
    const clipped = pixelLayerPaintBounds(s.view?.layers, decision.target.node, canvasBounds);
    if (!clipped) {
      notify(t.layers.paintBlocked.outsideCanvas);
      return false;
    }
    paintBounds = clipped;
  }
  const spec: SoftStrokeSpec = {
    tool: isEraser ? 'eraser' : 'brush',
    color: isEraser ? null : tools.color,
    blend: isEraser ? 'normal' : tools.softBlend,
    brush: {
      shape: tools.softShape,
      size: tools.softSize,
      hardness: tools.softHardness,
      spacing: tools.softSpacing,
    },
    flow: tools.softFlow,
    opacity: tools.softOpacity,
    stabilizerPx: tools.softStabilizer,
    frame: s.frame,
    bounds: paintBounds,
    layered,
  };
  img.pendingPaintTarget = decision.target;
  const shiftFrom = shift ? img.controller.fixedLineStart(spec.frame) : null;
  img.controller.beginSoftStroke(spec, fixedPt, shiftFrom);
  useImageStore.setState({ drawing: true });
  return true;
}

/** 柔らかいブラシ・柔らかい消しゴムに `1/256 px` 座標列を足す。 */
export function softStrokeMove(fixedPoints: readonly Point[]): void {
  live()?.controller.extendSoftStroke(fixedPoints);
}

/** 描いているブラシ（ハード／柔らかい／修復マスク）をやめる（esc・pointercancel。送らない）。やめたら true。 */
export function strokeCancel(): boolean {
  const img = live();
  const wasHeal = img?.controller.drawingHeal ?? false;
  if (img) img.pendingPaintTarget = null;
  const canceled = img?.controller.cancelStroke() ?? false;
  if (canceled) {
    const curHeal = wasHeal ? useImageStore.getState().healSource : null;
    useImageStore.setState({
      drawing: false,
      ...(curHeal && curHeal.delta !== null
        ? { healSource: { point: curHeal.point, delta: null } }
        : {}),
    });
  }
  return canceled;
}

// ===== 修正 6 種ストリーミング・⌥+クリック ソース指定・修復赤マスク仮描画（M23 段 6） =====

/** `⌥+クリック` でコピースタンプ／修復ブラシのコピー元座標（`1/256 px`）を指定する。 */
export function setRetouchSource(tool: 'cloneStamp' | 'healBrush', fixedPt: Point): void {
  const pt: Point = [Math.round(fixedPt[0]), Math.round(fixedPt[1])];
  const next: RetouchSourceState = { point: pt, delta: null };
  if (tool === 'cloneStamp') {
    useImageStore.setState({ cloneSource: next });
  } else {
    useImageStore.setState({ healSource: next });
  }
  notify(
    t.brush.sourcePicked(
      formatCount(Math.round(pt[0] / 256)),
      formatCount(Math.round(pt[1] / 256)),
    ),
  );
}

/** コピースタンプの位置合わせ（aligned）を切り替え、OFF 時はロック済み `delta` を解除する。 */
export function setCloneAlignedOption(aligned: boolean): void {
  useToolStore.getState().setCloneAligned(aligned);
  if (!aligned) {
    const cur = useImageStore.getState().cloneSource;
    if (cur && cur.delta !== null) {
      useImageStore.setState({ cloneSource: { point: cur.point, delta: null } });
    }
  }
}

/** ストリーミング修正中の安定化済みペン先（`1/256 px`。Pulled String ガイド＆ソース十字追従用）。 */
export function activeRetouchAnchor(): Point | null {
  return live()?.activeRetouch?.builder.anchorPoint ?? null;
}

/** コピースタンプの中断・失敗時に、他ストロークが引き継いでいなければ元の `cloneSource.delta` を復元する。 */
function restoreCloneDeltaIfNeeded(img: ImageRuntime, stream: RetouchStreamEntry): void {
  if (stream.kind !== 'retouch' || stream.tool !== 'cloneStamp' || !stream.cloneSourcePoint) {
    return;
  }
  if (img.activeRetouch?.kind === 'retouch' && img.activeRetouch.tool === 'cloneStamp') return;
  const cur = useImageStore.getState().cloneSource;
  if (
    cur &&
    cur.point[0] === stream.cloneSourcePoint[0] &&
    cur.point[1] === stream.cloneSourcePoint[1]
  ) {
    useImageStore.setState({ cloneSource: { point: cur.point, delta: stream.prevCloneDelta } });
  }
}

/** アクティブな修正／ゆがみストリーミングを安全打切りし、必要なら `cancelPreview` で Rust 仮値を掃除する。 */
function abortActiveRetouch(img: ImageRuntime, sendCancel: boolean): void {
  const stream = img.activeRetouch;
  img.activeRetouch = null;
  img.retouchStreamGen++;
  const patch: Partial<ImageEditorState> = { retouchStreaming: false, liquifyStreaming: false };
  if (stream?.kind === 'retouch' && stream.tool === 'cloneStamp' && stream.cloneSourcePoint) {
    const cur = useImageStore.getState().cloneSource;
    if (
      cur &&
      cur.point[0] === stream.cloneSourcePoint[0] &&
      cur.point[1] === stream.cloneSourcePoint[1]
    ) {
      patch.cloneSource = { point: cur.point, delta: stream.prevCloneDelta };
    }
  }
  useImageStore.setState(patch);
  if (sendCancel) {
    img.ctx.send([{ step: { type: 'cancelPreview' } }], { bypassGate: true });
  }
}

/** 保留中 FIFO バッチを全破棄し、未送信の `overlay` 仮描画があれば `dropPendingOverlay` で綺麗に解放する。 */
export function dropDeferredBatches(img: ImageRuntime): void {
  const batches = img.deferredBatches;
  img.deferredBatches = [];
  img.deferredInFlight = false;
  img.deferredActiveGateId = null;
  img.deferredFlyingBySeq.clear();
  for (const batch of batches) {
    for (const s of batch.steps) {
      if (s.tag?.kind === 'overlay') {
        img.controller.dropPendingOverlay(s.tag.pending);
      }
    }
  }
}

/** 保留 FIFO の先頭バッチ 1 件を独立要求として送出する。空なら待機中の `activeRetouch` 初回チャンクを流す。 */
function pumpDeferredBatches(img: ImageRuntime): void {
  if (img.finishingRetouch !== null || img.deferredInFlight) return;
  const next = img.deferredBatches.shift();
  if (!next) {
    if (img.activeRetouch !== null) {
      flushRetouchStream(img);
    }
    return;
  }
  const gateId = ++img.deferredGateSeq;
  const taggedSteps: QueuedStep<ImageStepTag>[] = next.steps.map((s) =>
    s.tag?.kind === 'overlay'
      ? { step: s.step, tag: { kind: 'overlay', pending: s.tag.pending, gateId } }
      : s.tag?.kind === 'cropPreview'
        ? { step: s.step, tag: { kind: 'cropPreview', gen: s.tag.gen, gateId } }
        : s.tag?.kind === 'freeTransformPreview'
          ? { step: s.step, tag: { kind: 'freeTransformPreview', gen: s.tag.gen, gateId } }
          : s.tag?.kind === 'perspectivePreview'
            ? {
                step: s.step,
                tag: {
                  kind: 'perspectivePreview',
                  gen: s.tag.gen,
                  unwarpedGen: s.tag.unwarpedGen,
                  gateId,
                },
              }
            : s.tag?.kind === 'textPreview'
              ? { step: s.step, tag: { kind: 'textPreview', gen: s.tag.gen, gateId } }
              : s.tag?.kind === 'shapePreview'
                ? { step: s.step, tag: { kind: 'shapePreview', gen: s.tag.gen, gateId } }
                : s.tag?.kind === 'effectsPreview'
                  ? { step: s.step, tag: { kind: 'effectsPreview', gen: s.tag.gen, gateId } }
                  : { step: s.step, tag: s.tag ?? { kind: 'deferredGate', gateId } },
  );
  img.deferredInFlight = true;
  img.deferredActiveGateId = gateId;
  const ok = img.ctx.send(taggedSteps, {
    selectCreated: next.options.selectCreated,
    selectCreatedOp: next.options.selectCreatedOp,
    bypassGate: true,
  });
  const hasCurrentFreeTransformPreview = taggedSteps.some(
    (s) => s.tag?.kind === 'freeTransformPreview' && s.tag.gen === img.freeTransformPreviewGen,
  );
  const hasCurrentPerspectivePreview = taggedSteps.some(
    (s) =>
      s.tag?.kind === 'perspectivePreview' &&
      s.tag.gen === img.perspectivePreviewGen &&
      s.step.type !== 'cancelPreview',
  );
  const hasCurrentTextPreview = taggedSteps.some(
    (s) =>
      s.tag?.kind === 'textPreview' &&
      s.tag.gen === img.textPreviewGen &&
      s.step.type !== 'cancelPreview',
  );
  const hasCurrentShapePreview = taggedSteps.some(
    (s) =>
      s.tag?.kind === 'shapePreview' &&
      s.tag.gen === img.shapePreviewGen &&
      s.step.type !== 'cancelPreview',
  );
  const hasCurrentEffectsPreview = taggedSteps.some(
    (s) =>
      s.tag?.kind === 'effectsPreview' &&
      s.tag.gen === img.effectsPreviewGen &&
      s.step.type !== 'cancelPreview',
  );
  if (ok) {
    if (hasCurrentFreeTransformPreview) {
      img.freeTransformQueuedDirect = true;
    }
    if (hasCurrentPerspectivePreview) {
      img.perspectiveQueuedDirect = true;
    }
    if (hasCurrentTextPreview) {
      img.textQueuedDirect = true;
    }
    if (hasCurrentShapePreview) {
      img.shapeQueuedDirect = true;
    }
    if (hasCurrentEffectsPreview) {
      img.effectsQueuedDirect = true;
    }
  } else {
    if (hasCurrentFreeTransformPreview) {
      img.freeTransformPreviewInFlight = false;
      img.freeTransformPreviewFlyingSeq = null;
    }
    if (hasCurrentPerspectivePreview) {
      img.perspectivePreviewInFlight = false;
      img.perspectivePreviewFlyingSeq = null;
    }
    if (hasCurrentTextPreview) {
      img.textPreviewInFlight = false;
      img.textPreviewFlyingSeq = null;
    }
    if (hasCurrentShapePreview) {
      img.shapePreviewInFlight = false;
      img.shapePreviewFlyingSeq = null;
    }
    if (hasCurrentEffectsPreview) {
      img.effectsPreviewInFlight = false;
      img.effectsPreviewFlyingSeq = null;
    }
    for (const s of next.steps) {
      if (s.tag?.kind === 'overlay') {
        img.controller.dropPendingOverlay(s.tag.pending);
      }
    }
    dropDeferredBatches(img);
    if (img.activeRetouch !== null) abortActiveRetouch(img, false);
  }
}

/** 飛行中だった保留 FIFO バッチ 1 件の完了（正常／拒否／失敗）を受けて次バッチを送り出す。 */
export function completeDeferredGateBatch(img: ImageRuntime, gateId: number): void {
  if (img.deferredActiveGateId === gateId) {
    img.deferredInFlight = false;
    img.deferredActiveGateId = null;
  }
  pumpDeferredBatches(img);
}

/** ストリーミング修正／ゆがみの未送出バッファを 1 チャンクへ合流して単一 in-flight 送信する。 */
export function flushRetouchStream(img: ImageRuntime): void {
  if (isRetouchGateActive(img)) return;
  const stream = img.activeRetouch;
  if (!stream || stream.inFlight) return;
  const step: EditStepDto | null =
    stream.kind === 'retouch'
      ? (() => {
          const chunk = stream.builder.takeChunk();
          return chunk ? { type: 'paintStream', actions: [chunk], target: stream.target } : null;
        })()
      : (() => {
          const chunk = stream.builder.takeChunk();
          return chunk
            ? {
                type: 'liquifyStream',
                target: stream.target,
                strokes: [chunk],
                filter: stream.filter,
                edge: stream.edge,
                stream: true,
              }
            : null;
        })();
  if (!step) return;
  const ok = img.ctx.send(
    [
      {
        step,
        tag: { kind: 'retouchStream', gen: stream.gen, phase: 'chunk' },
      },
    ],
    { bypassGate: true },
  );
  if (!ok) {
    // `ctx.send` がキュー無効等で false を返した場合は inFlight を立てず安全破棄する（C2-2）
    abortActiveRetouch(img, false);
    return;
  }
  stream.inFlight = true;
  stream.provisionalDirty = true;
}

/** 終了待機中ストリーム（修正／ゆがみ共通）の残余点と `commitPreview(step)` を単独 1 要求で送出する（C1-1 / R2-C1）。 */
export function sendStreamFinish(img: ImageRuntime, stream: RetouchStreamEntry): void {
  const finishTag: ImageStepTag = { kind: 'retouchStream', gen: stream.gen, phase: 'finish' };
  const steps: QueuedStep<ImageStepTag>[] = [];
  if (stream.kind === 'retouch') {
    const tail = stream.builder.takeChunk();
    if (tail) {
      steps.push({
        step: { type: 'paintStream', actions: [tail], target: stream.target },
        tag: finishTag,
      });
    }
  } else {
    const tail = stream.builder.takeChunk();
    if (tail) {
      steps.push({
        step: {
          type: 'liquifyStream',
          target: stream.target,
          strokes: [tail],
          filter: stream.filter,
          edge: stream.edge,
          stream: true,
        },
        tag: finishTag,
      });
    }
  }
  steps.push({ step: { type: 'commitPreview', mode: 'step' }, tag: finishTag });
  const ok = img.ctx.send(steps, { bypassGate: true });
  if (!ok) {
    if (img.finishingRetouch?.gen === stream.gen) {
      img.finishingRetouch = null;
    }
    restoreCloneDeltaIfNeeded(img, stream);
    dropDeferredBatches(img);
    if (img.activeRetouch !== null) abortActiveRetouch(img, false);
    img.ctx.syncPending();
    return;
  }
  stream.finishSent = true;
  stream.inFlight = true;
  img.finishingRetouch = stream;
  img.ctx.syncPending();
}

/** 飛行中リタッチ要求の正常完了（`settle`）を `(gen, phase)` タグで厳密処理する（C1-1 / C2-1）。 */
export function handleRetouchSettled(
  img: ImageRuntime,
  tag: { gen: number; phase: 'chunk' | 'finish' },
): void {
  if (img.activeRetouch && img.activeRetouch.gen === tag.gen) {
    const stream = img.activeRetouch;
    stream.inFlight = false;
    if (tag.phase === 'chunk') {
      stream.completedChunks++;
      flushRetouchStream(img);
    }
    return;
  }
  if (img.finishingRetouch && img.finishingRetouch.gen === tag.gen) {
    const stream = img.finishingRetouch;
    stream.inFlight = false;
    if (tag.phase === 'chunk') {
      stream.completedChunks++;
      sendStreamFinish(img, stream);
    } else {
      img.finishingRetouch = null;
      pumpDeferredBatches(img);
    }
  }
}

/**
 * 飛行中リタッチ要求の拒否（`onRejected`）／失敗（`onFailed`）を `(gen, phase)` タグで厳密処理する（C1-1〜C1-3 / R2-M1）。
 * - `finishing` 待機中に先行チャンクが失敗した場合は `tail`・`commitPreview` を即座に破棄する。
 * - 末尾 `finish` 失敗時・`onFailed` 時・既に成功チャンクがある `onRejected` 時は、保留 FIFO の**先頭**へ `cancelPreview` を差し込み、
 *   すべての後続保留バッチより先に Rust 側 `provisional` を 100% 掃除する。
 */
export function handleRetouchError(
  img: ImageRuntime,
  tag: { gen: number; phase: 'chunk' | 'finish' },
  kind: 'rejected' | 'failed',
): void {
  if (img.activeRetouch && img.activeRetouch.gen === tag.gen) {
    const stream = img.activeRetouch;
    const sendCancel =
      kind === 'failed'
        ? stream.provisionalDirty
        : tag.phase === 'finish'
          ? stream.provisionalDirty
          : stream.completedChunks > 0;
    abortActiveRetouch(img, sendCancel);
    return;
  }
  if (img.finishingRetouch && img.finishingRetouch.gen === tag.gen) {
    const stream = img.finishingRetouch;
    const sendCancel =
      kind === 'failed'
        ? stream.provisionalDirty
        : tag.phase === 'finish'
          ? stream.provisionalDirty
          : stream.completedChunks > 0;
    img.finishingRetouch = null;
    restoreCloneDeltaIfNeeded(img, stream);
    if (sendCancel) {
      img.deferredBatches.unshift({
        steps: [{ step: { type: 'cancelPreview' } }],
        options: {},
      });
    }
    pumpDeferredBatches(img);
    img.ctx.syncPending();
  }
}

/** 修正ブラシ 5 種（7 UI ツール）のストリーミングドラッグを開始し、初回チャンク（`skipFirst: false`）を送る。 */
export function retouchStreamStart(tool: StreamingRetouchTool, fixedPt: Point): boolean {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.brush.framesRetouchUnavailable);
    return false;
  }
  const targetFmt = targetPixelFormat(s.view, s.selectedLayerId);
  if (targetFmt === 'indexed8') {
    notify(t.brush.indexedRetouchUnavailable);
    return false;
  }
  if (tool === 'sponge' && isGrayFormat(targetFmt)) {
    notify(t.brush.graySpongeUnavailable);
    return false;
  }
  const decision = resolvePaintTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(t.layers.paintBlocked[decision.reason]);
    return false;
  }
  const canvasBounds = img.controller.frameBounds();
  if (!canvasBounds) return false;
  if (decision.target.type === 'layer') {
    const clipped = pixelLayerPaintBounds(s.view?.layers, decision.target.node, canvasBounds);
    if (!clipped) {
      notify(t.layers.paintBlocked.outsideCanvas);
      return false;
    }
  }

  const tools = useToolStore.getState();
  const startPt: Point = [Math.round(fixedPt[0]), Math.round(fixedPt[1])];
  let kind: RetouchStreamSpec['kind'];
  let prevCloneDelta: Point | null = null;
  let cloneSourcePoint: Point | null = null;
  let nextCloneSource: RetouchSourceState | null = null;

  if (tool === 'cloneStamp') {
    const src = s.cloneSource;
    if (!src) {
      notify(t.brush.sourceRequired);
      return false;
    }
    prevCloneDelta = src.delta;
    cloneSourcePoint = src.point;
    const delta: Point =
      tools.cloneAligned && src.delta !== null
        ? src.delta
        : [src.point[0] - startPt[0], src.point[1] - startPt[1]];
    nextCloneSource = { point: src.point, delta };
    kind = {
      tool: 'clone',
      delta: { x: delta[0], y: delta[1] },
      flow: tools.cloneFlow,
      blend: tools.cloneBlend,
    };
  } else if (tool === 'smudge') {
    kind = { tool: 'smudge', strength: tools.retouchStrength };
  } else if (tool === 'dodge' || tool === 'burn') {
    kind = {
      tool: 'dodgeBurn',
      kind: tool,
      range: tools.dodgeBurnRange,
      exposure: tools.dodgeBurnExposure,
    };
  } else if (tool === 'sponge') {
    kind = { tool: 'sponge', mode: tools.spongeMode, flow: tools.spongeFlow };
  } else {
    kind = { tool: 'blurSharpen', kind: tool, strength: tools.retouchStrength };
  }

  // アクティブな旧ドラッグのみ取り消す（既に pointerup 済みの finishingRetouch は完了を待つ）
  if (img.activeRetouch !== null) {
    cancelRetouchStream();
  }
  strokeCancel();
  cancelGradientDrag();
  imageLifecycle().sealLayerTransform();
  imageLifecycle().sealLayerBlend();

  const spec: RetouchStreamSpec = {
    kind,
    brush: {
      shape: tools.softShape,
      size: tools.softSize,
      hardness: tools.softHardness,
      spacing: tools.softSpacing,
    },
    stabilizerPx: tools.softStabilizer,
    frame: s.frame,
  };
  const builder = new RetouchStreamBuilder(spec);
  builder.start(startPt);
  const gen = ++img.retouchStreamGen;
  img.activeRetouch = {
    kind: 'retouch',
    tool,
    builder,
    target: decision.target,
    gen,
    inFlight: false,
    provisionalDirty: false,
    completedChunks: 0,
    finishing: false,
    finishSent: false,
    prevCloneDelta,
    cloneSourcePoint,
  };

  useImageStore.setState({
    retouchStreaming: true,
    ...(nextCloneSource ? { cloneSource: nextCloneSource } : {}),
  });
  flushRetouchStream(img);
  return img.activeRetouch?.gen === gen;
}

/** ストリーミング修正ドラッグ中の `1/256 px` 座標列をバッファへ追加し、待機中でなければ即 1 チャンクへ合流送信する。 */
export function retouchStreamMove(fixedPoints: readonly Point[]): void {
  const img = live();
  const stream = img?.activeRetouch;
  if (!img || !stream || stream.kind !== 'retouch') return;
  let added = false;
  for (const p of fixedPoints) {
    if (stream.builder.add(p)) added = true;
  }
  if (added) {
    flushRetouchStream(img);
  }
}

/**
 * ストリーミング修正ドラッグを終了して 1 操作確定する（`pointerup`）。
 * - 先行チャンクが飛行中なら `finishing = true` で保持し、先行チャンク正常 `settle` 後にのみ `[tail?, commitPreview(step)]` を送出する（C1-1）。
 * - 先行チャンク完了済みなら即座に `[tail?, commitPreview(step)]` を送出する。
 * - まだ 1 チャンクも送っていなければ単一 `paint` 1 操作として確定する（`finishingRetouch` 待機中なら完了直後へ遅延積載）。
 */
export function retouchStreamEnd(): void {
  const img = live();
  const stream = img?.activeRetouch;
  if (!img || !stream || stream.kind !== 'retouch') return;
  img.activeRetouch = null;
  const isClone = stream.tool === 'cloneStamp';

  const patch: Partial<ImageEditorState> = { retouchStreaming: false };
  if (isClone && !useToolStore.getState().cloneAligned) {
    const cur = useImageStore.getState().cloneSource;
    if (cur && cur.delta !== null) {
      patch.cloneSource = { point: cur.point, delta: null };
    }
  }
  useImageStore.setState(patch);

  if (!stream.provisionalDirty) {
    const tail = stream.builder.takeChunk();
    if (!tail) return;
    img.ctx.push([{ step: { type: 'paint', actions: [tail], target: stream.target } }]);
    return;
  }

  stream.finishing = true;
  img.finishingRetouch = stream;
  if (!stream.inFlight) {
    sendStreamFinish(img, stream);
  } else {
    // 先行チャンク完了前に `pendingSteps = true` へ即時同期し、未保存確認なしの誤閉鎖を防ぐ（R3-M2）
    img.ctx.syncPending();
  }
}

/**
 * 進行中のアクティブ修正／ゆがみドラッグを即座に打ち切り（`streamGen++`）、仮送信済みがあれば `cancelPreview` で 0 汚染破棄する。
 * `Escape`・`pointercancel`・ツール切替・レイヤー切替・`beforeSteps` から呼ばれる。
 */
export function cancelRetouchStream(): boolean {
  const img = live();
  const st = useImageStore.getState();
  const hadStore = st.retouchStreaming || st.liquifyStreaming;
  if (!img) {
    if (hadStore) useImageStore.setState({ retouchStreaming: false, liquifyStreaming: false });
    return hadStore;
  }
  const stream = img.activeRetouch;
  if (!stream && !hadStore) return false;
  abortActiveRetouch(img, stream?.provisionalDirty ?? false);
  return true;
}

/** 修復ブラシ（スポット修復 `J`／修復ブラシ `⇧J`）の 60fps 赤マスク仮描画を開始する（非ストリーミング単一確定）。 */
export function healStrokeStart(fixedPt: Point): boolean {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const tools = useToolStore.getState();
  const isSourceMode = tools.tool === 'healBrush';
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.brush.framesRetouchUnavailable);
    return false;
  }
  const targetFmt = targetPixelFormat(s.view, s.selectedLayerId);
  if (targetFmt === 'indexed8') {
    notify(t.brush.indexedRetouchUnavailable);
    return false;
  }
  const decision = resolvePaintTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(t.layers.paintBlocked[decision.reason]);
    return false;
  }
  const canvasBounds = img.controller.frameBounds();
  if (!canvasBounds) return false;
  let paintBounds = canvasBounds;
  if (decision.target.type === 'layer') {
    const clipped = pixelLayerPaintBounds(s.view?.layers, decision.target.node, canvasBounds);
    if (!clipped) {
      notify(t.layers.paintBlocked.outsideCanvas);
      return false;
    }
    paintBounds = clipped;
  }

  const startPt: Point = [Math.round(fixedPt[0]), Math.round(fixedPt[1])];
  let mode: HealStrokeSpec['mode'] = { mode: 'spot' };
  let nextHealSource: RetouchSourceState | null = null;
  if (isSourceMode) {
    const src = s.healSource;
    if (!src) {
      notify(t.brush.sourceRequired);
      return false;
    }
    const delta: Point = [src.point[0] - startPt[0], src.point[1] - startPt[1]];
    mode = { mode: 'source', delta: { x: delta[0], y: delta[1] } };
    nextHealSource = { point: src.point, delta };
  }

  const spec: HealStrokeSpec = {
    mode,
    brush: {
      shape: tools.softShape,
      size: tools.softSize,
      hardness: tools.softHardness,
      spacing: tools.softSpacing,
    },
    stabilizerPx: tools.softStabilizer,
    frame: s.frame,
    bounds: paintBounds,
  };
  cancelRetouchStream();
  img.pendingPaintTarget = decision.target;
  img.controller.beginHealStroke(spec, startPt);
  useImageStore.setState({
    drawing: true,
    ...(nextHealSource ? { healSource: nextHealSource } : {}),
  });
  return true;
}

/** 修復ブラシの赤マスク仮描画へ `1/256 px` 座標列を足す。 */
export function healStrokeMove(fixedPoints: readonly Point[]): void {
  live()?.controller.extendHealStroke(fixedPoints);
}

/** グラデーションのドラッグ仮描画を始める（`startFixed` は `1/256 px` 固定小数点。M23 段 5）。 */
export function gradientStart(startFixed: Point): boolean {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const targetFmt = targetPixelFormat(s.view, s.selectedLayerId);
  if (targetFmt === 'indexed8') {
    notify(t.brush.indexedGradientUnavailable);
    return false;
  }
  const decision = resolvePaintTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(t.layers.paintBlocked[decision.reason]);
    return false;
  }
  const tools = useToolStore.getState();
  if (isGrayFormat(targetFmt) && tools.gradientStops.some((st) => isChromaticRgba(st.color))) {
    notify(t.brush.grayChromaticGradientUnavailable);
    return false;
  }
  const canvasBounds = img.controller.frameBounds();
  if (!canvasBounds) return false;
  let paintBounds = canvasBounds;
  if (decision.target.type === 'layer') {
    const clipped = pixelLayerPaintBounds(s.view?.layers, decision.target.node, canvasBounds);
    if (!clipped) {
      notify(t.layers.paintBlocked.outsideCanvas);
      return false;
    }
    paintBounds = clipped;
  }
  const start: Point = [Math.round(startFixed[0]), Math.round(startFixed[1])];
  const spec: GradientSpec = {
    kind: tools.gradientKind,
    start,
    end: [start[0], start[1]],
    stops: tools.gradientStops,
    opacity: tools.gradientOpacity,
    blend: tools.gradientBlend,
    dither: tools.gradientDither,
    frame: s.frame,
    bounds: paintBounds,
  };
  img.pendingGradientTarget = decision.target;
  img.controller.beginGradient(spec);
  useImageStore.setState({
    gradientDraft: { kind: spec.kind, start, end: [start[0], start[1]] },
  });
  return true;
}

/** グラデーションドラッグの終点を更新する（`⇧` で 45° 刻みスナップ）。 */
export function gradientMove(rawFixed: Point, shift: boolean): void {
  const img = live();
  const draft = useImageStore.getState().gradientDraft;
  if (!img || !draft) return;
  const end = snapGradientEnd(draft.start, rawFixed, shift);
  img.controller.updateGradientEnd(end);
  if (end[0] !== draft.end[0] || end[1] !== draft.end[1]) {
    useImageStore.setState({ gradientDraft: { ...draft, end } });
  }
}

/** グラデーションドラッグを確定して `PaintAction::Gradient` を 1 操作送信する。 */
export function gradientEnd(): void {
  const img = live();
  if (!img) return;
  const target = img.pendingGradientTarget;
  img.pendingGradientTarget = null;
  if (useImageStore.getState().gradientDraft !== null) {
    useImageStore.setState({ gradientDraft: null });
  }
  const done = img.controller.endGradient();
  if (!done) return;
  const step: EditStepDto = {
    type: 'paint',
    actions: [done.action],
    target: target ?? { type: 'backboneTail' },
  };
  const pushed = img.ctx.push([{ step, tag: { kind: 'overlay', pending: done.pending } }]);
  if (!pushed) {
    img.controller.dropPendingOverlay(done.pending);
  }
}

/** 進行中のグラデーションドラッグを取り消す（Esc・pointercancel・ツール切替）。取り消したら true。 */
export function cancelGradientDrag(): boolean {
  const img = live();
  if (img) img.pendingGradientTarget = null;
  const hadDraft = useImageStore.getState().gradientDraft !== null;
  const canceled = img?.controller.cancelGradient() ?? false;
  if (hadDraft) useImageStore.setState({ gradientDraft: null });
  return hadDraft || canceled;
}

/** 塗りつぶす（仮描きしない。画像の外は何もしない）。 */
export function fillAt(p: Point): void {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null || !img.controller.contains(p)) return;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const decision = resolvePaintTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(t.layers.paintBlocked[decision.reason]);
    return;
  }
  if (!paletteColorReady()) return;
  const tools = useToolStore.getState();
  const action = fillAction(
    {
      color: tools.color,
      tolerance: tools.tolerance,
      connectivity: tools.connectivity,
      contiguous: tools.contiguous,
      frame: s.frame,
      indexed: indexedNow(),
    },
    p,
  );
  const step: EditStepDto =
    decision.target.type === 'layer'
      ? { type: 'paint', actions: [action], targetLayer: decision.target.node }
      : decision.target.type === 'background'
        ? { type: 'paint', actions: [action], target: decision.target }
        : { type: 'paint', actions: [action] };
  if (img.ctx.push([{ step }])) {
    tools.rememberColor(tools.color);
  }
}
