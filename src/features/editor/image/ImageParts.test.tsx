import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../../i18n/ja';
import type { EditNodeDto } from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import { autoAdjustNode, sendParam, useEditorStore } from '../editorStore';
import { ImageMeta, ImageOps } from './ImageParts';
import { useImageStore } from './imageStore';

vi.mock('../editorStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../editorStore')>()),
  autoAdjustNode: vi.fn(),
  sendParam: vi.fn(),
}));

vi.mock('../../../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/items')>()),
  getItemDetail: vi.fn(async () => ({ originalName: 'hero.png' })),
}));

const t = ja.editor;

afterEach(() => {
  vi.clearAllMocks();
  useEditorStore.setState({
    phase: 'closed',
    kind: null,
    item: null,
    source: null,
    selected: null,
  });
  useImageStore.setState({ view: null });
});

describe('画像の右パネル（ImageOps）', () => {
  it('引数の欄の既定値は今の出力の大きさ（点を「指定する」にすると真ん中）', () => {
    const pivot = {
      id: 4,
      op: 'meta.set_pivot',
      v: 1,
      enabled: true,
      params: { pivot: null },
      log: null,
    } as EditNodeDto;
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      item: { id: 7, title: 'hero', ext: 'png', kind: 'image' } as ItemSummaryDto,
      doc: { order: [4], nodes: { 4: pivot }, outputs: [] },
      selected: 4,
      issues: [],
      warnings: [],
    });
    useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 32,
        frames: [],
        format: 'rgba8',
        colorSpace: 'srgb',
        unmanagedColorProfile: null,
        fallback: null,
      },
    });
    render(<ImageOps />);
    fireEvent.click(screen.getByRole('switch', { name: t.specifyParam('ピボット') }));
    expect(sendParam).toHaveBeenLastCalledWith(4, 'pivot', {
      kind: 'set',
      value: { x: 32, y: 16 },
    });
    // 出力の行は画像の形式の表から組む
    expect(screen.getByRole('combobox', { name: t.output })).toHaveValue('keep');
  });

  it('レベル補正・ホワイトバランスでは 1 枚画像のときだけ［自動］を出し、押下で autoAdjustNode を呼ぶ', () => {
    const levels = {
      id: 10,
      op: 'adjust.levels',
      v: 1,
      enabled: true,
      params: {},
      log: null,
    } as EditNodeDto;
    const wb = {
      id: 11,
      op: 'adjust.white_balance',
      v: 1,
      enabled: true,
      params: {},
      log: null,
    } as EditNodeDto;
    const exp = {
      id: 12,
      op: 'adjust.exposure',
      v: 1,
      enabled: true,
      params: { ev: 0 },
      log: null,
    } as EditNodeDto;
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      item: { id: 7, title: 'hero', ext: 'png', kind: 'image' } as ItemSummaryDto,
      source: { kind: 'image', width: 64, height: 32, frames: null, format: 'rgba8', audio: null },
      doc: { order: [10, 11, 12], nodes: { 10: levels, 11: wb, 12: exp }, outputs: [] },
      selected: 10,
      issues: [],
      warnings: [],
    });
    useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 32,
        frames: [{ index: 0, x: 0, y: 0, w: 64, h: 32, durationMs: null }],
        format: 'rgba8',
        colorSpace: 'srgb',
        unmanagedColorProfile: null,
        fallback: null,
      },
    });
    const { rerender } = render(<ImageOps />);
    const levelsBtn = screen.getByRole('button', { name: t.autoAdjustLabel('レベル補正') });
    fireEvent.click(levelsBtn);
    expect(autoAdjustNode).toHaveBeenCalledWith(10);

    // ホワイトバランスでも表示・押下できる
    useEditorStore.setState({ selected: 11 });
    rerender(<ImageOps />);
    const wbBtn = screen.getByRole('button', { name: t.autoAdjustLabel('ホワイトバランス') });
    fireEvent.click(wbBtn);
    expect(autoAdjustNode).toHaveBeenCalledWith(11);

    // 対応外の操作（露出）には出さない
    useEditorStore.setState({ selected: 12 });
    rerender(<ImageOps />);
    expect(screen.queryByRole('button', { name: /自動補正/ })).toBeNull();

    // フレームの列（source.kind === 'frames' や複数フレーム）では出さない
    useEditorStore.setState({
      selected: 10,
      source: { kind: 'frames', width: 64, height: 32, frames: 3, format: 'rgba8', audio: null },
    });
    rerender(<ImageOps />);
    expect(screen.queryByRole('button', { name: /自動補正/ })).toBeNull();
  });

  it('Display P3 のときメタ行に Display P3 を出し、色の引数の見本とグラデーションも display-p3 になる', () => {
    const canvasOp = {
      id: 20,
      op: 'image.canvas',
      v: 1,
      enabled: true,
      params: { rect: { x: 0, y: 0, w: 64, h: 32 }, fill: [255, 0, 0, 255] },
      log: null,
    } as EditNodeDto;
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      item: { id: 7, title: 'p3', ext: 'png', kind: 'image' } as ItemSummaryDto,
      doc: { order: [20], nodes: { 20: canvasOp }, outputs: [] },
      selected: 20,
      issues: [],
      warnings: [],
    });
    useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 32,
        frames: [],
        format: 'rgba8',
        colorSpace: 'display-p3',
        unmanagedColorProfile: null,
        fallback: null,
      },
    });
    const { container } = render(
      <>
        <ImageMeta />
        <ImageOps />
      </>,
    );
    expect(screen.getByText(/Display P3/)).toBeInTheDocument();
    const swatchBtn = screen.getByRole('button', { name: /広げた部分の色/ });
    const swatchFill = swatchBtn.querySelector('span');
    expect(swatchFill?.getAttribute('style')).toContain('color(display-p3 1 0 0)');
    // ピッカーを開くと色相・彩度などのグラデーションが in display-p3 to right で描かれる
    fireEvent.click(swatchBtn);
    const gradients = Array.from(container.querySelectorAll('span[style*="linear-gradient"]')).map(
      (el) => el.getAttribute('style') ?? '',
    );
    expect(gradients.length).toBeGreaterThanOrEqual(3);
    expect(gradients.every((g) => g.includes('linear-gradient(in display-p3 to right,'))).toBe(
      true,
    );
  });

  it('非対応 ICC プロファイル（名前あり・無名とも）は保存警告に混ぜずに警告欄へ出す', () => {
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      item: { id: 8, title: 'adobe', ext: 'png', kind: 'image' } as ItemSummaryDto,
      doc: { order: [], nodes: {}, outputs: [] },
      selected: null,
      issues: [],
      warnings: [],
    });
    useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 32,
        frames: [],
        format: 'rgb8',
        colorSpace: 'srgb',
        unmanagedColorProfile: { name: 'Adobe RGB (1998)' },
        fallback: null,
      },
    });
    const { rerender } = render(<ImageOps />);
    expect(screen.getByText(t.unmanagedColorProfile('Adobe RGB (1998)'))).toBeInTheDocument();
    expect(useEditorStore.getState().warnings).toEqual([]);

    // 破損・無名 ICC（name: null）でも警告が消えない
    useImageStore.setState({
      view: {
        ...useImageStore.getState().view!,
        unmanagedColorProfile: { name: null },
      },
    });
    rerender(<ImageOps />);
    expect(screen.getByText(t.unmanagedColorProfile(null))).toBeInTheDocument();
  });
});
