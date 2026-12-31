/**
 * 画像エディタのキー（design.md §6 の「画像エディタ」の列。種類によらないキーは `../editorKeys.ts`）。
 *
 * メニューが送ったキー（離したキーが来ない、あるいはライブラリ向けの「ループを試聴（L）」等）では、
 * 押している間だけのツール・比較・1 文字ツールキーを起動しない。
 *
 * | キー | 動き |
 * |---|---|
 * | V・Y・C / ⇧C・H・I | 移動・ゆがみ・切り抜き／遠近の補正・手のひら・スポイト |
 * | ⌘T | 自由変形を開始（選択あり時は選択範囲内の画素を 1 単位として変形） |
 * | M / ⇧M・L / ⇧L・W / ⇧W | 図形選択・パス選択・色とブラシ選択（⇧ で組内サイクル） |
 * | B / ⇧B・E・G / ⇧G | 柔らかいブラシ／ペン・消しゴム・塗りつぶし／グラデーション |
 * | J / ⇧J・S・R / ⇧R・O / ⇧O | スポット修復／修復ブラシ・コピースタンプ・指先／ぼかし／シャープ・覆い焼き／焼き込み／スポンジ |
 * | 移動ツールの間（キャンバス側）：矢印（⇧ で 10px） | 選択レイヤーを 1px / 10px 移動（`merge`） |
 * | Q | オーバーレイ表示切替 |
 * | ⌘A・⌘D・⇧⌘I | すべて選択・選択解除・選択範囲を反転（⌘I 情報パネルと非衝突） |
 * | 自由変形・ワープ・遠近の補正の間：矢印（⇧ で 10px）・↵・esc | 枠／制御点／ピン／スライダーを動かす・適用・ドラッグ中ロールバック／やめる |
 * | 切り抜きの間：矢印（⇧ で 10px）・↵・esc | 枠を動かす・切り抜く・やめる |
 * | Space（押している間） | 手のひら |
 * | ⌥（押している間） | スポイト（柔らかいブラシ・ペン・消しゴム・塗りつぶし・グラデーション時。選択ツール・修正ツール中は各ツール優先） |
 * | [ ] / ⇧[ ⇧]（JIS/US 安全・比較 `\`/`¥`/`IntlYen` 非衝突） | M23 柔らかいブラシ・修正・ゆがみ：適応刻み＆硬さ ±10%／ドットペン・ドット消しゴム・ブラシで選ぶ：±1／±10／非ブラシ：無反応 |
 * | ← → | 前・次のコマ（アニメの画像） |
 * | ⌘0・⌘1・⌘+・⌘− | 全体を表示・100%・拡大・縮小（表示メニューの項目もこのキー） |
 * | ⌘R | 定規の表示切替 |
 * | ⌫ | ① 文字入力 → ② 多角形 1 点戻し → ③ `data-key-owner` → ④ 右パネル内フォーカス時は操作削除 → ⑤ キャンバス＆選択あり時は選択範囲を消す |
 * | esc | 比較中 →（ポップオーバーは各部品）→ 作成中パス／グラデ／変形・遠近ドラッグ 1 段ロールバック → 描画・修正・ゆがみストリーミング中止 → WB・切り抜き・自由変形・ワープ・遠近の補正 → L4 編集パネル → 選択範囲解除 → 閉じる |
 */

import { isKeyControl, isReplayed } from '../../../lib/keys';
import type { EditorKindKeys } from '../editorKeys';
import { useEditorStore } from '../editorStore';
import { isParamDragging } from '../paramSend';
import {
  activateBrushGroup,
  activateHealGroup,
  activatePaintFillGroup,
  activateRetouchSubgroup,
  activateSelectionToolGroup,
  activateVectorShapeTool,
  addPixelLayer,
  applySelectionErase,
  cancelActiveGuideDrag,
  cancelCrop,
  cancelFreeTransform,
  cancelFreeTransformDrag,
  cancelGradientDrag,
  cancelLayerEffectsPreview,
  cancelLayerShapePreview,
  cancelLayerTextPreview,
  cancelLayerTransformDrag,
  cancelLiquifyStream,
  cancelMlOperation,
  cancelPenCreateDraft,
  cancelPenHandleDrag,
  cancelPerspective,
  cancelPerspectiveDrag,
  cancelRetouchStream,
  cancelSelectionDraft,
  cancelShapeCreateDraft,
  cancelShapeHandleDrag,
  cancelTextBoxDrag,
  cancelTextEdit,
  cancelWhiteBalancePick,
  canUseEraser,
  clearActiveSnapLines,
  clearNodeMaskOverlay,
  clearSamPoints,
  clearSelection,
  closeFloatingEditor,
  commitPenCreateDraft,
  commitSelectionPolygon,
  commitTextEdit,
  confirmCrop,
  confirmFreeTransform,
  confirmPerspective,
  confirmSamSelection,
  deleteActiveGuideOrSelection,
  deleteSelectedPenAnchor,
  duplicateSelectedLayer,
  editorActualSize,
  editorFit,
  editorZoom,
  groupSelectedLayers,
  invertSelection,
  isDraggingSelectionDraft,
  isGuideDragging,
  isMultiFrameImage,
  moveSelectedLayerInChain,
  nudgeCropRect,
  nudgeFreeTransform,
  nudgePerspective,
  nudgeSelectedLayer,
  popSelectionPolygonPoint,
  removeSelectedLayer,
  selectAdjacentLayer,
  selectAllImage,
  selectTool,
  setSourcePickMode,
  setTemporaryTool,
  setTextDragBox,
  startCompare,
  startFreeTransformFromShortcut,
  stepEditorFrame,
  stopCompare,
  stopMaskPaintMode,
  strokeCancel,
  targetPixelFormat,
  toggleLayerClipped,
  toggleMaskOverlay,
  toggleMaskOverlayTone,
  ungroupSelectedLayer,
  useImageStore,
} from './imageStore';
import {
  type EditorTool,
  isM23SoftBrushTool,
  isMultiFrameUnsupportedTool,
  isPixelBrushTool,
  type SelectionToolGroup,
  useToolStore,
} from './toolStore';

function focusEditorStage(): void {
  if (typeof document === 'undefined') return;
  document.querySelector<HTMLElement>('[data-editor-stage]')?.focus({ preventScroll: true });
}

const SINGLE_TOOL_KEYS: Record<string, EditorTool> = {
  v: 'move',
  y: 'liquify',
  e: 'eraser',
  s: 'cloneStamp',
  t: 'text',
  p: 'vectorPen',
  i: 'eyedropper',
  h: 'hand',
};

const SELECTION_GROUP_KEYS: Record<string, SelectionToolGroup> = {
  m: 'shape',
  l: 'path',
  w: 'colorBrush',
};

/** ⌥ で一時的にスポイトにするツール（選択ツールは ⌥＝引く、修復・コピースタンプは ⌥＝ソース指定を優先するため含めない）。 */
const PAINTING: readonly EditorTool[] = ['softBrush', 'pen', 'eraser', 'fill', 'gradient'];

/**
 * ブラシの大きさ／硬さのキー（[ は −1、] は +1、ほかは 0）。⇧ を押すと `key` は { } になる（US・JIS とも）。
 * `key` が括弧でない配列では、キーの位置（`code`）で見る。
 */
function bracketOf(e: KeyboardEvent, key: string): number {
  if (key === '[' || key === '{') return -1;
  if (key === ']' || key === '}') return 1;
  if (e.code === 'BracketLeft') return -1;
  if (e.code === 'BracketRight') return 1;
  return 0;
}

/** イベントの発生元または現在のフォーカスが右パネルまたは案 L4 フローティング編集パネルの中にあるか（⌫ 優先順位④・S-M1）。 */
function isInSidePanel(target: EventTarget | null): boolean {
  const selector = '[data-editor-panel], [data-editor-floating]';
  if (target instanceof Element && target.closest(selector) !== null) return true;
  if (
    typeof document !== 'undefined' &&
    document.activeElement instanceof Element &&
    document.activeElement.closest(selector) !== null
  ) {
    return true;
  }
  return false;
}

/** 右パネルが 1 枚画像エディタの「レイヤー」タブを表示中か。 */
function isLayersTabActive(): boolean {
  const es = useEditorStore.getState();
  const is = useImageStore.getState();
  return es.panel === 'ops' && is.rightTab === 'layers' && !isMultiFrameImage(is.view, es.source);
}

/** ⌘ の組み合わせ（表示・選択・レイヤー操作。⌥⌘ を含むため非 ⌥ ショートカットは `!e.altKey` を明示する）。 */
function meta(e: KeyboardEvent, key: string): boolean {
  const s = useImageStore.getState();
  if (s.mlBusy !== null) return true;
  const es = useEditorStore.getState();
  const multiFrame = isMultiFrameImage(s.view, es.source);

  // インライン文字編集中：⌘Enter で確定、その他のレイヤー／変形系 ⌘ ショートカットを遮断
  if (s.textEdit !== null) {
    if (!e.altKey && !e.shiftKey && key === 'Enter') {
      commitTextEdit();
      focusEditorStage();
      return true;
    }
    if (!e.altKey && (key === 'a' || e.code === 'KeyA') && !e.shiftKey) {
      return selectAllImage();
    }
    if (
      key === 'ArrowUp' ||
      key === 'ArrowDown' ||
      e.code === 'KeyG' ||
      e.code === 'KeyJ' ||
      e.code === 'KeyN' ||
      e.code === 'KeyT' ||
      e.code === 'KeyD' ||
      (e.code === 'KeyI' && e.shiftKey)
    ) {
      return true;
    }
  }

  // ベクターペン新規パス描画中：⌘Enter で確定
  if (s.penCreateDraft !== null && !e.altKey && !e.shiftKey && key === 'Enter') {
    commitPenCreateDraft();
    return true;
  }

  // ⌥⌘↑ / ⌥⌘↓：レイヤータブ表示中は前面（↑）／背面（↓）へ 1 段移動
  if (e.altKey && !e.shiftKey && (key === 'ArrowUp' || key === 'ArrowDown')) {
    if (isLayersTabActive()) {
      moveSelectedLayerInChain(key === 'ArrowUp' ? -1 : 1);
      return true;
    }
    return false;
  }

  // ⌥⌘G：クリッピングマスク作成／解除（macOS では e.key が '©' 等に化けるため e.code === 'KeyG' で判定）
  if (e.altKey && !e.shiftKey && (e.code === 'KeyG' || key === 'g')) {
    if (!multiFrame && es.phase === 'open') toggleLayerClipped();
    return true;
  }

  if (e.altKey) return false;

  // レイヤー操作（複数フレーム時も背後ライブラリへ漏らさないため true で消費する）
  if (!e.shiftKey && (e.code === 'KeyJ' || key === 'j')) {
    if (!multiFrame && es.phase === 'open') duplicateSelectedLayer();
    return true;
  }
  if (!e.shiftKey && (e.code === 'KeyG' || key === 'g')) {
    if (!multiFrame && es.phase === 'open') groupSelectedLayers();
    return true;
  }
  if (e.shiftKey && (e.code === 'KeyG' || key === 'g')) {
    if (!multiFrame && es.phase === 'open') ungroupSelectedLayer();
    return true;
  }
  if (e.shiftKey && (e.code === 'KeyN' || key === 'n')) {
    if (!multiFrame && es.phase === 'open') addPixelLayer();
    return true;
  }
  if (!e.shiftKey && (e.code === 'KeyT' || key === 't')) {
    if (es.phase === 'open') startFreeTransformFromShortcut();
    return true;
  }
  if (!e.shiftKey && (e.code === 'KeyR' || key === 'r')) {
    if (es.phase === 'open') useToolStore.getState().toggleRulersVisible();
    return true;
  }

  if (key === '0') {
    editorFit();
    return true;
  }
  if (key === '1' && !e.shiftKey) {
    editorActualSize();
    return true;
  }
  if (key === '=' || key === '+' || key === ';') {
    editorZoom(1);
    return true;
  }
  if (key === '-') {
    editorZoom(-1);
    return true;
  }
  if ((key === 'a' || e.code === 'KeyA') && !e.shiftKey) {
    if (s.maskPaintMode !== null) return true;
    return selectAllImage();
  }
  if ((key === 'd' || e.code === 'KeyD') && !e.shiftKey) {
    if (s.maskPaintMode !== null) return true;
    clearSelection();
    return true;
  }
  if ((key === 'i' || e.code === 'KeyI') && e.shiftKey) {
    if (s.maskPaintMode !== null) return true;
    invertSelection();
    return true;
  }
  return false;
}

/**
 * 比較ホールドキー押下判定（M19 段 7 C8）：
 * JIS キーボードでは `]` / `}` が `e.code === 'Backslash'` を送るため、`]` / `}` を必ず除外し、
 * `e.code === 'Backslash'` 単独判定は禁止する。
 */
export function isCompareHoldKeyDown(e: KeyboardEvent): boolean {
  if (e.metaKey || e.ctrlKey || e.altKey) return false;
  if (e.key === ']' || e.key === '}') return false;
  return e.key === '\\' || e.key === '¥' || e.key === '|' || e.code === 'IntlYen';
}

/**
 * 比較ホールドキー離し判定（M19 段 7 C8）：
 * `Shift` を先に離してから `\` / `¥` を離しても確実に解除されるよう、比較中のみ `Backslash` も含める。
 */
export function isCompareHoldKeyUp(e: KeyboardEvent): boolean {
  return (
    e.key === '\\' ||
    e.key === '¥' ||
    e.key === '|' ||
    e.code === 'IntlYen' ||
    e.code === 'Backslash'
  );
}

/**
 * `isKeyControl` ガードより前で受けるキー（C8・M21 5 段階優先順位②）：
 * - スライダー・ボタン・カスタム調整部品上でも `\` / `⇧\` 比較ホールドと、比較中 → 作成中パス／グラデ／ドラッグ → WB スポイト中の Escape が効く。
 * - 多角形選択の作成中は `data-key-owner`（優先順位③）より先に `Backspace`/`Delete`（優先順位②：1 点戻し）と `Enter`（確定）を受ける。
 */
function preDown(e: KeyboardEvent): boolean {
  const s = useImageStore.getState();
  if (
    s.textEdit !== null &&
    (e.metaKey || e.ctrlKey) &&
    !e.altKey &&
    !e.shiftKey &&
    e.key === 'Enter'
  ) {
    commitTextEdit();
    focusEditorStage();
    return true;
  }
  if (!e.metaKey && !e.ctrlKey && !e.altKey) {
    if (e.key === 'Escape') {
      // M27-1：ガイド作成／移動ドラッグ中は最優先でロールバック中止（エディタ終了や他モード解除へ漏らさない）
      if (cancelActiveGuideDrag()) {
        return true;
      }
      // design.md §6：比較中 → ML 推論中止 → 作成中パス／グラデ／ドラッグ → 文字編集 → 描画 → WB スポイトの順で解除
      if (s.compare && s.compare.source !== 'wbPick') {
        stopCompare();
        return true;
      }
      if (s.mlBusy !== null) {
        cancelMlOperation();
        return true;
      }
      if (useToolStore.getState().tool === 'sam' && s.samPoints.length > 0) {
        clearSamPoints();
        return true;
      }
      if (s.selectionDraft) {
        cancelSelectionDraft();
        return true;
      }
      if (s.gradientDraft && cancelGradientDrag()) {
        return true;
      }
      if (cancelLayerTransformDrag()) {
        return true;
      }
      if (cancelFreeTransformDrag()) {
        return true;
      }
      if (cancelPerspectiveDrag()) {
        return true;
      }
      if (cancelTextBoxDrag()) {
        return true;
      }
      if (s.textDragBox) {
        setTextDragBox(null);
        clearActiveSnapLines();
        return true;
      }
      if (s.textEdit && cancelTextEdit()) {
        focusEditorStage();
        return true;
      }
      if (cancelLayerTextPreview()) {
        return true;
      }
      if (cancelShapeCreateDraft()) {
        return true;
      }
      if (cancelShapeHandleDrag()) {
        return true;
      }
      if (cancelPenHandleDrag()) {
        return true;
      }
      if (cancelPenCreateDraft()) {
        return true;
      }
      if (cancelLayerShapePreview()) {
        return true;
      }
      if (cancelLayerEffectsPreview()) {
        return true;
      }
      if (s.drawing && strokeCancel()) {
        return true;
      }
      if (s.retouchStreaming && cancelRetouchStream()) {
        return true;
      }
      if (s.liquifyStreaming && cancelLiquifyStream()) {
        return true;
      }
      if (s.maskPaintMode) {
        stopMaskPaintMode();
        return true;
      }
      if (s.whiteBalancePick) {
        cancelWhiteBalancePick();
        return true;
      }
      if (
        !s.crop &&
        !s.freeTransform &&
        !s.perspective &&
        !s.drawing &&
        !s.retouchStreaming &&
        !s.liquifyStreaming &&
        s.floatingEditor !== null
      ) {
        closeFloatingEditor();
        return true;
      }
      return false;
    }
    if (e.key === 'Backspace' || e.key === 'Delete') {
      // M27-1：ガイドドラッグ中・ガイド選択中はレイヤー削除や選択範囲消去より先にガイドのみを削除する
      if (isGuideDragging() && deleteActiveGuideOrSelection()) {
        return true;
      }
      const onGuideTarget =
        e.target instanceof HTMLElement && e.target.closest('[data-guide-id]') !== null;
      const canDeleteSelectedGuide =
        s.selectedGuideId !== null &&
        s.selectionDraft === null &&
        s.penCreateDraft === null &&
        s.crop === null &&
        s.freeTransform === null &&
        s.perspective === null &&
        s.textEdit === null &&
        s.maskPaintMode === null &&
        s.whiteBalancePick === null &&
        s.compare === null &&
        s.temporary === null &&
        s.transformDraft === null &&
        useToolStore.getState().guidesVisible &&
        useToolStore.getState().tool === 'move' &&
        !isInSidePanel(e.target) &&
        (onGuideTarget || !isKeyControl(e.target));
      if (canDeleteSelectedGuide && deleteActiveGuideOrSelection()) {
        return true;
      }
    }
    if (s.selectionDraft?.kind === 'polygon') {
      if (e.key === 'Backspace' || e.key === 'Delete') {
        popSelectionPolygonPoint();
        return true;
      }
      if (e.key === 'Enter') {
        commitSelectionPolygon();
        return true;
      }
    }
    if (s.penCreateDraft !== null) {
      if (e.key === 'Backspace' || e.key === 'Delete') {
        return deleteSelectedPenAnchor();
      }
      if (e.key === 'Enter') {
        commitPenCreateDraft();
        return true;
      }
    }
    if (
      useToolStore.getState().tool === 'sam' &&
      s.samPoints.length > 0 &&
      e.key === 'Enter' &&
      !isKeyControl(e.target)
    ) {
      confirmSamSelection();
      return true;
    }
  }
  if (s.mlBusy !== null) return false;
  if (!isCompareHoldKeyDown(e)) return false;
  if (isReplayed(e) || isParamDragging()) return false;
  if (
    s.crop ||
    s.freeTransform !== null ||
    s.perspective !== null ||
    s.textEdit !== null ||
    s.textDragBox !== null ||
    s.shapeCreateDraft !== null ||
    s.shapeHandleDraft !== null ||
    s.penCreateDraft !== null ||
    s.penHandleDraft !== null ||
    s.drawing ||
    s.retouchStreaming ||
    s.liquifyStreaming ||
    s.gradientDraft !== null ||
    s.whiteBalancePick ||
    s.transformDraft !== null ||
    isGuideDragging() ||
    isDraggingSelectionDraft(s.selectionDraft)
  ) {
    return false;
  }
  if (e.repeat) return true;
  const es = useEditorStore.getState();
  if (es.phase !== 'open') return false;
  const beforeOp = e.shiftKey || e.key === '|';
  if (beforeOp) {
    if (es.selected === null) return false;
    void startCompare('beforeOp', 'key');
    return true;
  }
  if (es.doc.order.length === 0) return false;
  void startCompare('original', 'key');
  return true;
}

/** ⌘・⌃ のないキー。 */
function down(e: KeyboardEvent, key: string): boolean | null {
  const s = useImageStore.getState();
  // ML 推論中は単独呼び出しでもすべての編集・ツール・レイヤー操作キーを遮断する（Esc は推論中止のみ）
  if (s.mlBusy !== null) {
    if (key === 'Escape') cancelMlOperation();
    return true;
  }
  // インライン文字編集セッション有効中：フォーカスが一時的に textarea 外にあっても
  // 単文字ツール切替（V/H/B/E/T/U/P/Q/\ 等）・Space 手のひら・矢印移動・⌫ レイヤー削除を完全に遮断する（M25 段 5）
  if (s.textEdit !== null) {
    if (key === 'Escape') {
      if (cancelTextBoxDrag()) return true;
      cancelTextEdit();
      focusEditorStage();
      return true;
    }
    if (key === 'Tab') return false;
    if (
      (key === 'Enter' || key === ' ') &&
      e.target instanceof HTMLElement &&
      e.target.closest('button, a[href], [role="button"], [role="tab"]') !== null
    ) {
      return false;
    }
    return true;
  }
  // 多角形選択の入力中：↵ で確定・⌫ で直前 1 点戻し（優先順位②）・esc で中止
  if (s.selectionDraft?.kind === 'polygon') {
    if (key === 'Enter') {
      commitSelectionPolygon();
      return true;
    }
    if (key === 'Backspace' || key === 'Delete') {
      popSelectionPolygonPoint();
      return true;
    }
    if (key === 'Escape') {
      cancelSelectionDraft();
      return true;
    }
  }
  // 自由変形・ワープの確定モード：矢印で移動（1px／⇧10px）・↵ で確定・esc でやめる
  if (s.freeTransform) {
    if (key === 'Enter') {
      confirmFreeTransform();
      return true;
    }
    if (key === 'Escape') {
      cancelFreeTransform();
      return true;
    }
    if (!e.altKey && !isInSidePanel(e.target) && nudgeFreeTransform(key, e.shiftKey)) {
      return true;
    }
  }
  // 遠近の補正の確定モード：矢印で微調整・↵ で適用・esc でやめる
  if (s.perspective) {
    if (key === 'Enter') {
      confirmPerspective();
      return true;
    }
    if (key === 'Escape') {
      cancelPerspective();
      return true;
    }
    if (!e.altKey && !isInSidePanel(e.target) && nudgePerspective(key, e.shiftKey)) {
      return true;
    }
  }
  // 切り抜きの枠：矢印で動かす・↵ で切り抜く・esc でやめる
  if (s.crop) {
    if (key === 'Enter') {
      confirmCrop();
      return true;
    }
    if (key === 'Escape') {
      cancelCrop();
      return true;
    }
    if (!e.altKey && nudgeCropRect(key, e.shiftKey)) return true;
  }
  // 押している間だけのツール（メニューが送ったキーでは替えない：離したキーが来ず、戻らなくなる）
  // 確定済みマスクブラシ編集（［ブラシで直す］）中は ⌥＝減算ブラシを優先するためスポイトにしない
  // コピースタンプ／修復ブラシ中は ⌥＝ソース指定モード（スポイトへ切り替えない）
  if (key === 'Alt') {
    if (isReplayed(e)) return false;
    const curTool = useToolStore.getState().tool;
    if (s.maskPaintMode === null && PAINTING.includes(curTool)) {
      setTemporaryTool('eyedropper');
    } else if (s.maskPaintMode === null && (curTool === 'cloneStamp' || curTool === 'healBrush')) {
      setSourcePickMode(true);
    }
    return true;
  }
  if (e.altKey) return false;

  if (key === ' ') {
    if (isReplayed(e)) return false;
    if (
      s.transformDraft !== null ||
      s.freeTransform?.dragSnapshot != null ||
      s.perspective?.dragSnapshot != null ||
      s.drawing ||
      s.retouchStreaming ||
      s.liquifyStreaming ||
      s.gradientDraft !== null ||
      s.textDragBox !== null ||
      s.shapeCreateDraft !== null ||
      s.shapeHandleDraft !== null ||
      s.penHandleDraft !== null ||
      isGuideDragging() ||
      isDraggingSelectionDraft(s.selectionDraft)
    ) {
      return true;
    }
    if (!e.repeat) setTemporaryTool('hand');
    return true;
  }

  // ⌫ 5 段階優先順位（①テキスト・②多角形・③data-key-owner は上で処理済み）：
  // ④ 右パネル内フォーカス時は選択レイヤー（レイヤータブ）または操作削除（操作タブ）
  // ⑤ キャンバス側かつ有効な選択範囲あり時は選択範囲を消す（選択なし時は選択レイヤー／操作削除）
  if (key === 'Backspace' || key === 'Delete') {
    if (isInSidePanel(e.target)) {
      if (isLayersTabActive()) {
        removeSelectedLayer();
        return true;
      }
      return null;
    }
    // 確定済みマスクブラシ編集（［ブラシで直す］）・自由変形／ワープ・遠近の補正中にキャンバス側で ⌫ を押しても操作削除や選択消去へ誤爆させない
    if (s.maskPaintMode || s.freeTransform || s.perspective) return true;
    // M25 段 6：ベクターペン（P）で選択中のアンカー点がある間はレイヤー削除ではなくアンカー点のみ 1 操作削除する
    if (
      useToolStore.getState().tool === 'vectorPen' &&
      !s.crop &&
      !s.compare &&
      !s.whiteBalancePick &&
      deleteSelectedPenAnchor()
    ) {
      return true;
    }
    if (s.selection?.active && !s.selection.empty && !s.crop && !s.compare && !s.whiteBalancePick) {
      applySelectionErase();
      return true;
    }
    if (isLayersTabActive()) {
      removeSelectedLayer();
      return true;
    }
    return null;
  }

  // メニュー再送（ライブラリ向け「ループを試聴（L）」等）の 1 文字キーでは選択ツール・オーバーレイ表示・M23 ツールを起動しない
  if (key.length === 1 && isReplayed(e)) return false;

  // 選択ツール 3 組（M/⇧M・L/⇧L・W/⇧W）
  const selGroup = SELECTION_GROUP_KEYS[key];
  if (selGroup) {
    activateSelectionToolGroup(selGroup, e.shiftKey);
    return true;
  }

  // オーバーレイ表示切替（Q）：ブラシ編集モード中は赤⇔暗幕の色調切替、確定マスクオーバーレイ表示中はオーバーレイ解除、通常時は選択オーバーレイ切替
  if (key === 'q' && !e.shiftKey) {
    if (s.maskPaintMode !== null) {
      toggleMaskOverlayTone();
    } else if (s.nodeMaskOverlay !== null) {
      clearNodeMaskOverlay();
    } else {
      toggleMaskOverlay();
    }
    return true;
  }

  // M23 組ショートカット（B/⇧B・G/⇧G・J/⇧J・R/⇧R・O/⇧O）
  if (key === 'b') {
    activateBrushGroup(e.shiftKey);
    return true;
  }
  if (key === 'g') {
    activatePaintFillGroup(e.shiftKey);
    return true;
  }
  if (key === 'j') {
    activateHealGroup(e.shiftKey);
    return true;
  }
  if (key === 'r') {
    activateRetouchSubgroup('texture', e.shiftKey);
    return true;
  }
  if (key === 'o') {
    activateRetouchSubgroup('tone', e.shiftKey);
    return true;
  }

  // 切り抜き（C）と遠近の補正（⇧C）
  if (key === 'c') {
    const nextTool: EditorTool = e.shiftKey ? 'perspective' : 'crop';
    if (useEditorStore.getState().phase === 'open') {
      selectTool(nextTool);
    } else if (
      nextTool !== 'perspective' ||
      !isMultiFrameImage(s.view, useEditorStore.getState().source)
    ) {
      useToolStore.getState().setTool(nextTool);
    }
    return true;
  }

  // M25 図形 7 種ショートカット（U：直近図形、⇧U：7 種巡回。isReplayed は上で除外済み）
  if (key === 'u') {
    activateVectorShapeTool(e.shiftKey);
    return true;
  }

  // 単体ツールキー（V・Y・E・S・T・P・I・H）
  const tool = SINGLE_TOOL_KEYS[key];
  if (tool && !e.shiftKey) {
    if (useEditorStore.getState().phase === 'open') {
      selectTool(tool);
    } else if (
      !(tool === 'eraser' && s.view && !canUseEraser(s.view, s.selectedLayerId)) &&
      (!isMultiFrameUnsupportedTool(tool) ||
        !isMultiFrameImage(s.view, useEditorStore.getState().source))
    ) {
      useToolStore.getState().setTool(tool);
    }
    return true;
  }

  // [ / ]・⇧[ / ⇧] 厳密 3 分岐（JIS/US 安全・比較 `\`/`¥`/`IntlYen` 非衝突）：
  // ① M23 柔らかいブラシ・柔らかい消しゴム・修復／スタンプ・修正 6 種：[ / ] 適応刻み・⇧[ / ⇧] 硬さ ±10%
  // ② ドット絵ペン・ドット消しゴム・ブラシで選ぶ・マスクブラシ編集：[ / ] ±1・⇧[ / ⇧] ±10
  // ③ 非ブラシツール：無反応（値を一切変えず、背後のプレイヤーにも漏らさない）
  const bracket = bracketOf(e, key);
  if (bracket !== 0) {
    const tools = useToolStore.getState();
    const shifted = e.shiftKey || e.key === '{' || e.key === '}';
    const targetFmt = targetPixelFormat(s.view, s.selectedLayerId);
    const effectiveEraserMode = targetFmt === 'indexed8' ? 'pixel' : tools.eraserMode;
    if (s.maskPaintMode !== null || tools.tool === 'selectBrush') {
      tools.stepSelectBrushSize(bracket * (shifted ? 10 : 1));
      return true;
    }
    if (isPixelBrushTool(tools.tool, effectiveEraserMode)) {
      tools.stepSize(bracket * (shifted ? 10 : 1));
      return true;
    }
    if (tools.tool === 'liquify') {
      if (shifted) tools.stepLiquifyHardness(bracket * 10);
      else tools.stepLiquifySize(bracket < 0 ? -1 : 1);
      return true;
    }
    if (isM23SoftBrushTool(tools.tool, effectiveEraserMode)) {
      if (shifted) tools.stepSoftHardness(bracket * 10);
      else tools.stepSoftSize(bracket < 0 ? -1 : 1);
      return true;
    }
    return true;
  }

  // 移動ツール時のキャンバス側矢印キー 1px / ⇧10px 微調整（右パネル内フォーカス時はカーネルへ回す）
  const shownTool = s.temporary ?? useToolStore.getState().tool;
  const multiFrame = isMultiFrameImage(s.view, useEditorStore.getState().source);
  if (
    shownTool === 'move' &&
    !multiFrame &&
    !s.crop &&
    !s.compare &&
    !s.whiteBalancePick &&
    !s.maskPaintMode &&
    !isInSidePanel(e.target) &&
    (key === 'ArrowLeft' || key === 'ArrowRight' || key === 'ArrowUp' || key === 'ArrowDown')
  ) {
    const step = e.shiftKey ? 10 : 1;
    const dx = key === 'ArrowLeft' ? -step : key === 'ArrowRight' ? step : 0;
    const dy = key === 'ArrowUp' ? -step : key === 'ArrowDown' ? step : 0;
    nudgeSelectedLayer(dx, dy);
    return true;
  }
  // レイヤータブ表示中の ↑ / ↓：表示行（上＝前面・下＝背面、折りたたみ子孫スキップ）に沿って選択移動
  if ((key === 'ArrowUp' || key === 'ArrowDown') && !e.shiftKey && isLayersTabActive()) {
    selectAdjacentLayer(key === 'ArrowUp' ? -1 : 1);
    return true;
  }
  switch (key) {
    case 'ArrowLeft':
      stepEditorFrame(-1);
      return true;
    case 'ArrowRight':
      stepEditorFrame(1);
      return true;
    default:
      return null;
  }
}

/** キーを離したとき（押している間だけのツール・比較表示を戻す）。 */
function up(e: KeyboardEvent): boolean {
  const s = useImageStore.getState();
  if (s.compare?.source === 'key' && isCompareHoldKeyUp(e)) {
    stopCompare();
    return true;
  }
  const temporary = s.temporary;
  if (e.key === ' ' && temporary === 'hand') {
    setTemporaryTool(null);
    return true;
  }
  if (e.key === 'Alt' && (temporary === 'eyedropper' || s.sourcePickMode)) {
    if (temporary === 'eyedropper') setTemporaryTool(null);
    if (s.sourcePickMode) setSourcePickMode(false);
    return true;
  }
  return false;
}

/** 画像エディタのキー。 */
export const IMAGE_KEYS: EditorKindKeys = {
  meta,
  preDown,
  down,
  selectAll: selectAllImage,
  escape: () => {
    const s = useImageStore.getState();
    if (s.compare && s.compare.source !== 'wbPick') {
      stopCompare();
      return true;
    }
    if (s.mlBusy !== null) {
      cancelMlOperation();
      return true;
    }
    if (cancelSelectionDraft()) return true;
    if (cancelGradientDrag()) return true;
    if (cancelLayerTransformDrag()) return true;
    if (cancelFreeTransformDrag()) return true;
    if (cancelPerspectiveDrag()) return true;
    if (cancelTextBoxDrag()) return true;
    if (s.textDragBox) {
      setTextDragBox(null);
      return true;
    }
    if (cancelTextEdit()) {
      focusEditorStage();
      return true;
    }
    if (cancelLayerTextPreview()) return true;
    if (cancelShapeCreateDraft()) return true;
    if (cancelShapeHandleDrag()) return true;
    if (cancelPenHandleDrag()) return true;
    if (cancelPenCreateDraft()) return true;
    if (cancelLayerShapePreview()) return true;
    if (cancelLayerEffectsPreview()) return true;
    if (stopMaskPaintMode()) return true;
    if (cancelWhiteBalancePick()) return true;
    if (s.crop) {
      cancelCrop();
      return true;
    }
    if (s.freeTransform) {
      cancelFreeTransform();
      return true;
    }
    if (s.perspective) {
      cancelPerspective();
      return true;
    }
    if (strokeCancel()) return true;
    if (cancelRetouchStream()) return true;
    if (cancelLiquifyStream()) return true;
    if (closeFloatingEditor()) return true;
    if (s.selection?.active) {
      clearSelection();
      return true;
    }
    return false;
  },
  up,
  reset: () => {
    setTemporaryTool(null);
    setSourcePickMode(false);
    const cmp = useImageStore.getState().compare;
    if (cmp && cmp.source !== 'wbPick') stopCompare();
  },
};
