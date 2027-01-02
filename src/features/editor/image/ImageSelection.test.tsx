import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { editor } from '../../../i18n/ja/editor';
import type { EditNodeDto, EditSelectionDto } from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import { useEditorStore } from '../editorStore';
import { OpsPanel } from '../OpsPanel';
import { EditorCanvas } from './EditorCanvas';
import { ImageTools } from './ImageParts';
import * as imageStoreMod from './imageStore';
import { ImageToolRail, LONG_PRESS_MS } from './ImageToolRail';
import {
  drawSelectionOverlay,
  extractMaskContours,
  MAX_MASK_TILE_LOADS,
  parseCssRgba,
  SelectionTileCache,
} from './selectionDraw';
import { SelectionOverlay } from './SelectionOverlay';
import { ToolSettings } from './ToolSettings';
import { DEFAULT_TOOLS, useToolStore } from './toolStore';

const fakeController = {
  drawing: false,
  attach: vi.fn(),
  detach: vi.fn(),
  setInsets: vi.fn(),
  resize: vi.fn(),
  zoom: 1,
  zoomAt: vi.fn(),
  zoomGesture: vi.fn(),
  panBy: vi.fn(),
  imagePoint: vi.fn(
    (sx: number, sy: number) => [Math.floor(sx), Math.floor(sy)] as [number, number],
  ),
  compareImagePoint: vi.fn(() => [0, 0] as [number, number]),
  contains: vi.fn(() => true),
  subscribe: vi.fn(() => () => undefined),
  imageModel: { w: 100, h: 80, pixelArt: false },
  transform: { zoom: 1, ox: 0, oy: 0 },
};

vi.mock('./imageStore', async (importOriginal) => {
  const orig = await importOriginal<typeof import('./imageStore')>();
  return {
    ...orig,
    editorController: () => fakeController,
    commitSelectionRect: vi.fn(async () => null),
    commitSelectionEllipse: vi.fn(async () => null),
    commitSelectionPath: vi.fn(async () => null),
    commitSelectionPolygon: vi.fn(() => {
      const d = orig.useImageStore.getState().selectionDraft;
      if (!d || d.kind !== 'polygon') return false;
      orig.useImageStore.setState({ selectionDraft: null });
      return true;
    }),
    runSelectionWand: vi.fn(async () => null),
    pickColorRangeAt: vi.fn(async () => null),
    commitSelectionBrush: vi.fn(async () => null),
    previewSelectionRefine: vi.fn(async () => null),
    applySelectionRefine: vi.fn(async () => null),
    cancelSelectionRefine: vi.fn(async () => null),
    applySelectionAdjust: vi.fn(() => true),
    applySelectionFill: vi.fn(() => true),
    applySelectionErase: vi.fn(() => true),
    applySelectionCrop: vi.fn(() => true),
    invertSelection: vi.fn(),
    clearSelection: vi.fn(),
    updateColorRangeSliders: vi.fn(async () => null),
    strokeStart: vi.fn(() => true),
    strokeCancel: vi.fn(() => false),
  };
});

vi.mock('../../../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/items')>()),
  getItemDetail: vi.fn(async () => ({ originalName: 'hero.png' })),
}));

const t = editor;

const SINGLE_VIEW = {
  rev: 1,
  level: 0,
  fullWidth: 100,
  fullHeight: 80,
  frames: [{ index: 0, x: 0, y: 0, w: 100, h: 80, durationMs: null }],
  format: 'rgba8',
  colorSpace: 'srgb' as const,
  unmanagedColorProfile: null,
  fallback: null,
  nodes: [],
};

const ACTIVE_SELECTION: EditSelectionDto = {
  active: true,
  provisional: false,
  gen: 2,
  level: 0,
  fullWidth: 100,
  fullHeight: 80,
  width: 100,
  height: 80,
  tile: 256,
  bounds: { x: 10, y: 10, w: 30, h: 20 },
  tiles: [[0, 0]],
  empty: false,
  refine: { morph: 0, feather: 4, invert: false },
  canUndo: true,
  canRedo: false,
  unifiedCanUndo: true,
  unifiedCanRedo: false,
};

function setupSingleImage() {
  useEditorStore.setState({
    phase: 'open',
    openId: 1,
    kind: 'image',
    session: 'aa01',
    item: { id: 1, title: 'photo.png', ext: 'png', kind: 'image' } as ItemSummaryDto,
    source: { kind: 'image', width: 100, height: 80, frames: null, format: 'rgba8', audio: null },
    doc: { order: [], nodes: {}, outputs: [] },
    selected: null,
    issues: [],
    warnings: [],
  });
  imageStoreMod.useImageStore.setState({
    view: SINGLE_VIEW,
    selection: null,
    selectionDraft: null,
    maskOverlay: false,
    maskOverlayTone: 'red',
    maskOverlayAuto: false,
    compare: null,
    crop: null,
    whiteBalancePick: null,
    colorRangeColor: null,
    colorRangeLive: false,
  });
  useToolStore.setState({
    ...DEFAULT_TOOLS,
    selectionGroups: { ...DEFAULT_TOOLS.selectionGroups },
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  setupSingleImage();
});

afterEach(() => {
  vi.useRealTimers();
  document.body.innerHTML = '';
  useEditorStore.setState({ phase: 'closed', openId: 0, kind: null, session: null, source: null });
  imageStoreMod.useImageStore.setState({
    view: null,
    selection: null,
    selectionDraft: null,
    maskOverlay: false,
    maskOverlayTone: 'red',
    maskOverlayAuto: false,
    compare: null,
    crop: null,
    whiteBalancePick: null,
  });
});

describe('案 1C：左端縦ガラスツールレール（ImageToolRail）と上部比較バー', () => {
  it('上部バーは比較カプセルのみになり、左レールに 12 枠（先頭 移動）と 7 ツールグループ（data-key-owner）を置く', () => {
    const { container } = render(
      <>
        <ImageTools />
        <ImageToolRail />
      </>,
    );
    // 上部バーには比較ボタン 2 つのみ（従来の水平 .tools は存在しない）
    const topWrap = container.querySelector('[role="group"][aria-label*="比べる"]');
    expect(topWrap).not.toBeNull();
    const rail = container.querySelector('[data-editor-rail]');
    expect(rail).not.toBeNull();
    const railButtons = rail!.querySelectorAll('button');
    expect(railButtons).toHaveLength(12);
    expect(railButtons[0]).toHaveAttribute(
      'aria-label',
      t.selection.groupButtonLabel(t.toolGroups.transform, t.toolNames.move, t.toolKeys.move),
    );

    // 移動・変形、切り抜き・遠近、選択 3 組、M23 4 組の計 9 組すべてに data-key-owner="true" が付く
    const groups = rail!.querySelectorAll<HTMLButtonElement>('[data-tool-group]');
    expect(groups).toHaveLength(9);
    for (const btn of groups) {
      expect(btn).toHaveAttribute('data-key-owner', 'true');
      expect(btn).toHaveAttribute('aria-haspopup', 'menu');
    }
  });

  it('グループボタンは未選択時クリックで即切替、選択中再クリックでポップオーバー展開・選択記憶する', () => {
    render(<ImageToolRail />);
    const shapeBtn = document.querySelector<HTMLButtonElement>('[data-tool-group="shape"]')!;
    // 未選択時クリック → 直近記憶（矩形選択）へ即切替、ポップオーバーは開かない
    fireEvent.click(shapeBtn);
    expect(useToolStore.getState().tool).toBe('selectRect');
    expect(screen.queryByRole('menu', { name: t.selection.groups.shape })).toBeNull();

    // 選択中の再クリック → ガラスグループポップオーバーを開く
    fireEvent.click(shapeBtn);
    const menu = screen.getByRole('menu', { name: t.selection.groups.shape });
    const ellipseItem = within(menu).getByRole('menuitemradio', { name: /楕円選択/ });
    fireEvent.click(ellipseItem);
    expect(useToolStore.getState().tool).toBe('selectEllipse');
    expect(useToolStore.getState().selectionGroups.shape).toBe('selectEllipse');
    expect(screen.queryByRole('menu', { name: t.selection.groups.shape })).toBeNull();
  });

  it('グループボタンは長押し 320ms・右クリック・キーボード（Space/↓/→）で展開し、Esc で閉じてフォーカス復帰する', () => {
    vi.useFakeTimers();
    render(<ImageToolRail />);
    const pathBtn = document.querySelector<HTMLButtonElement>('[data-tool-group="path"]')!;

    // 長押し 320ms で展開（直後の click で閉じ戻されない）
    fireEvent.pointerDown(pathBtn, { button: 0, pointerId: 1 });
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS);
    });
    expect(screen.getByRole('menu', { name: t.selection.groups.path })).toBeInTheDocument();
    fireEvent.pointerUp(pathBtn, { pointerId: 1 });
    fireEvent.click(pathBtn);
    expect(screen.getByRole('menu', { name: t.selection.groups.path })).toBeInTheDocument();

    // Escape で閉じてトリガーへフォーカス復帰
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('menu', { name: t.selection.groups.path })).toBeNull();
    expect(document.activeElement).toBe(pathBtn);

    // 右クリック（contextmenu）でも開く
    fireEvent.contextMenu(pathBtn);
    expect(screen.getByRole('menu', { name: t.selection.groups.path })).toBeInTheDocument();
    fireEvent.keyDown(window, { key: 'Escape' });

    // キーボード（Space / ArrowDown）で開き、矢印移動できる
    fireEvent.keyDown(pathBtn, { key: ' ' });
    const menu = screen.getByRole('menu', { name: t.selection.groups.path });
    const items = within(menu).getAllByRole('menuitemradio');
    expect(items).toHaveLength(2);
    expect(document.activeElement).toBe(items[0]);
    fireEvent.keyDown(menu, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(items[1]);
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(document.activeElement).toBe(pathBtn);

    // Minor 7: 長押し後にボタン外へ出て離して Esc 閉じしたあとも suppressClickGroup が残留しない
    fireEvent.pointerDown(pathBtn, { button: 0, pointerId: 2 });
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS);
    });
    expect(screen.getByRole('menu', { name: t.selection.groups.path })).toBeInTheDocument();
    fireEvent.pointerLeave(pathBtn, { pointerId: 2 });
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('menu', { name: t.selection.groups.path })).toBeNull();
    // 次のクリックが 1 回目で正常に効く（残留フラグで握り潰されない）
    fireEvent.click(pathBtn);
    expect(useToolStore.getState().tool).toBe('selectLasso');
  });

  it('複数フレーム画像（ValueKind::Frames）では選択 3 グループボタンを無効化し理由ラベルを添える', () => {
    useEditorStore.setState({
      source: { kind: 'frames', width: 64, height: 32, frames: 4, format: 'rgba8', audio: null },
    });
    imageStoreMod.useImageStore.setState({
      view: {
        ...SINGLE_VIEW,
        frames: [
          { index: 0, x: 0, y: 0, w: 64, h: 32, durationMs: 100 },
          { index: 1, x: 0, y: 0, w: 64, h: 32, durationMs: 100 },
        ],
      },
    });
    render(<ImageToolRail />);
    const selGroups = ['shape', 'path', 'colorBrush'].map((g) =>
      document.querySelector<HTMLButtonElement>(`[data-tool-group="${g}"]`)!,
    );
    expect(selGroups).toHaveLength(3);
    for (const btn of selGroups) {
      expect(btn).toBeDisabled();
      expect(btn).toHaveAttribute('title', t.selection.framesUnavailable);
    }
  });
});

describe('案 2A：下部 2 段ガラスカプセル（ToolSettings）', () => {
  it('選択範囲がある間だけ上段アクションバーを出し、切り抜き・WB スポイト中は隠す', () => {
    useToolStore.setState({ tool: 'selectRect' });
    const { rerender } = render(<ToolSettings />);
    // 選択なし：上段アクションバーなし、下段の組み合わせ 4 択とオーバーレイトグルはある
    expect(screen.queryByRole('group', { name: t.selection.actionsLabel })).toBeNull();
    expect(screen.getByRole('group', { name: t.selection.combineLabel })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: t.selection.overlayLabel })).toHaveAttribute(
      'aria-pressed',
      'false',
    );

    // 組み合わせ 4 択クリックでモードが切り替わる
    fireEvent.click(screen.getByRole('button', { name: t.selection.combine.subtract }));
    expect(useToolStore.getState().selectionCombine).toBe('subtract');

    // 有効な選択範囲が出現 → 上段アクションバーが出る
    act(() => {
      imageStoreMod.useImageStore.setState({ selection: ACTIVE_SELECTION });
    });
    rerender(<ToolSettings />);
    const bar = screen.getByRole('group', { name: t.selection.actionsLabel });
    expect(bar).toBeInTheDocument();

    // 各アクションボタンが対応する適用関数を呼ぶ
    fireEvent.click(within(bar).getByRole('button', { name: t.selection.applyFill }));
    expect(imageStoreMod.applySelectionFill).toHaveBeenCalledOnce();
    fireEvent.click(within(bar).getByRole('button', { name: t.selection.applyErase }));
    expect(imageStoreMod.applySelectionErase).toHaveBeenCalledOnce();
    fireEvent.click(within(bar).getByRole('button', { name: t.selection.applyCrop }));
    expect(imageStoreMod.applySelectionCrop).toHaveBeenCalledOnce();
    fireEvent.click(within(bar).getByRole('button', { name: t.selection.invertLabel }));
    expect(imageStoreMod.invertSelection).toHaveBeenCalledOnce();
    fireEvent.click(within(bar).getByRole('button', { name: t.selection.clearLabel }));
    expect(imageStoreMod.clearSelection).toHaveBeenCalledOnce();

    // WB スポイト中はアクションバーを隠す
    act(() => {
      imageStoreMod.useImageStore.setState({ whiteBalancePick: { node: 1, inNodeSpace: false } });
    });
    rerender(<ToolSettings />);
    expect(screen.queryByRole('group', { name: t.selection.actionsLabel })).toBeNull();
  });

  it('［調整・効果 ▾］は同サイズ調整・効果のみを出し、［整える ▾］はライブプレビュー・確定・取消ができる', () => {
    useToolStore.setState({ tool: 'selectRect' });
    imageStoreMod.useImageStore.setState({ selection: ACTIVE_SELECTION });
    render(<ToolSettings />);

    // ［調整・効果 ▾］ポップオーバー：幾何（切り抜き）は含めず、露出で applySelectionAdjust を呼ぶ
    fireEvent.click(screen.getByRole('button', { name: t.selection.applyAdjust }));
    const adjustDialog = screen.getByRole('dialog', { name: t.selection.applyAdjustMenu });
    expect(within(adjustDialog).queryByRole('tab', { name: t.opCategories.geometry })).toBeNull();
    fireEvent.click(within(adjustDialog).getByRole('menuitem', { name: '露出' }));
    expect(imageStoreMod.applySelectionAdjust).toHaveBeenCalledWith('adjust.exposure');

    // ［整える ▾］ポップオーバー：スライダー変更でライブプレビュー → 適用で確定
    const refineBtn = screen.getByRole('button', { name: t.selection.refine });
    fireEvent.click(refineBtn);
    const refineDialog = screen.getByRole('dialog', { name: t.selection.refineTitle });
    const featherSlider = within(refineDialog).getByRole('slider', {
      name: t.selection.refineFeather,
    });
    const morphSlider = within(refineDialog).getByRole('slider', {
      name: t.selection.refineMorph,
    });
    fireEvent.change(featherSlider, { target: { value: '12' } });
    expect(imageStoreMod.previewSelectionRefine).toHaveBeenLastCalledWith(0, 12, false);
    fireEvent.change(morphSlider, { target: { value: '-5' } });
    expect(imageStoreMod.previewSelectionRefine).toHaveBeenLastCalledWith(-5, 12, false);

    // 反転スイッチ切替（Minor 2）→ invert: true でライブプレビュー
    const invertSwitch = within(refineDialog).getByRole('switch', {
      name: t.selection.refineInvert,
    });
    fireEvent.click(invertSwitch);
    expect(imageStoreMod.previewSelectionRefine).toHaveBeenLastCalledWith(-5, 12, true);

    // 既定に戻す → 0, 0, false プレビュー
    fireEvent.click(within(refineDialog).getByRole('button', { name: t.selection.refineReset }));
    expect(imageStoreMod.previewSelectionRefine).toHaveBeenLastCalledWith(0, 0, false);

    // 適用で preview: false 確定
    fireEvent.change(featherSlider, { target: { value: '8' } });
    fireEvent.click(within(refineDialog).getByRole('button', { name: t.selection.refineApply }));
    expect(imageStoreMod.applySelectionRefine).toHaveBeenCalledWith(0, 8, false);
    expect(screen.queryByRole('dialog', { name: t.selection.refineTitle })).toBeNull();

    // もう一度開いてプレビュー後に Escape → cancelSelectionRefine ＆ フォーカス復帰
    fireEvent.click(refineBtn);
    const dialog2 = screen.getByRole('dialog', { name: t.selection.refineTitle });
    fireEvent.change(within(dialog2).getByRole('slider', { name: t.selection.refineFeather }), {
      target: { value: '20' },
    });
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(imageStoreMod.cancelSelectionRefine).toHaveBeenCalledOnce();
    expect(document.activeElement).toBe(refineBtn);
  });

  it('自動選択は indexed8 で許容差 0 固定・無効になり、ブラシで選ぶは足す／引く・形・大きさを出す', () => {
    useToolStore.setState({ tool: 'selectWand', wandTolerance: 40 });
    imageStoreMod.useImageStore.setState({ view: { ...SINGLE_VIEW, format: 'indexed8' } });
    const { rerender } = render(<ToolSettings />);
    const tolInput = screen.getByRole('spinbutton', { name: t.tolerance });
    expect(tolInput).toBeDisabled();
    expect(tolInput).toHaveValue(0);
    // Minor 6: 自動選択の隣接トグルは短縮表示「隣接」かつ aria-label に完全文言を保持
    expect(screen.getByText(t.selection.contiguousShort)).toBeInTheDocument();
    expect(screen.getByRole('switch', { name: t.contiguous })).toBeInTheDocument();

    useToolStore.setState({ tool: 'selectBrush', selectBrushSize: 20 });
    rerender(<ToolSettings />);
    expect(screen.getByRole('button', { name: t.selection.brushAdd })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(screen.getByRole('spinbutton', { name: t.brushSize })).toHaveValue(20);

    // 色域選択：colorChip に role="img" が付き（Minor 5）、許容差・滑らかさ変更でライブ反映を呼ぶ
    useToolStore.setState({
      tool: 'selectColorRange',
      colorRangeTolerance: 32,
      colorRangeSoftness: 16,
    });
    imageStoreMod.useImageStore.setState({ colorRangeColor: [10, 20, 30], colorRangeLive: true });
    rerender(<ToolSettings />);
    expect(
      screen.getByRole('img', { name: t.selection.baseColorLabel('#0A141E') }),
    ).toBeInTheDocument();
    const crTol = screen.getByRole('spinbutton', { name: t.tolerance });
    fireEvent.change(crTol, { target: { value: '50' } });
    expect(imageStoreMod.updateColorRangeSliders).toHaveBeenCalledWith(50, 16, true);
    fireEvent.blur(crTol);
    expect(imageStoreMod.updateColorRangeSliders).toHaveBeenLastCalledWith(50, 16, false);

    // Major 8: オーバーレイ色調トグル（赤 ⇔ 無彩色暗幕 scrim）が下部カプセルから切り替えられる
    const toneBtn = screen.getByRole('button', { name: t.selection.overlayToneToScrim });
    expect(toneBtn).toHaveAttribute('aria-pressed', 'false');
    fireEvent.click(toneBtn);
    expect(imageStoreMod.useImageStore.getState().maskOverlayTone).toBe('scrim');
    rerender(<ToolSettings />);
    const toneBtn2 = screen.getByRole('button', { name: t.selection.overlayToneToRed });
    expect(toneBtn2).toHaveAttribute('aria-pressed', 'true');
  });

  it('ブラシで選ぶへ入るとオーバーレイ表示が自動 ON になり、別ツールへ出ると自動分だけ戻る（Q 手動切替は維持）', () => {
    imageStoreMod.selectTool('selectBrush');
    expect(imageStoreMod.useImageStore.getState().maskOverlay).toBe(true);
    expect(imageStoreMod.useImageStore.getState().maskOverlayAuto).toBe(true);

    // 別のツールへ出ると自動 ON 分だけ OFF に戻る
    imageStoreMod.selectTool('selectRect');
    expect(imageStoreMod.useImageStore.getState().maskOverlay).toBe(false);

    // 手動 Q で ON にした場合はブラシで選ぶを経由しても ON を維持する
    imageStoreMod.toggleMaskOverlay();
    expect(imageStoreMod.useImageStore.getState().maskOverlay).toBe(true);
    imageStoreMod.selectTool('selectBrush');
    imageStoreMod.selectTool('selectRect');
    expect(imageStoreMod.useImageStore.getState().maskOverlay).toBe(true);
  });
});

describe('7 選択ツールのキャンバスジェスチャ・修飾キー共存・measureInsets.left・WebKit フォーカス同期', () => {
  it('measureInsets が左ツールレール幅を left 余白に反映し、キャンバス操作と右パネル行クリックがフォーカスを同期する', () => {
    const exp: EditNodeDto = {
      id: 1,
      op: 'adjust.exposure',
      v: 1,
      enabled: true,
      inputs: [],
      params: { ev: 0 },
      log: null,
    };
    useEditorStore.setState({
      doc: { order: [1], nodes: { 1: exp }, outputs: [] },
      selected: null,
    });
    const { container } = render(
      <div>
        <section data-editor-stage="" tabIndex={-1}>
          <EditorCanvas />
          <div data-editor-rail="" />
        </section>
        <aside data-editor-panel="">
          <OpsPanel />
        </aside>
      </div>,
    );
    const stage = container.querySelector<HTMLElement>('[data-editor-stage]')!;
    const rail = container.querySelector<HTMLElement>('[data-editor-rail]')!;
    const host = container.querySelector<HTMLElement>('[data-cursor]')!;
    vi.spyOn(host, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 900, 700));
    vi.spyOn(rail, 'getBoundingClientRect').mockReturnValue(new DOMRect(12, 200, 44, 340));

    // リサイズで measureInsets が再計算され、left >= 56 + 12 = 68 が渡る
    fireEvent(window, new Event('resize'));
    expect(fakeController.setInsets).toHaveBeenLastCalledWith(
      expect.objectContaining({ left: 68 }),
    );

    // 右パネル行クリック → フォーカスが右パネル内へ同期（⌫ 優先順位④）
    const rowBtn = screen.getByRole('button', { name: t.selectOp('露出') });
    fireEvent.click(rowBtn);
    expect(document.activeElement).toBe(rowBtn);
    expect(document.activeElement?.closest('[data-editor-panel]')).not.toBeNull();

    // キャンバス pointerdown → フォーカスが舞台へ戻る（⌫ 優先順位⑤）
    const canvas = container.querySelector('canvas')!;
    canvas.setPointerCapture = vi.fn();
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 1, clientX: 10, clientY: 10 });
    expect(document.activeElement).toBe(stage);
  });

  it('M4：右パネル残留フォーカス下でも左レール・下部カプセル操作で舞台へフォーカスを戻し、誤削除を防ぐ', () => {
    const exp: EditNodeDto = {
      id: 1,
      op: 'adjust.exposure',
      v: 1,
      enabled: true,
      inputs: [],
      params: { ev: 0 },
      log: null,
    };
    useEditorStore.setState({
      doc: { order: [1], nodes: { 1: exp }, outputs: [] },
      selected: 1,
    });
    imageStoreMod.useImageStore.setState({ selection: ACTIVE_SELECTION });
    useToolStore.setState({ tool: 'selectRect' });

    const { container } = render(
      <div>
        <section data-editor-stage="" tabIndex={-1}>
          <ImageToolRail />
          <ToolSettings />
        </section>
        <aside data-editor-panel="">
          <OpsPanel />
        </aside>
      </div>,
    );
    const stage = container.querySelector<HTMLElement>('[data-editor-stage]')!;
    const rowBtn = screen.getByRole('button', { name: t.selectOp('露出') });

    // 1. 右パネル行クリック後に左ツールレールのボタン（スポイト I）をクリック → 舞台へフォーカス復帰
    fireEvent.click(rowBtn);
    expect(document.activeElement?.closest('[data-editor-panel]')).not.toBeNull();
    const eyedropperBtn = screen.getByRole('button', {
      name: t.withKey(t.toolNames.eyedropper, t.toolKeys.eyedropper),
    });
    fireEvent.click(eyedropperBtn);
    expect(document.activeElement).toBe(stage);

    // 2. 右パネル行クリック後に下部カプセルの［反転］をクリック → 舞台へフォーカス復帰
    fireEvent.click(rowBtn);
    expect(document.activeElement?.closest('[data-editor-panel]')).not.toBeNull();
    fireEvent.click(screen.getByRole('button', { name: t.selection.invertLabel }));
    expect(document.activeElement).toBe(stage);
  });

  it('矩形・楕円の pointerdown（⇧足す/⌥引く/⇧⌥重なり）とドラッグ後（⇧1:1・⌥中心展開）修飾が共存する', () => {
    const { container } = render(<EditorCanvas />);
    const canvas = container.querySelector('canvas')!;
    canvas.setPointerCapture = vi.fn();

    // 1. 矩形：pointerdown に ⇧（足す）、ドラッグ中は ⇧ 離し → 非正方形の足す矩形
    useToolStore.setState({ tool: 'selectRect', selectionCombine: 'replace' });
    fireEvent.pointerDown(canvas, {
      button: 0,
      pointerId: 1,
      clientX: 10,
      clientY: 20,
      shiftKey: true,
    });
    fireEvent.pointerMove(canvas, { pointerId: 1, clientX: 50, clientY: 40, shiftKey: false });
    fireEvent.pointerUp(canvas, { pointerId: 1, clientX: 50, clientY: 40, shiftKey: false });
    expect(imageStoreMod.commitSelectionRect).toHaveBeenLastCalledWith(
      { x: 10 * 256, y: 20 * 256, w: 40 * 256, h: 20 * 256 },
      'add',
    );

    // 2. 矩形：pointerdown は修飾なし（新規）、ドラッグ中に ⇧（1:1 正方形）
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 2, clientX: 10, clientY: 20 });
    fireEvent.pointerMove(canvas, { pointerId: 2, clientX: 50, clientY: 35, shiftKey: true });
    fireEvent.pointerUp(canvas, { pointerId: 2, clientX: 50, clientY: 35, shiftKey: true });
    expect(imageStoreMod.commitSelectionRect).toHaveBeenLastCalledWith(
      { x: 10 * 256, y: 20 * 256, w: 40 * 256, h: 40 * 256 },
      'replace',
    );

    // 3. 楕円：pointerdown に ⇧⌥（重なり）、ドラッグ中に ⌥（中心展開）
    useToolStore.setState({ tool: 'selectEllipse', selectionCombine: 'replace' });
    fireEvent.pointerDown(canvas, {
      button: 0,
      pointerId: 3,
      clientX: 40,
      clientY: 40,
      shiftKey: true,
      altKey: true,
    });
    fireEvent.pointerMove(canvas, { pointerId: 3, clientX: 55, clientY: 50, altKey: true });
    fireEvent.pointerUp(canvas, { pointerId: 3, clientX: 55, clientY: 50, altKey: true });
    expect(imageStoreMod.commitSelectionEllipse).toHaveBeenLastCalledWith(
      { x: 25 * 256, y: 30 * 256, w: 30 * 256, h: 20 * 256 },
      'intersect',
    );
  });

  it('投げ縄・多角形・自動選択・色域選択・ブラシで選ぶのジェスチャが各確定 API を呼ぶ', () => {
    const { container } = render(<EditorCanvas />);
    const canvas = container.querySelector('canvas')!;
    canvas.setPointerCapture = vi.fn();

    // 投げ縄
    useToolStore.setState({ tool: 'selectLasso', selectionCombine: 'replace' });
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 1, clientX: 10, clientY: 10 });
    fireEvent.pointerMove(canvas, { pointerId: 1, clientX: 30, clientY: 10 });
    fireEvent.pointerMove(canvas, { pointerId: 1, clientX: 20, clientY: 30 });
    fireEvent.pointerUp(canvas, { pointerId: 1, clientX: 20, clientY: 30 });
    expect(imageStoreMod.commitSelectionPath).toHaveBeenCalledWith(
      [
        [10, 10],
        [30, 10],
        [20, 30],
      ],
      'replace',
    );

    // 多角形（3 点クリック → WebKit 実挙動の detail=0 2 回目クリック重複抑止＋dblclick で確定）
    vi.mocked(imageStoreMod.commitSelectionPolygon).mockClear();
    useToolStore.setState({ tool: 'selectPolygon', selectionCombine: 'add' });
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 2, clientX: 5, clientY: 5, detail: 0 });
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 2, clientX: 25, clientY: 5, detail: 0 });
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 2, clientX: 25, clientY: 25, detail: 0 });
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 2, clientX: 25, clientY: 25, detail: 0 });
    // 同座標の再クリックは重複頂点を追加しない
    expect(imageStoreMod.useImageStore.getState().selectionDraft).toEqual(
      expect.objectContaining({
        kind: 'polygon',
        combine: 'add',
        points: [
          [5, 5],
          [25, 5],
          [25, 25],
        ],
      }),
    );
    fireEvent.doubleClick(canvas, { clientX: 25, clientY: 25 });
    expect(imageStoreMod.commitSelectionPolygon).toHaveBeenCalledOnce();

    // 多角形（始点近くをクリックしても閉じる）
    vi.mocked(imageStoreMod.commitSelectionPolygon).mockClear();
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 2, clientX: 10, clientY: 10, detail: 0 });
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 2, clientX: 40, clientY: 10, detail: 0 });
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 2, clientX: 40, clientY: 40, detail: 0 });
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 2, clientX: 12, clientY: 11, detail: 0 });
    expect(imageStoreMod.commitSelectionPolygon).toHaveBeenCalledOnce();

    // 自動選択（⌥ で引く）
    useToolStore.setState({ tool: 'selectWand', selectionCombine: 'replace' });
    fireEvent.pointerDown(canvas, {
      button: 0,
      pointerId: 3,
      clientX: 12,
      clientY: 14,
      altKey: true,
    });
    expect(imageStoreMod.runSelectionWand).toHaveBeenCalledWith([12, 14], 'subtract');

    // 色域選択
    useToolStore.setState({ tool: 'selectColorRange', selectionCombine: 'replace' });
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 4, clientX: 18, clientY: 22 });
    expect(imageStoreMod.pickColorRangeAt).toHaveBeenCalledWith([18, 22], 'replace');

    // ブラシで選ぶ（⌥ 押下開始で一時的に引くモード）
    useToolStore.setState({
      tool: 'selectBrush',
      selectBrushMode: 'add',
      selectBrushShape: 'circle',
      selectBrushSize: 16,
    });
    fireEvent.pointerDown(canvas, {
      button: 0,
      pointerId: 5,
      clientX: 10,
      clientY: 10,
      altKey: true,
    });
    fireEvent.pointerMove(canvas, { pointerId: 5, clientX: 14, clientY: 10 });
    fireEvent.pointerUp(canvas, { pointerId: 5, clientX: 14, clientY: 10 });
    expect(imageStoreMod.commitSelectionBrush).toHaveBeenCalledWith(
      'subtract',
      { shape: 'circle', size: 16 },
      [
        [10, 10],
        [14, 10],
      ],
    );
  });
});

describe('専用オーバーレイ描画（selectionDraw・SelectionOverlay）', () => {
  it('extractMaskContours は v >= 128 の 4 近傍境界を抽出し連続辺を結合する（空タイル境界含む）', () => {
    // 4×4 画像の中央 2×2（x=1..2, y=1..2）を 255、周囲を 0 にしたマスク
    const tile = new Uint8Array(16);
    tile[1 * 4 + 1] = 255;
    tile[1 * 4 + 2] = 255;
    tile[2 * 4 + 1] = 255;
    tile[2 * 4 + 2] = 255;
    const tiles = new Map<string, Uint8Array>([['0,0', tile]]);
    const segs = extractMaskContours(4, 4, 4, [[0, 0]], tiles);
    // 上辺 [1,1,3,1]・下辺 [1,3,3,3]・左辺 [1,1,1,3]・右辺 [3,1,3,3] のちょうど 4 線分に結合される
    expect(segs).toEqual([
      [1, 1, 3, 1],
      [1, 3, 3, 3],
      [1, 1, 1, 3],
      [3, 1, 3, 3],
    ]);
    expect(parseCssRgba('rgba(232, 76, 76, 0.42)')).toEqual([232, 76, 76, 0.42]);
    // Minor 1: 未解決・不正値に直書き色フォールバックを持たず null を返す
    expect(parseCssRgba('')).toBeNull();
    expect(parseCssRgba('var(--mask-overlay)')).toBeNull();
  });

  it('C2：24MP 384 タイルで表示範囲＋1 タイル環へカリングし同時 6 本上限と増分輪郭キャッシュを守る', async () => {
    const requested: string[] = [];
    let activeCount = 0;
    let maxActive = 0;
    const resolvers: Array<() => void> = [];
    const fetchMock = vi.fn((url: string) => {
      requested.push(url);
      activeCount++;
      maxActive = Math.max(maxActive, activeCount);
      return new Promise<Uint8Array | null>((resolve) => {
        resolvers.push(() => {
          activeCount--;
          resolve(new Uint8Array(256 * 256).fill(255));
        });
      });
    });
    const cache = new SelectionTileCache(fetchMock);
    // 24MP 6000×4000（24×16 = 384 タイル）
    const allTiles: [number, number][] = [];
    for (let ty = 0; ty < 16; ty++) {
      for (let tx = 0; tx < 24; tx++) allTiles.push([tx, ty]);
    }
    const sel24mp: EditSelectionDto = {
      ...ACTIVE_SELECTION,
      gen: 5,
      fullWidth: 6000,
      fullHeight: 4000,
      width: 6000,
      height: 4000,
      tiles: allTiles,
    };
    const onLoaded = vi.fn();
    // 512×512 表示領域（左上 2×2 タイル表示＋周囲 1 タイル環＝3×3 = 9 タイルのみ対象）
    cache.sync('aa01', sel24mp, onLoaded, {
      transform: { zoom: 1, ox: 0, oy: 0 },
      stageCss: { w: 512, h: 512 },
      imageSize: { w: 6000, h: 4000 },
    });
    // 同時取得数は MAX_MASK_TILE_LOADS (6) を超えず、384 タイル一斉取得は起きない
    expect(requested).toHaveLength(MAX_MASK_TILE_LOADS);
    expect(maxActive).toBe(MAX_MASK_TILE_LOADS);

    // 9 タイル分を完走させても 384 タイルではなく 9 タイルで止まる
    while (resolvers.length > 0) {
      resolvers.shift()!();
      await Promise.resolve();
      await Promise.resolve();
    }
    expect(requested).toHaveLength(9);
    expect(maxActive).toBeLessThanOrEqual(MAX_MASK_TILE_LOADS);

    // 右下へパンすると、新しく見えた範囲のタイルだけを追加要求する
    cache.sync('aa01', sel24mp, onLoaded, {
      transform: { zoom: 1, ox: -5000, oy: -3500 },
      stageCss: { w: 512, h: 512 },
      imageSize: { w: 6000, h: 4000 },
    });
    expect(requested.length).toBeGreaterThan(9);

    // タイル単位の増分輪郭キャッシュ：離れたタイル (10,10) 到着時に (0,0) 等を再計算しない
    const incCache = new SelectionTileCache();
    const smallSel: EditSelectionDto = {
      ...ACTIVE_SELECTION,
      width: 512,
      height: 512,
      fullWidth: 512,
      fullHeight: 512,
      tile: 128,
      tiles: [
        [0, 0],
        [3, 3],
      ],
    };
    incCache.setRawTile(0, 0, new Uint8Array(128 * 128).fill(255));
    incCache.contours(smallSel);
    expect(incCache.contourRecomputes).toBe(1);
    // キャッシュヒットで再計算 0
    incCache.contours(smallSel);
    expect(incCache.contourRecomputes).toBe(1);
    // 隣接しない (3,3) が到着 → (3,3) だけ 1 回計算され、(0,0) はキャッシュ再利用
    incCache.setRawTile(3, 3, new Uint8Array(128 * 128).fill(255));
    incCache.contours(smallSel);
    expect(incCache.contourRecomputes).toBe(2);
  });

  it('drawSelectionOverlay は白黒 2 重破線・暗幕 scrim オーバーレイ・O(頂点数) ブラシプレビューを描画する（M3・Major 8）', () => {
    const fillStyles: string[] = [];
    const ctx = {
      setTransform: vi.fn(),
      clearRect: vi.fn(),
      save: vi.fn(),
      restore: vi.fn(),
      beginPath: vi.fn(),
      rect: vi.fn(),
      ellipse: vi.fn(),
      clip: vi.fn(),
      fillRect: vi.fn(() => fillStyles.push(ctx.fillStyle as string)),
      drawImage: vi.fn(),
      moveTo: vi.fn(),
      lineTo: vi.fn(),
      closePath: vi.fn(),
      arc: vi.fn(),
      fill: vi.fn(),
      stroke: vi.fn(),
      setLineDash: vi.fn(),
      lineWidth: 1,
      lineCap: 'butt',
      lineJoin: 'miter',
      lineDashOffset: 0,
      strokeStyle: '',
      fillStyle: '',
      globalAlpha: 1,
      imageSmoothingEnabled: true,
    } as unknown as CanvasRenderingContext2D;

    const colors = {
      light: 'rgb(255, 255, 255)',
      dark: 'rgb(11, 11, 13)',
      overlay: 'rgba(232, 76, 76, 0.42)',
      scrim: 'rgba(8, 8, 10, 0.58)',
      overlayRgba: [232, 76, 76, 0.42] as [number, number, number, number],
      scrimRgba: [8, 8, 10, 0.58] as [number, number, number, number],
    };

    const cache = new SelectionTileCache();
    const buf = new Uint8Array(100 * 80);
    for (let y = 10; y < 30; y++) {
      for (let x = 10; x < 40; x++) buf[y * 100 + x] = 255;
    }
    cache.setRawTile(0, 0, buf);

    drawSelectionOverlay({
      ctx,
      width: 200,
      height: 160,
      dpr: 2,
      transform: { zoom: 1, ox: 0, oy: 0 },
      imageSize: { w: 100, h: 80 },
      selection: ACTIVE_SELECTION,
      draft: {
        kind: 'rect',
        startX: 2,
        startY: 2,
        curX: 20,
        curY: 20,
        lockSquare: false,
        fromCenter: false,
        combine: 'replace',
      },
      maskOverlay: false,
      cache,
      colors,
      dashOffset: 0,
    });
    // 確定選択（黒＋白の 2 ストローク）＋ 仮矩形（黒＋白の 2 ストローク）＝計 4 回 stroke
    expect(ctx.stroke).toHaveBeenCalledTimes(4);
    expect(ctx.setLineDash).toHaveBeenCalledWith([8, 8]);

    // Major 8: maskOverlayTone='scrim' で --mask-overlay-scrim 色を使ってオーバーレイ表示する
    fillStyles.length = 0;
    drawSelectionOverlay({
      ctx,
      width: 200,
      height: 160,
      dpr: 2,
      transform: { zoom: 1, ox: 0, oy: 0 },
      imageSize: { w: 100, h: 80 },
      selection: null,
      draft: null,
      maskOverlay: true,
      maskOverlayTone: 'scrim',
      cache,
      colors,
      dashOffset: 0,
    });
    expect(fillStyles).toContain('rgba(8, 8, 10, 0.58)');

    // M3: 大径（255px）選択ブラシ仮描きは画素ごとの fillRect 爆発を起こさず O(頂点数) で描く
    vi.mocked(ctx.fillRect).mockClear();
    vi.mocked(ctx.stroke).mockClear();
    vi.mocked(ctx.fill).mockClear();
    drawSelectionOverlay({
      ctx,
      width: 200,
      height: 160,
      dpr: 2,
      transform: { zoom: 1, ox: 0, oy: 0 },
      imageSize: { w: 100, h: 80 },
      selection: null,
      draft: {
        kind: 'brush',
        mode: 'add',
        brush: { shape: 'circle', size: 255 },
        points: [
          [10, 10],
          [50, 40],
          [90, 70],
        ],
      },
      maskOverlay: false,
      cache,
      colors,
      dashOffset: 0,
    });
    expect(ctx.fillRect).not.toHaveBeenCalled();
    expect(ctx.stroke).toHaveBeenCalledTimes(1);

    // 角筆 255px も 2 線分＝2 回の fill（数万回の fillRect ではない）かつ減算色は不透明 RGB + globalAlpha 転写（R2-m1）
    vi.mocked(ctx.fill).mockClear();
    drawSelectionOverlay({
      ctx,
      width: 200,
      height: 160,
      dpr: 2,
      transform: { zoom: 1, ox: 0, oy: 0 },
      imageSize: { w: 100, h: 80 },
      selection: null,
      draft: {
        kind: 'brush',
        mode: 'subtract',
        brush: { shape: 'square', size: 255 },
        points: [
          [10, 10],
          [50, 40],
          [90, 70],
        ],
      },
      maskOverlay: false,
      cache,
      colors,
      dashOffset: 0,
    });
    expect(ctx.fillRect).not.toHaveBeenCalled();
    expect(ctx.fill).toHaveBeenCalledTimes(2);
    expect(ctx.fillStyle).toBe('rgb(232, 76, 76)');
    expect(ctx.globalAlpha).toBeCloseTo(0.42);
    cache.clear();
  });

  it('C1・C2：SelectionOverlay は初回マウントで rAF を起動し、draft 更新でリフローせず、reduced-motion・比較中・筆単独は rAF を回さない', () => {
    const rafSpy = vi.spyOn(window, 'requestAnimationFrame').mockImplementation(() => 99);
    const cafSpy = vi.spyOn(window, 'cancelAnimationFrame').mockImplementation(() => undefined);
    const origMatchMedia = window.matchMedia;
    let reduced = false;
    window.matchMedia = vi.fn().mockImplementation((q: string) => ({
      matches: q.includes('prefers-reduced-motion') ? reduced : false,
      media: q,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }));

    // 1. C1 対照確認：prefers-reduced-motion: false＋アクティブ選択で初回マウント時に確実に rAF が起動する
    imageStoreMod.useImageStore.setState({ selection: ACTIVE_SELECTION });
    const hostDiv = document.createElement('div');
    const rectSpy = vi
      .spyOn(hostDiv, 'getBoundingClientRect')
      .mockReturnValue(new DOMRect(0, 0, 400, 300));
    const { container, unmount } = render(<SelectionOverlay />, {
      container: document.body.appendChild(hostDiv),
    });
    const canvas = container.querySelector('[data-selection-overlay]')!;
    expect(canvas).not.toHaveAttribute('data-suppressed');
    expect(rafSpy).toHaveBeenCalledTimes(1);
    const initialRectCalls = rectSpy.mock.calls.length;

    // 2. C2 確認：draft の連続更新で useLayoutEffect 再実行や getBoundingClientRect() リフローが起きない
    act(() => {
      imageStoreMod.useImageStore.setState({
        selectionDraft: {
          kind: 'rect',
          startX: 1,
          startY: 1,
          curX: 20,
          curY: 20,
          lockSquare: false,
          fromCenter: false,
          combine: 'replace',
        },
      });
    });
    expect(rectSpy.mock.calls.length).toBe(initialRectCalls);
    expect(rafSpy).toHaveBeenCalledTimes(1);

    // 3. 比較ホールド中は選択状態を保ったまま一時非表示になり、rAF を止める
    act(() => {
      imageStoreMod.useImageStore.setState({
        compare: { mode: 'original', node: null, source: 'key', opName: null },
      });
    });
    expect(canvas).toHaveAttribute('data-suppressed', 'true');
    expect(cafSpy).toHaveBeenCalledWith(99);
    expect(imageStoreMod.useImageStore.getState().selection?.active).toBe(true);
    unmount();

    // 4. ブラシで選ぶ仮描き単独（選択なし）では 60fps 点線 rAF を回さない
    rafSpy.mockClear();
    imageStoreMod.useImageStore.setState({
      compare: null,
      selection: null,
      selectionDraft: {
        kind: 'brush',
        mode: 'add',
        brush: { shape: 'circle', size: 16 },
        points: [[10, 10]],
      },
    });
    const rBrush = render(
      <div>
        <SelectionOverlay />
      </div>,
    );
    expect(rafSpy).not.toHaveBeenCalled();
    rBrush.unmount();

    // 5. prefers-reduced-motion: true ではアクティブ選択があっても rAF を回さない
    reduced = true;
    rafSpy.mockClear();
    imageStoreMod.useImageStore.setState({ selection: ACTIVE_SELECTION, selectionDraft: null });
    const rReduced = render(
      <div>
        <SelectionOverlay />
      </div>,
    );
    expect(rafSpy).not.toHaveBeenCalled();
    rReduced.unmount();

    rafSpy.mockRestore();
    cafSpy.mockRestore();
    window.matchMedia = origMatchMedia;
  });
});
