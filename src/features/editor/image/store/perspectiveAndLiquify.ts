/**
 * 遠近の補正（⇧C）およびゆがみ（Liquify）ストリーミング操作。
 */

import type {
  EditLayerTreeDto,
  EditPaintTargetDto,
  EditPerspectiveModeDto,
  EditRotateCanvasDto,
  EditStepDto,
  EditWarpFilterDto,
} from '../../../../ipc/edit';
import type { Point } from '../../../../lib/paint';
import { notify } from '../../../../stores/noticeStore';
import { type EditorDoc, useEditorStore } from '../../editorStore';
import { paramsOf } from '../../opsCatalog';
import type { Bounds } from '../crop';
import {
  clampPerspectiveQuadTransition,
  isValidPerspectiveQuad,
  type Quad,
  sameQuad,
  UNIT_QUAD,
  type Vec2,
} from '../freeTransformMath';
import {
  ancestorIsolatedGroupInfo,
  findLayer,
  hasDownstreamGeometryForBackground,
  hasDownstreamGeometryForLayer,
  isEffectivelyLocked,
  isEffectivelyVisible,
  isLayerDocument,
} from '../layerTransform';
import { LiquifyStreamBuilder, resolveLiquifyEngineTool } from '../liquifyStream';
import { type EditorTool, useToolStore } from '../toolStore';

import { cancelLayerBlend } from './layers';
import { imageLifecycle } from './lifecycle';
import { flushRetouchStream, sendStreamFinish } from './paintAndRetouch';
import { type ImageRuntime, isRetouchGateActive, live, opened } from './runtime';
import {
  defaultBrushFor,
  hasDownstreamGeometryForNode,
  isMultiFrameImage,
  type PerspectiveSession,
  t,
  targetPixelFormat,
  useImageStore,
} from './state';

// ===== 遠近の補正（⇧C、`image.perspective` v1。M24 段 6） =====

function parsePerspectiveParams(raw: Record<string, unknown>): {
  mode: EditPerspectiveModeDto;
  vertical: number;
  horizontal: number;
  aspect: number;
  quad: Quad;
  canvas: EditRotateCanvasDto;
  filter: EditWarpFilterDto;
} {
  const mode: EditPerspectiveModeDto = raw.mode === 'quad' ? 'quad' : 'sliders';
  const clamp100 = (v: unknown) =>
    typeof v === 'number' && Number.isFinite(v) ? Math.max(-100, Math.min(100, v)) : 0;
  const vertical = clamp100(raw.vertical);
  const horizontal = clamp100(raw.horizontal);
  const aspect = clamp100(raw.aspect);
  let quad: Quad = UNIT_QUAD;
  if (Array.isArray(raw.quad) && raw.quad.length === 4) {
    const pts: [number, number][] = [];
    for (const p of raw.quad) {
      if (
        Array.isArray(p) &&
        p.length >= 2 &&
        typeof p[0] === 'number' &&
        typeof p[1] === 'number' &&
        Number.isFinite(p[0]) &&
        Number.isFinite(p[1])
      ) {
        pts.push([p[0], p[1]]);
      }
    }
    if (pts.length === 4) {
      const cand: Quad = [pts[0]!, pts[1]!, pts[2]!, pts[3]!];
      if (isValidPerspectiveQuad(cand)) quad = cand;
    }
  }
  const canvas: EditRotateCanvasDto =
    raw.canvas === 'keep' || raw.canvas === 'expand' || raw.canvas === 'crop' ? raw.canvas : 'crop';
  const filter: EditWarpFilterDto =
    raw.filter === 'nearest' || raw.filter === 'bilinear' || raw.filter === 'lanczos3'
      ? raw.filter
      : 'lanczos3';
  return { mode, vertical, horizontal, aspect, quad, canvas, filter };
}

function isPerspectiveIdentityState(
  p: Pick<PerspectiveSession, 'mode' | 'vertical' | 'horizontal' | 'aspect' | 'quad'>,
): boolean {
  if (p.mode === 'sliders') {
    return p.vertical === 0 && p.horizontal === 0 && p.aspect === 0;
  }
  return sameQuad(p.quad, UNIT_QUAD);
}

function isPerspectiveUnchanged(p: PerspectiveSession): boolean {
  const ini = p.initial;
  if (p.node === null) {
    return isPerspectiveIdentityState(p);
  }
  if (p.mode !== ini.mode || p.filter !== ini.filter) return false;
  if (p.mode === 'sliders') {
    return (
      Math.abs(p.vertical - ini.vertical) < 1e-9 &&
      Math.abs(p.horizontal - ini.horizontal) < 1e-9 &&
      Math.abs(p.aspect - ini.aspect) < 1e-9 &&
      p.canvas === ini.canvas
    );
  }
  return sameQuad(p.quad, ini.quad);
}

function buildPerspectiveStep(
  p: PerspectiveSession,
  commitMode: 'preview' | 'step',
  overrideQuadIdentity = false,
): EditStepDto {
  const quad: [[number, number], [number, number], [number, number], [number, number]] =
    overrideQuadIdentity
      ? [
          [0, 0],
          [1, 0],
          [1, 1],
          [0, 1],
        ]
      : [
          [p.quad[0][0], p.quad[0][1]],
          [p.quad[1][0], p.quad[1][1]],
          [p.quad[2][0], p.quad[2][1]],
          [p.quad[3][0], p.quad[3][1]],
        ];
  return {
    type: 'applyPerspective',
    mode: overrideQuadIdentity ? 'quad' : p.mode,
    vertical: overrideQuadIdentity ? 0 : p.vertical,
    horizontal: overrideQuadIdentity ? 0 : p.horizontal,
    aspect: overrideQuadIdentity ? 0 : p.aspect,
    quad,
    canvas: p.canvas,
    filter: p.filter,
    node: p.node,
    commitMode,
  };
}

function removeDeferredPerspectivePreviews(img: ImageRuntime, gen?: number): void {
  if (img.deferredBatches.length === 0) return;
  img.deferredBatches = img.deferredBatches.filter(
    (b) =>
      !b.steps.some(
        (s) =>
          s.tag?.kind === 'perspectivePreview' &&
          s.step.type !== 'cancelPreview' &&
          (gen === undefined || s.tag.gen === gen),
      ),
  );
}

export function flushPerspectivePreview(img: ImageRuntime): void {
  if (img.perspectivePreviewInFlight) return;
  const slot = img.pendingPerspectivePreview;
  if (!slot || slot.gen !== img.perspectivePreviewGen) {
    img.pendingPerspectivePreview = null;
    return;
  }
  img.pendingPerspectivePreview = null;
  const wasDeferred = isRetouchGateActive(img);
  const ok = img.ctx.send([
    {
      step: slot.step,
      tag: {
        kind: 'perspectivePreview',
        gen: slot.gen,
        unwarpedGen: slot.unwarpedGen,
      },
    },
  ]);
  if (ok) {
    img.perspectiveHasPreviewed = true;
    img.perspectivePreviewInFlight = true;
    if (!wasDeferred) {
      img.perspectiveQueuedDirect = true;
    }
  } else if (
    slot.unwarpedGen !== undefined &&
    img.activePerspectiveUnwarped?.gen === slot.unwarpedGen
  ) {
    img.activePerspectiveUnwarped = null;
    img.perspectiveUnwarpedConfirmed = null;
  }
}

export function clearPerspectivePreviewOnRust(img: ImageRuntime, unwarpedGen?: number): boolean {
  const prevGen = img.perspectivePreviewGen;
  const nextGen = ++img.perspectivePreviewGen;
  img.pendingPerspectivePreview = null;
  img.perspectivePreviewInFlight = false;
  img.perspectivePreviewFlyingSeq = null;
  removeDeferredPerspectivePreviews(img, prevGen);
  if (unwarpedGen === undefined) {
    img.activePerspectiveUnwarped = null;
    img.perspectiveUnwarpedConfirmed = null;
  }
  const shouldCancel = img.perspectiveQueuedDirect;
  img.perspectiveHasPreviewed = false;
  img.perspectiveQueuedDirect = false;
  let sentCancel = false;
  if (shouldCancel) {
    sentCancel = img.ctx.send([
      {
        step: { type: 'cancelPreview' },
        tag:
          unwarpedGen !== undefined
            ? { kind: 'perspectivePreview', gen: nextGen, unwarpedGen }
            : undefined,
      },
    ]);
    if (
      !sentCancel &&
      unwarpedGen !== undefined &&
      img.activePerspectiveUnwarped?.gen === unwarpedGen
    ) {
      img.activePerspectiveUnwarped = null;
      img.perspectiveUnwarpedConfirmed = null;
    }
  }
  img.ctx.syncPending();
  return sentCancel;
}

/**
 * 遠近の補正（`sliders` 方式、または `quad` 方式の未変形入力表示）の仮更新を送る。
 * - `quad` 方式で既存有効ノードを扱う場合は `quad = UNIT_QUAD` 恒等仮更新を送り、応答到着時に `quadBounds` を確定する（C1）。
 * - 新規追加（または無効ノード）の `quad` 方式で `sliders` 仮更新送信済みだった場合は `cancelPreview` の応答到着時に `quadBounds` を確定する（C1）。
 */
function dispatchPerspectivePreview(p: PerspectiveSession, forceQuadUnwarped = false): void {
  const img = opened();
  if (!img) return;
  if (p.mode === 'quad') {
    const existingEnabled =
      p.node !== null && Boolean(useEditorStore.getState().doc.nodes[p.node]?.enabled);
    if (!existingEnabled) {
      if (!forceQuadUnwarped) return;
      if (img.perspectiveQueuedDirect) {
        const uGen = ++img.perspectiveUnwarpedGen;
        img.activePerspectiveUnwarped = { gen: uGen, expectProvisional: false };
        img.perspectiveUnwarpedConfirmed = null;
        clearPerspectivePreviewOnRust(img, uGen);
      } else {
        clearPerspectivePreviewOnRust(img);
      }
      return;
    }
    if (!forceQuadUnwarped) return;
    const prevGen = img.perspectivePreviewGen;
    const nextGen = ++img.perspectivePreviewGen;
    img.pendingPerspectivePreview = null;
    img.perspectivePreviewInFlight = false;
    img.perspectivePreviewFlyingSeq = null;
    removeDeferredPerspectivePreviews(img, prevGen);
    const uGen = ++img.perspectiveUnwarpedGen;
    img.activePerspectiveUnwarped = { gen: uGen, expectProvisional: true };
    img.perspectiveUnwarpedConfirmed = null;
    const step = buildPerspectiveStep(p, 'preview', true);
    img.pendingPerspectivePreview = { step, gen: nextGen, unwarpedGen: uGen };
    flushPerspectivePreview(img);
    return;
  }
  // sliders 方式
  img.activePerspectiveUnwarped = null;
  img.perspectiveUnwarpedConfirmed = null;
  if (isPerspectiveUnchanged(p)) {
    clearPerspectivePreviewOnRust(img);
    return;
  }
  const step = buildPerspectiveStep(p, 'preview', false);
  img.pendingPerspectivePreview = { step, gen: img.perspectivePreviewGen };
  flushPerspectivePreview(img);
}

/** 遠近の補正（⇧C）を開始する（左レール再クリック時は進行中セッションを維持）。 */
export function startPerspective(explicitNodeId?: number): boolean {
  const img = opened();
  const es = useEditorStore.getState();
  const s = useImageStore.getState();
  const view = s.view;
  if (!img || es.phase !== 'open' || !view || s.mlBusy !== null) return false;
  if (isMultiFrameImage(view, es.source)) {
    notify(t.transform.perspectiveFramesUnavailable);
    return false;
  }
  if (s.perspective !== null) {
    if (explicitNodeId === undefined || s.perspective.node === explicitNodeId) {
      return true;
    }
    cancelPerspective();
  }

  // 対象ノードの決定：明示指定 → 選択中 → 最後の有効な image.perspective（なければ末尾新規追加）
  const pickPerspective = (
    id: number | null | undefined,
    requireEnabled: boolean,
  ): number | null => {
    if (id == null) return null;
    const n = es.doc.nodes[id];
    if (!n || n.op !== 'image.perspective') return null;
    if (requireEnabled && !n.enabled) return null;
    return id;
  };
  const node =
    explicitNodeId !== undefined
      ? pickPerspective(explicitNodeId, false)
      : (pickPerspective(es.selected, true) ??
        [...es.doc.order]
          .reverse()
          .find(
            (id) => es.doc.nodes[id]?.op === 'image.perspective' && es.doc.nodes[id]?.enabled,
          ) ??
        null);

  if (node !== null && hasDownstreamGeometryForNode(es.doc, node)) {
    useEditorStore.setState({ selected: node, panel: 'ops' });
    notify(t.transform.perspUseParams);
    return false;
  }
  if (node !== null) {
    const directLocked = Boolean(es.doc.nodes[node]?.meta?.locked);
    const layer = view.layers ? findLayer(view.layers, node) : null;
    if (directLocked || (layer && view.layers && isEffectivelyLocked(view.layers, layer))) {
      notify(t.transform.perspLockedBlocked);
      return false;
    }
  }

  if (s.crop) imageLifecycle().cancelCrop();
  if (s.freeTransform) imageLifecycle().cancelFreeTransform();
  if (s.maskPaintMode) imageLifecycle().stopMaskPaintMode();
  if (s.whiteBalancePick) imageLifecycle().cancelWhiteBalancePick();
  if (s.selectionDraft) useImageStore.setState({ selectionDraft: null });
  if (s.compare) imageLifecycle().stopCompare();
  imageLifecycle().strokeCancel();
  imageLifecycle().cancelGradientDrag();
  imageLifecycle().cancelRetouchStream();
  imageLifecycle().cancelLayerTransformDrag();
  imageLifecycle().sealLayerTransform();
  cancelLayerBlend();
  imageLifecycle().sealLayerBlend();
  if (useImageStore.getState().sourcePickMode) {
    useImageStore.setState({ sourcePickMode: false });
  }

  const tools = useToolStore.getState();
  const fallback = defaultBrushFor(s.pixelArt, targetPixelFormat(view, s.selectedLayerId));
  const returnTool: EditorTool =
    tools.tool === 'perspective' ||
    tools.tool === 'crop' ||
    tools.tool === 'freeTransform' ||
    tools.tool === 'warp'
      ? fallback
      : tools.tool;

  const parsed =
    node !== null && es.doc.nodes[node]
      ? parsePerspectiveParams(paramsOf(es.doc.nodes[node]!))
      : {
          mode: 'sliders' as EditPerspectiveModeDto,
          vertical: 0,
          horizontal: 0,
          aspect: 0,
          quad: UNIT_QUAD,
          canvas: 'crop' as EditRotateCanvasDto,
          filter: tools.warpFilter,
        };

  const existingEnabled = node !== null && Boolean(es.doc.nodes[node]?.enabled);
  const quadBounds: Bounds | null =
    parsed.mode === 'quad'
      ? existingEnabled
        ? null
        : { w: view.fullWidth, h: view.fullHeight }
      : null;

  const session: PerspectiveSession = {
    node,
    mode: parsed.mode,
    vertical: parsed.vertical,
    horizontal: parsed.horizontal,
    aspect: parsed.aspect,
    quad: parsed.quad,
    quadBounds,
    canvas: parsed.canvas,
    filter: parsed.filter,
    selectedPin: null,
    initial: {
      mode: parsed.mode,
      vertical: parsed.vertical,
      horizontal: parsed.horizontal,
      aspect: parsed.aspect,
      quad: [
        [parsed.quad[0][0], parsed.quad[0][1]],
        [parsed.quad[1][0], parsed.quad[1][1]],
        [parsed.quad[2][0], parsed.quad[2][1]],
        [parsed.quad[3][0], parsed.quad[3][1]],
      ],
      canvas: parsed.canvas,
      filter: parsed.filter,
    },
    returnTool,
    dragSnapshot: null,
    liveBadge: null,
  };

  img.perspectivePreviewGen++;
  img.pendingPerspectivePreview = null;
  img.perspectivePreviewInFlight = false;
  img.perspectivePreviewFlyingSeq = null;
  img.perspectiveHasPreviewed = false;
  img.perspectiveQueuedDirect = false;
  img.activePerspectiveUnwarped = null;
  img.perspectiveUnwarpedConfirmed = null;

  if (node !== null) {
    useEditorStore.setState({ selected: node });
  }
  tools.setTool('perspective');
  useImageStore.setState({ perspective: session });
  // 既存有効ノードの quad 方式を開いた直後は未変形入力画像を表示するため恒等仮更新を送り、応答到着まで quadBounds を待機する（C1）
  if (session.mode === 'quad' && existingEnabled) {
    dispatchPerspectivePreview(session, true);
  }
  return true;
}

/** 遠近の補正の方式（`sliders`｜`quad`）を切り替える。 */
export function switchPerspectiveMode(nextMode: EditPerspectiveModeDto): void {
  const s = useImageStore.getState();
  const p = s.perspective;
  if (!p || p.mode === nextMode) return;
  const img = opened();
  const existingEnabled =
    p.node !== null && Boolean(useEditorStore.getState().doc.nodes[p.node]?.enabled);
  const needsAsyncUnwarped =
    nextMode === 'quad' && (existingEnabled || Boolean(img?.perspectiveQueuedDirect));
  const quadBounds: Bounds | null =
    nextMode === 'quad'
      ? needsAsyncUnwarped
        ? null
        : s.view
          ? { w: s.view.fullWidth, h: s.view.fullHeight }
          : null
      : null;
  const next: PerspectiveSession = {
    ...p,
    mode: nextMode,
    quadBounds,
    selectedPin: null,
    dragSnapshot: null,
    liveBadge: null,
  };
  useImageStore.setState({ perspective: next });
  dispatchPerspectivePreview(next, nextMode === 'quad');
}

/** 遠近の補正のスライダー値（垂直・水平・縦横比）を更新しライブ仮更新を送る。 */
export function updatePerspectiveSliders(patch: {
  vertical?: number;
  horizontal?: number;
  aspect?: number;
}): void {
  const p = useImageStore.getState().perspective;
  if (!p) return;
  const clamp100 = (v: number) => Math.max(-100, Math.min(100, Math.round(v * 10) / 10));
  const vertical =
    patch.vertical !== undefined && Number.isFinite(patch.vertical)
      ? clamp100(patch.vertical)
      : p.vertical;
  const horizontal =
    patch.horizontal !== undefined && Number.isFinite(patch.horizontal)
      ? clamp100(patch.horizontal)
      : p.horizontal;
  const aspect =
    patch.aspect !== undefined && Number.isFinite(patch.aspect) ? clamp100(patch.aspect) : p.aspect;
  if (vertical === p.vertical && horizontal === p.horizontal && aspect === p.aspect) return;
  const next: PerspectiveSession = { ...p, vertical, horizontal, aspect };
  useImageStore.setState({ perspective: next });
  if (next.mode === 'sliders') {
    dispatchPerspectivePreview(next);
  }
}

/** 遠近の補正の余白の扱い（`crop`｜`keep`｜`expand`）を変更する。 */
export function updatePerspectiveCanvas(canvas: EditRotateCanvasDto): void {
  const p = useImageStore.getState().perspective;
  if (!p || p.canvas === canvas) return;
  const next: PerspectiveSession = { ...p, canvas };
  useImageStore.setState({ perspective: next });
  if (next.mode === 'sliders') {
    dispatchPerspectivePreview(next);
  }
}

/** 遠近の補正の補間フィルタを変更する（設定記憶＋`sliders` 時ライブ仮更新）。 */
export function updatePerspectiveFilter(filter: EditWarpFilterDto): void {
  useToolStore.getState().setWarpFilter(filter);
  const p = useImageStore.getState().perspective;
  if (!p || p.filter === filter) return;
  const next: PerspectiveSession = { ...p, filter };
  useImageStore.setState({ perspective: next });
  if (next.mode === 'sliders') {
    dispatchPerspectivePreview(next);
  }
}

/** 遠近の補正 4 点ピンの選択インデックスを更新する（矢印キー微調整用）。 */
export function selectPerspectivePin(pin: number | null): void {
  const p = useImageStore.getState().perspective;
  if (!p || p.mode !== 'quad') return;
  if (p.selectedPin === pin) return;
  useImageStore.setState({ perspective: { ...p, selectedPin: pin } });
}

/** 遠近の補正 4 点ピンドラッグ開始時のロールバック用スナップショットを保存する。 */
export function beginPerspectiveDrag(): void {
  const p = useImageStore.getState().perspective;
  if (!p || p.mode !== 'quad') return;
  useImageStore.setState({
    perspective: {
      ...p,
      dragSnapshot: {
        quad: [
          [p.quad[0][0], p.quad[0][1]],
          [p.quad[1][0], p.quad[1][1]],
          [p.quad[2][0], p.quad[2][1]],
          [p.quad[3][0], p.quad[3][1]],
        ],
      },
    },
  });
}

/** 遠近の補正 4 点ピンドラッグ終了（ライブバッジのみ消す）。 */
export function endPerspectiveDrag(): void {
  const p = useImageStore.getState().perspective;
  if (!p) return;
  if (p.dragSnapshot === null && p.liveBadge === null) return;
  useImageStore.setState({ perspective: { ...p, dragSnapshot: null, liveBadge: null } });
}

/** ドラッグ中の `Escape` / `pointercancel` / `window blur`：1 ドラッグのみ巻き戻しセッション継続。 */
export function cancelPerspectiveDrag(): boolean {
  const p = useImageStore.getState().perspective;
  if (!p?.dragSnapshot) return false;
  useImageStore.setState({
    perspective: {
      ...p,
      quad: p.dragSnapshot.quad,
      dragSnapshot: null,
      liveBadge: null,
    },
  });
  return true;
}

/** 遠近の補正 4 点ピン座標を更新する（`[-1.0, 2.0]` 厳密凸クランプ。未変形入力を維持するためプレビュー再送はしない）。 */
export function updatePerspectiveQuad(
  candidateQuad: Quad,
  options?: { liveBadge?: string | null; selectedPin?: number | null },
): void {
  const p = useImageStore.getState().perspective;
  if (!p || p.mode !== 'quad') return;
  const clamped = clampPerspectiveQuadTransition(p.quad, candidateQuad);
  useImageStore.setState({
    perspective: {
      ...p,
      quad: clamped,
      selectedPin: options?.selectedPin !== undefined ? options.selectedPin : p.selectedPin,
      liveBadge: options?.liveBadge !== undefined ? options.liveBadge : p.liveBadge,
    },
  });
}

/** 矢印キーによる遠近の補正微調整（`quad`：選択ピン／全体 1px・⇧10px、`sliders`：垂直・水平 ±1・⇧±10）。 */
export function nudgePerspective(key: string, shift: boolean): boolean {
  const p = useImageStore.getState().perspective;
  const view = useImageStore.getState().view;
  if (!p || !view) return false;
  const step = shift ? 10 : 1;
  if (p.mode === 'sliders') {
    if (key === 'ArrowUp') {
      updatePerspectiveSliders({ vertical: p.vertical + step });
      return true;
    }
    if (key === 'ArrowDown') {
      updatePerspectiveSliders({ vertical: p.vertical - step });
      return true;
    }
    if (key === 'ArrowRight') {
      updatePerspectiveSliders({ horizontal: p.horizontal + step });
      return true;
    }
    if (key === 'ArrowLeft') {
      updatePerspectiveSliders({ horizontal: p.horizontal - step });
      return true;
    }
    return false;
  }
  if (!p.quadBounds) return false;
  let dx = 0;
  let dy = 0;
  if (key === 'ArrowLeft') dx = -step;
  else if (key === 'ArrowRight') dx = step;
  else if (key === 'ArrowUp') dy = -step;
  else if (key === 'ArrowDown') dy = step;
  else return false;
  const du = dx / Math.max(1, p.quadBounds.w);
  const dv = dy / Math.max(1, p.quadBounds.h);
  const cand: [Vec2, Vec2, Vec2, Vec2] = [p.quad[0], p.quad[1], p.quad[2], p.quad[3]];
  if (p.selectedPin !== null && p.selectedPin >= 0 && p.selectedPin < 4) {
    const pt = cand[p.selectedPin]!;
    cand[p.selectedPin] = [pt[0] + du, pt[1] + dv];
  } else {
    for (let i = 0; i < 4; i++) {
      cand[i] = [cand[i]![0] + du, cand[i]![1] + dv];
    }
  }
  updatePerspectiveQuad(cand);
  return true;
}

/** 遠近の補正を現在の方式の初期値（スライダー 0 または 4 隅恒等）へリセットする。 */
export function resetPerspective(): void {
  const p = useImageStore.getState().perspective;
  if (!p) return;
  const next: PerspectiveSession =
    p.mode === 'sliders'
      ? {
          ...p,
          vertical: 0,
          horizontal: 0,
          aspect: 0,
          canvas: 'crop',
          dragSnapshot: null,
          liveBadge: null,
        }
      : {
          ...p,
          quad: UNIT_QUAD,
          selectedPin: null,
          dragSnapshot: null,
          liveBadge: null,
        };
  useImageStore.setState({ perspective: next });
  if (next.mode === 'sliders') {
    dispatchPerspectivePreview(next);
  }
}

/** 遠近の補正を 1 回の Undo で確定する（`［適用］`・`↵`）。未変更なら 0 操作で静かに閉じる。 */
export function confirmPerspective(): boolean {
  const p = useImageStore.getState().perspective;
  if (!p) return false;
  if (isPerspectiveUnchanged(p)) {
    cancelPerspective();
    return true;
  }
  const img = live();
  useImageStore.setState({ perspective: null });
  const tools = useToolStore.getState();
  if (tools.tool === 'perspective') {
    tools.setTool(p.returnTool);
  }
  if (!img) return false;

  const prevGen = img.perspectivePreviewGen;
  img.perspectivePreviewGen++;
  img.pendingPerspectivePreview = null;
  img.perspectivePreviewInFlight = false;
  img.perspectivePreviewFlyingSeq = null;
  img.perspectiveHasPreviewed = false;
  img.perspectiveQueuedDirect = false;
  img.activePerspectiveUnwarped = null;
  img.perspectiveUnwarpedConfirmed = null;
  removeDeferredPerspectivePreviews(img, prevGen);

  const step = buildPerspectiveStep(p, 'step', false);
  img.ctx.send([{ step }], {
    selectCreated: p.node === null,
    selectCreatedOp: 'image.perspective',
  });
  img.ctx.syncPending();
  return true;
}

/** 遠近の補正を中止し、送信済み仮更新があれば `cancelPreview` で 0 汚染破棄する（`［やめる］`・`esc`）。 */
export function cancelPerspective(): boolean {
  const p = useImageStore.getState().perspective;
  const img = live();
  const hadRuntime = img
    ? img.perspectiveHasPreviewed ||
      img.perspectiveQueuedDirect ||
      img.pendingPerspectivePreview !== null
    : false;
  if (!p && !hadRuntime) return false;

  if (p) {
    useImageStore.setState({ perspective: null });
    const tools = useToolStore.getState();
    if (tools.tool === 'perspective') {
      tools.setTool(p.returnTool);
    }
  }
  if (img) {
    clearPerspectivePreviewOnRust(img);
  }
  return true;
}

// ===== ゆがみ（Y、`image.liquify` v1、`Step::LiquifyStream`。M24 段 6） =====

export type LiquifyTargetBlockReason =
  'hidden' | 'locked' | 'adjustment' | 'passThrough' | 'resizedGroup' | 'downstreamGeometry';

/** ゆがみ（Y）の現在対象を判定する（平坦メインチェーン・背景・画素／画像／分離グループを許可）。 */
export function resolveLiquifyTarget(
  layers: EditLayerTreeDto | null | undefined,
  doc: EditorDoc,
  selectedLayerId: number | null,
): { ok: true; target: EditPaintTargetDto } | { ok: false; reason: LiquifyTargetBlockReason } {
  if (!isLayerDocument(layers) || !layers) {
    return { ok: true, target: { type: 'backboneTail' } };
  }
  if (selectedLayerId === null) {
    if (hasDownstreamGeometryForBackground(layers, doc)) {
      return { ok: false, reason: 'downstreamGeometry' };
    }
    return { ok: true, target: { type: 'background' } };
  }
  const layer = findLayer(layers, selectedLayerId);
  if (!layer) {
    return { ok: true, target: { type: 'background' } };
  }
  if (isEffectivelyLocked(layers, layer)) {
    return { ok: false, reason: 'locked' };
  }
  if (!isEffectivelyVisible(layers, layer)) {
    return { ok: false, reason: 'hidden' };
  }
  if (layer.kind === 'passThroughGroup') {
    return { ok: false, reason: 'passThrough' };
  }
  if (layer.kind === 'adjustment') {
    return { ok: false, reason: 'adjustment' };
  }
  if (hasDownstreamGeometryForLayer(layers, doc, layer)) {
    return { ok: false, reason: 'downstreamGeometry' };
  }
  const anc = ancestorIsolatedGroupInfo(layers, layer);
  if (anc.hasResizedAncestor) {
    return { ok: false, reason: 'resizedGroup' };
  }
  return { ok: true, target: { type: 'layer', node: layer.id } };
}

function liquifyNodeHasStrokes(doc: EditorDoc, nodeId: number): boolean {
  const node = doc.nodes[nodeId];
  if (!node || node.op !== 'image.liquify' || !node.enabled || node.meta?.locked) return false;
  if (node.log?.field === 'strokes') return node.log.count > 0;
  const raw = paramsOf(node).strokes;
  return Array.isArray(raw) && raw.length > 0;
}

/** 現在の対象が持つ有効・非ロックかつ非空の `image.liquify` ノード ID 列（`［すべてリセット］` 用。M2）。 */
export function liquifyTargetNodes(
  layers: EditLayerTreeDto | null | undefined,
  doc: EditorDoc,
  selectedLayerId: number | null,
): number[] {
  const isBranchStepOp = (n: NonNullable<EditorDoc['nodes'][number]>): boolean =>
    n.op === 'image.liquify' ||
    n.op === 'image.transform' ||
    n.op === 'image.warp' ||
    n.op === 'image.resize' ||
    n.op === 'paint.actions' ||
    (n.op === 'layer.blend' && n.meta?.role === 'selectionTransform');

  const collectChain = (
    tailId: number | null | undefined,
    stopNodeId: number | null = null,
  ): number[] => {
    const out: number[] = [];
    const seen = new Set<number>();
    let cur: number | null | undefined = tailId;
    while (cur != null && cur !== stopNodeId && !seen.has(cur)) {
      seen.add(cur);
      const n = doc.nodes[cur];
      if (!n || !isBranchStepOp(n)) break;
      if (n.op === 'image.liquify' && liquifyNodeHasStrokes(doc, cur)) {
        out.push(cur);
      }
      const inp = n.inputs[0];
      cur = inp && inp.from === 'node' ? inp.id : null;
    }
    return out;
  };
  if (!isLayerDocument(layers) || !layers) {
    return doc.order.filter((id) => liquifyNodeHasStrokes(doc, id));
  }
  if (selectedLayerId === null) {
    // 背景プリアンブル：先頭ルートレイヤーの inputs[0] から rootInput まで遡り、SelectionTransform や無効化変形越しでも全収集（M2）
    const stopId = layers.rootInput.from === 'node' ? layers.rootInput.id : null;
    const firstRoot = layers.layers.find((l) => l.chain.type === 'root' && l.indexInChain === 0);
    const firstRootIn0 = firstRoot ? doc.nodes[firstRoot.id]?.inputs[0] : undefined;
    const tail =
      firstRootIn0 && firstRootIn0.from === 'node'
        ? firstRootIn0.id
        : (layers.rootLiquifyNode ??
          layers.rootWarpNode ??
          layers.rootTransformNode ??
          layers.rootPaintNode);
    return collectChain(tail, stopId);
  }
  const layer = findLayer(layers, selectedLayerId);
  if (!layer) return [];
  if (
    isEffectivelyLocked(layers, layer) ||
    layer.kind === 'passThroughGroup' ||
    layer.kind === 'adjustment'
  ) {
    return [];
  }
  const blendNode = doc.nodes[layer.id];
  let branchIn = blendNode?.inputs[1];
  // ClippedBase：外側 layer.blend.inputs[1] から atop 連鎖を inputs[0] へ遡って内側 L0_place.inputs[1] を得る（M2）
  if (layer.clippedBase && branchIn && branchIn.from === 'node') {
    const seenClip = new Set<number>();
    let curId: number | null = branchIn.id;
    while (curId !== null && !seenClip.has(curId)) {
      seenClip.add(curId);
      const cn: EditorDoc['nodes'][number] | undefined = doc.nodes[curId];
      if (!cn || cn.op !== 'layer.blend') break;
      if (paramsOf(cn).composite === 'atop') {
        const prevIn: (typeof cn.inputs)[number] | undefined = cn.inputs[0];
        curId = prevIn && prevIn.from === 'node' ? prevIn.id : null;
        continue;
      }
      branchIn = cn.inputs[1];
      break;
    }
  }
  const tail =
    branchIn && branchIn.from === 'node'
      ? branchIn.id
      : (layer.liquifyNode ??
        layer.warpNode ??
        layer.transformNode ??
        layer.resizeNode ??
        layer.paintNode);
  return collectChain(tail);
}

/** ゆがみ（Y）のブロック理由に対応する自然な日本語メッセージを返す。 */
function liquifyBlockMessage(reason: LiquifyTargetBlockReason): string {
  switch (reason) {
    case 'hidden':
      return t.transform.liquifyHiddenBlocked;
    case 'locked':
      return t.transform.liquifyLockedBlocked;
    case 'adjustment':
      return t.transform.liquifyAdjustmentBlocked;
    case 'passThrough':
      return t.transform.passThroughBlocked;
    case 'resizedGroup':
      return t.transform.liquifyResizedGroupBlocked;
    case 'downstreamGeometry':
      return t.transform.liquifyDownstreamGeometryBlocked;
  }
}

/** ゆがみ（Y）のストリーミングドラッグを開始し、初回チャンク（`skipFirst: false`）を送出する。 */
export function liquifyStreamStart(fixedPt: Point): boolean {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.transform.framesUnavailable);
    return false;
  }
  const decision = resolveLiquifyTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(liquifyBlockMessage(decision.reason));
    return false;
  }
  const tools = useToolStore.getState();
  const startPt: Point = [Math.round(fixedPt[0]), Math.round(fixedPt[1])];

  if (img.activeRetouch !== null) {
    imageLifecycle().cancelRetouchStream();
  }
  if (s.perspective) cancelPerspective();
  if (s.freeTransform) imageLifecycle().cancelFreeTransform();
  imageLifecycle().strokeCancel();
  imageLifecycle().cancelGradientDrag();
  imageLifecycle().sealLayerTransform();
  imageLifecycle().sealLayerBlend();

  const builder = new LiquifyStreamBuilder({
    tool: resolveLiquifyEngineTool(tools.liquifySubtool, tools.liquifyTwirlDir),
    size: tools.liquifySize,
    hardness: tools.liquifyHardness,
    strength: tools.liquifyStrength,
    spacing: tools.liquifySpacing,
  });
  builder.start(startPt);
  const gen = ++img.retouchStreamGen;
  img.activeRetouch = {
    kind: 'liquify',
    builder,
    target: decision.target,
    filter: tools.liquifyFilter,
    edge: tools.liquifyEdge,
    gen,
    inFlight: false,
    provisionalDirty: false,
    completedChunks: 0,
    finishing: false,
    finishSent: false,
  };
  useImageStore.setState({ liquifyStreaming: true });
  flushRetouchStream(img);
  return img.activeRetouch?.gen === gen;
}

/** ゆがみドラッグ中の `1/256 px` キャンバス座標列をバッファへ追加し、単一 in-flight で合流送出する。 */
export function liquifyStreamMove(fixedPoints: readonly Point[]): void {
  const img = live();
  const stream = img?.activeRetouch;
  if (!img || !stream || stream.kind !== 'liquify') return;
  let added = false;
  for (const p of fixedPoints) {
    if (stream.builder.add(p)) added = true;
  }
  if (added) {
    flushRetouchStream(img);
  }
}

/** ゆがみドラッグを終了して 1 操作確定する（`pointerup`・FIFO 終了ゲート経由）。 */
export function liquifyStreamEnd(): void {
  const img = live();
  const stream = img?.activeRetouch;
  if (!img || !stream || stream.kind !== 'liquify') return;
  img.activeRetouch = null;
  useImageStore.setState({ liquifyStreaming: false });

  if (!stream.provisionalDirty) {
    const tail = stream.builder.takeChunk();
    if (!tail) return;
    img.ctx.push([
      {
        step: {
          type: 'liquifyStream',
          target: stream.target,
          strokes: [tail],
          filter: stream.filter,
          edge: stream.edge,
          stream: false,
        },
      },
    ]);
    return;
  }

  stream.finishing = true;
  img.finishingRetouch = stream;
  if (!stream.inFlight) {
    sendStreamFinish(img, stream);
  } else {
    img.ctx.syncPending();
  }
}

/** 進行中のゆがみストリーミングドラッグを即座に打ち切り（0 汚染 `cancelPreview`）。 */
export function cancelLiquifyStream(): boolean {
  const img = live();
  if (img?.activeRetouch?.kind === 'liquify' || useImageStore.getState().liquifyStreaming) {
    return imageLifecycle().cancelRetouchStream();
  }
  return false;
}

/** 現在の対象に適用されている `image.liquify` ノードのストロークを 1 回の Undo で全消去する（`［すべてリセット］`）。 */
export function resetLiquifyForCurrentTarget(): boolean {
  const img = opened();
  if (!img) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const nodes = liquifyTargetNodes(s.view?.layers, es.doc, s.selectedLayerId);
  if (nodes.length === 0) return false;
  cancelLiquifyStream();
  const step: EditStepDto =
    nodes.length === 1
      ? {
          type: 'commit',
          mode: 'step',
          edit: { type: 'setParam', node: nodes[0]!, key: 'strokes', value: [] },
        }
      : {
          type: 'commit',
          mode: 'step',
          edit: {
            type: 'setMultiParams',
            updates: nodes.map((node) => ({ node, key: 'strokes', value: [] })),
          },
        };
  return img.ctx.push([{ step }]);
}
