import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { isSubmenu, type MenuAction, type MenuEntry } from '../../components/Menu/menuStore';
import { jaApp } from '../../i18n/ja/app';
import { jaLibrary } from '../../i18n/ja/library';
import { exporting, pngSequence } from '../../i18n/ja/workflows/export';
import { type AnimDto, type AssetDto, getAnim, getAsset } from '../../ipc/asset';
import { pickExportFolder } from '../../ipc/dialogs';
import { exportPngSequence, type PngSequenceExportResultDto } from '../../ipc/export';
import { getItemDetail, type ItemSummaryDto, unitEntry } from '../../ipc/items';
import { revealPath } from '../../ipc/library';
import { IpcError } from '../../ipc/result';
import { getCached, invalidateItems } from '../../stores/itemCache';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { bumpRevision } from '../../stores/revisionStore';
import { useViewStore } from '../../stores/viewStore';
import { imageAsset, summary } from '../asset/testAssets';
import { QuickLook } from '../library/QuickLook';
import { itemMenu } from '../library/itemMenu';
import { EMPTY_SELECTION, selectOne } from '../library/selection';
import { PngSequenceExportDialog } from './PngSequenceExportDialog';
import {
  deduplicateTagSegments,
  defaultPrefixOf,
  parseCodecAnimInfo,
  previewPngSequence,
  sanitizeSegment,
  tagExportFrameCount,
} from './pngSequencePreview';
import {
  closePngSequenceDialog,
  openPngSequenceDialog,
  usePngSequenceStore,
} from './pngSequenceStore';

vi.mock('../../ipc/asset', () => ({
  getAsset: vi.fn(),
  getAnim: vi.fn(),
}));
vi.mock('../../ipc/dialogs', () => ({
  pickExportFolder: vi.fn(),
}));
vi.mock('../../ipc/export', () => ({
  exportPngSequence: vi.fn(),
}));
vi.mock('../../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/items')>()),
  getItemDetail: vi.fn(),
}));
vi.mock('../../ipc/library', () => ({
  revealPath: vi.fn(async () => null),
}));
vi.mock('../../stores/noticeStore', () => ({
  notify: vi.fn(),
}));
vi.mock('../../stores/itemCache', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../stores/itemCache')>()),
  getCached: vi.fn(),
  getCachedUnit: vi.fn(),
  requestItems: vi.fn(),
}));

const t = pngSequence;

const SAMPLE_ANIM: AnimDto = {
  hash: 'ab'.repeat(32),
  version: 1,
  rev: 0,
  canvasW: 32,
  canvasH: 32,
  cols: 4,
  frameCount: 8,
  durations: [100, 100, 100, 100, 100, 100, 100, 100],
  tags: [
    { name: 'walk', from: 0, to: 3, direction: 'forward', repeat: 0 },
    { name: 'bounce', from: 4, to: 7, direction: 'pingPong', repeat: 0 },
  ],
};

function makeDetail(item: ItemSummaryDto, codecInfo: string | null = null) {
  return {
    item,
    mime: 'image/png',
    codecInfo,
    originalName: `${item.title}.${item.ext}`,
    originalPath: null,
    note: null,
    trashedAt: null,
    tags: [],
    folders: [],
    units: [],
    sourceUrl: null,
  };
}

function deferred<T>() {
  let resolve: (v: T) => void = () => undefined;
  let reject: (e: unknown) => void = () => undefined;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

beforeEach(() => {
  vi.clearAllMocks();
  closePngSequenceDialog();
  useViewStore.setState({ view: { kind: 'all' }, selection: EMPTY_SELECTION });
  useLibraryStore.setState({
    status: 'open',
    sessionSeq: 10,
    info: {
      sessionId: 77,
      path: '/tmp/L.kuralib',
      name: 'L',
      itemCount: 1,
      integrity: null,
    },
  });
});

describe('pngSequencePreview（ファイル名サニタイズとプレビュー）', () => {
  it('Rust と同じ規則で禁止文字・パストラバーサル・衝突タグをサニタイズする', () => {
    expect(sanitizeSegment('../evil', 'frame')).toBe('_evil');
    expect(sanitizeSegment('../..', 'frame')).toBe('frame');
    expect(sanitizeSegment('.hidden', 'frame')).toBe('hidden');
    expect(sanitizeSegment('a/b\\c', 'tag')).toBe('a_b_c');
    expect(deduplicateTagSegments(['a/b', 'a_b', 'Walk', 'walk'])).toEqual([
      'a_b',
      'a_b_2',
      'Walk',
      'walk_2',
    ]);
  });

  it('defaultPrefixOf は末尾拡張子だけ除去してドット入りタイトルを保持し、タグ計算は Rust と一致する', () => {
    expect(defaultPrefixOf('hero.walk', 'aseprite')).toBe('hero.walk');
    expect(defaultPrefixOf('hero.walk.aseprite', 'aseprite')).toBe('hero.walk');
    expect(defaultPrefixOf('hero.walk.ASEPRITE', 'aseprite')).toBe('hero.walk');
    expect(defaultPrefixOf('tiles.png', 'png')).toBe('tiles');
    // 1 コマ・2 コマの pingPong / pingPongReverse と範囲外クランプ共有ベクタ
    const mk = (direction: AnimDto['tags'][number]['direction'], from: number, to: number) => ({
      name: 't',
      from,
      to,
      direction,
      repeat: 0,
    });
    expect(tagExportFrameCount(6, mk('pingPong', 2, 2), 'expandDirection')).toBe(1);
    expect(tagExportFrameCount(6, mk('pingPong', 2, 3), 'expandDirection')).toBe(2);
    expect(tagExportFrameCount(6, mk('pingPongReverse', 2, 2), 'expandDirection')).toBe(1);
    expect(tagExportFrameCount(6, mk('pingPongReverse', 2, 3), 'expandDirection')).toBe(2);
    expect(tagExportFrameCount(3, mk('forward', 7, 9), 'expandDirection')).toBe(1);
    expect(
      parseCodecAnimInfo(
        '{"frameCount":12,"tags":[{"name":"run","from":0,"to":3,"direction":"forward"}]}',
      ),
    ).toEqual({
      frameCount: 12,
      durations: [],
      tags: [{ name: 'run', from: 0, to: 3, direction: 'forward', repeat: 0 }],
    });
  });

  it('タグ展開・元フレーム順・全タグ・上限超過を正しく見積もる', () => {
    const ppExpand = previewPngSequence({
      mode: 'animated',
      prefix: 'hero',
      digits: 4,
      createSubfolder: true,
      writeJsonSidecar: true,
      frameCount: 8,
      tags: SAMPLE_ANIM.tags,
      scope: { type: 'tag', name: 'bounce' },
      tagOrder: 'expandDirection',
    });
    // 4..7 pingPong -> 6 フレーム
    expect(ppExpand).toEqual({
      prefix: 'hero',
      subfolder: 'hero',
      frameCount: 6,
      firstFile: 'hero_bounce_0001.png',
      lastFile: 'hero_bounce_0006.png',
      sidecarFile: 'hero.json',
      exceedsCap: false,
    });

    const ppSource = previewPngSequence({
      mode: 'animated',
      prefix: 'hero',
      digits: 3,
      createSubfolder: false,
      writeJsonSidecar: false,
      frameCount: 8,
      tags: SAMPLE_ANIM.tags,
      scope: { type: 'tag', name: 'bounce' },
      tagOrder: 'sourceOrder',
    });
    expect(ppSource.frameCount).toBe(4);
    expect(ppSource.firstFile).toBe('hero_bounce_001.png');
    expect(ppSource.lastFile).toBe('hero_bounce_004.png');
    expect(ppSource.sidecarFile).toBeNull();

    const capped = previewPngSequence({
      mode: 'grid',
      prefix: 'huge',
      digits: 4,
      createSubfolder: false,
      writeJsonSidecar: false,
      frameCount: 2500,
      tags: [],
      scope: { type: 'allFrames' },
      tagOrder: 'expandDirection',
    });
    expect(capped.exceedsCap).toBe(true);
  });
});

describe('PngSequenceExportDialog', () => {
  it('アニメーション素材：ライブプレビュー・タグ設定・sessionId 転送・完了トーストの Finder で表示', async () => {
    const item = summary({ id: 10, title: 'hero_walk.aseprite', ext: 'aseprite', animated: true });
    vi.mocked(getItemDetail).mockResolvedValue(makeDetail(item));
    vi.mocked(getAsset).mockResolvedValue(imageAsset({ itemId: 10, ext: 'aseprite' }));
    vi.mocked(getAnim).mockResolvedValue(SAMPLE_ANIM);
    vi.mocked(pickExportFolder).mockResolvedValue('/Users/me/export');
    vi.mocked(exportPngSequence).mockResolvedValue({
      outputDir: '/Users/me/export/hero_walk',
      writtenFiles: ['hero_walk_walk_0001.png', 'hero_walk_walk_0002.png'],
      frameCount: 4,
      skippedEmptyCount: 0,
      sidecarPath: '/Users/me/export/hero_walk/hero_walk.json',
    });

    openPngSequenceDialog(10, 'walk');
    render(<PngSequenceExportDialog />);

    // 初期タグ walk が選ばれ、プレビューに反映される
    const preview = await screen.findByTestId('png-seq-preview');
    expect(preview).toHaveTextContent('hero_walk/');
    expect(preview).toHaveTextContent(
      'hero_walk_walk_0001.png 〜 hero_walk_walk_0004.png（4 ファイル）',
    );
    expect(preview).toHaveTextContent('＋ hero_walk.json');
    // アニメモードなのでグリッド専用の「完全透明セルを除外」は出ない
    expect(screen.queryByRole('switch', { name: t.skipEmptyCells })).toBeNull();

    // 桁数を 3 桁に変えるとプレビューが即座に更新される
    fireEvent.click(screen.getByRole('button', { name: t.digitsValue(3) }));
    expect(screen.getByTestId('png-seq-preview')).toHaveTextContent(
      'hero_walk_walk_001.png 〜 hero_walk_walk_004.png（4 ファイル）',
    );

    // 書き出し先を選ぶまでは送信無効
    const submit = screen.getByRole('button', { name: t.start });
    expect(submit).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: t.choose }));
    await waitFor(() => expect(screen.getByText('/Users/me/export')).toBeInTheDocument());
    expect(submit).toBeEnabled();

    // 書き出し実行：sessionId 77 が渡され、完了トーストの「Finder で表示」で revealPath が呼ばれる
    fireEvent.click(submit);
    await waitFor(() =>
      expect(exportPngSequence).toHaveBeenCalledWith(
        {
          itemId: 10,
          destDir: '/Users/me/export',
          prefix: 'hero_walk',
          digits: 3,
          createSubfolder: true,
          overwrite: false,
          writeJsonSidecar: true,
          mode: {
            type: 'animated',
            scope: { type: 'tag', name: 'walk' },
            tagOrder: 'expandDirection',
          },
        },
        77,
      ),
    );
    await waitFor(() => expect(usePngSequenceStore.getState().itemId).toBeNull());
    expect(notify).toHaveBeenCalledWith(
      t.done('4'),
      expect.objectContaining({ label: exporting.reveal }),
    );
    const action = vi.mocked(notify).mock.calls[0]?.[1];
    action?.run();
    expect(revealPath).toHaveBeenCalledWith('/Users/me/export/hero_walk');
  });

  it('格子スプライトシート：完全透明セル除外・衝突エラー表示と上書き再試行', async () => {
    const item = summary({ id: 20, title: 'tiles.png', ext: 'png', animated: true });
    const gridAsset: AssetDto = imageAsset({
      itemId: 20,
      width: 64,
      height: 32,
      settings: {
        ...imageAsset().settings,
        grid: {
          cellW: 16,
          cellH: 16,
          offsetX: 0,
          offsetY: 0,
          gapX: 0,
          gapY: 0,
          count: null,
        },
      },
      effective: { pixelArt: true, animated: true, frameCount: 8 },
    });
    vi.mocked(getItemDetail).mockResolvedValue(makeDetail(item));
    vi.mocked(getAsset).mockResolvedValue(gridAsset);
    vi.mocked(pickExportFolder).mockResolvedValue('/Users/me/out');
    vi.mocked(exportPngSequence)
      .mockRejectedValueOnce(
        new IpcError({
          code: 'Conflict',
          message: '書き出し先に同名のファイルがすでにあります: tiles_0001.png',
        }),
      )
      .mockResolvedValueOnce({
        outputDir: '/Users/me/out/tiles',
        writtenFiles: ['tiles_0001.png'],
        frameCount: 6,
        skippedEmptyCount: 2,
        sidecarPath: null,
      });

    openPngSequenceDialog(20);
    render(<PngSequenceExportDialog />);

    await screen.findByTestId('png-seq-preview');
    expect(screen.getByText(/スプライトシート格子（16 × 16 · 8 セル）/)).toBeInTheDocument();
    // グリッド専用スイッチがあり、アニメ専用スコープはない
    const skipSwitch = screen.getByRole('switch', { name: t.skipEmptyCells });
    fireEvent.click(skipSwitch);
    expect(screen.queryByRole('combobox', { name: t.scope })).toBeNull();
    // skipEmptyCells 有効時はプレビューに「最大 N 枚・完全透明セルは書き出し時に除外」の上限注記が出る
    expect(screen.getByTestId('png-seq-preview')).toHaveTextContent(
      t.previewRangeMax('tiles_0001.png', 'tiles_0008.png', '8'),
    );

    fireEvent.click(screen.getByRole('button', { name: t.choose }));
    await waitFor(() => expect(screen.getByText('/Users/me/out')).toBeInTheDocument());

    // 1 回目：衝突エラーでダイアログは閉じずにエラー表示
    fireEvent.click(screen.getByRole('button', { name: t.start }));
    expect(await screen.findByRole('alert')).toHaveTextContent('tiles_0001.png');
    expect(usePngSequenceStore.getState().itemId).toBe(20);

    // 上書きに切り替えて再実行 → 成功トースト（スキップ件数付き）
    fireEvent.click(screen.getByRole('button', { name: t.collisionOverwrite }));
    fireEvent.click(screen.getByRole('button', { name: t.start }));
    await waitFor(() =>
      expect(exportPngSequence).toHaveBeenLastCalledWith(
        expect.objectContaining({
          overwrite: true,
          mode: { type: 'grid', skipEmptyCells: true },
        }),
        77,
      ),
    );
    await waitFor(() => expect(usePngSequenceStore.getState().itemId).toBeNull());
    expect(notify).toHaveBeenCalledWith(t.doneWithSkipped('6', '2'), expect.any(Object));
  });

  it('書き出し中にライブラリが切り替わるとダイアログを閉じ、遅延応答を破棄する', async () => {
    const item = summary({ id: 30, title: 'hero.gif', ext: 'gif', animated: true });
    vi.mocked(getItemDetail).mockResolvedValue(makeDetail(item));
    vi.mocked(getAsset).mockResolvedValue(imageAsset({ itemId: 30, ext: 'gif' }));
    vi.mocked(getAnim).mockResolvedValue(SAMPLE_ANIM);
    vi.mocked(pickExportFolder).mockResolvedValue('/Users/me/out');
    const pending = deferred<PngSequenceExportResultDto>();
    vi.mocked(exportPngSequence).mockReturnValue(pending.promise);

    openPngSequenceDialog(30);
    render(<PngSequenceExportDialog />);

    await screen.findByTestId('png-seq-preview');
    fireEvent.click(screen.getByRole('button', { name: t.choose }));
    await waitFor(() => expect(screen.getByText('/Users/me/out')).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: t.start }));
    await waitFor(() => expect(exportPngSequence).toHaveBeenCalledTimes(1));

    // ライブラリ切替（sessionSeq 増加）でダイアログが閉じる
    act(() => {
      useLibraryStore.setState({ sessionSeq: 11 });
    });
    expect(screen.queryByRole('dialog')).toBeNull();

    // 切替前の遅延完了が届いてもトーストを出さない
    await act(async () => {
      pending.resolve({
        outputDir: '/Users/me/out/hero',
        writtenFiles: ['hero_0001.png'],
        frameCount: 1,
        skippedEmptyCount: 0,
        sidecarPath: null,
      });
    });
    expect(notify).not.toHaveBeenCalled();
  });

  it('QuickLook と同時マウントしてもダイアログ表示中は QuickLook が隠れて前面操作でき、閉じると復帰する（M29-2 回帰）', async () => {
    const item = summary({ id: 40, title: 'hero.walk', ext: 'aseprite', animated: true });
    vi.mocked(getCached).mockImplementation((id) => (id === 40 ? item : undefined));
    vi.mocked(getItemDetail).mockResolvedValue(makeDetail(item));
    vi.mocked(getAsset).mockResolvedValue(imageAsset({ itemId: 40, ext: 'aseprite' }));
    vi.mocked(getAnim).mockResolvedValue(SAMPLE_ANIM);

    useLibraryStore.setState({
      list: { ids: Uint32Array.from([40]), aspects: new Uint16Array(1), groups: [] },
    });
    useViewStore.setState({ quickLook: true, selection: selectOne(40) });

    render(
      <>
        <QuickLook />
        <PngSequenceExportDialog />
      </>,
    );

    // 最初は QuickLook ダイアログが表示されている
    expect(screen.getByRole('dialog', { name: 'hero.walk' })).toBeInTheDocument();

    // 連番 PNG 書き出しダイアログを開くと QuickLook が隠れ、書き出しダイアログだけが表示される
    act(() => {
      openPngSequenceDialog(40, 'walk');
    });
    expect(screen.queryByRole('dialog', { name: 'hero.walk' })).toBeNull();
    expect(await screen.findByRole('dialog', { name: t.title })).toBeInTheDocument();
    // ドット入りタイトル 'hero.walk' が 'hero' に潰れず保持される
    await waitFor(() => expect(screen.getByDisplayValue('hero.walk')).toBeInTheDocument());

    // 閉じると QuickLook が復帰する
    fireEvent.click(screen.getByRole('button', { name: jaApp.common.cancel }));
    expect(screen.queryByRole('dialog', { name: t.title })).toBeNull();
    expect(screen.getByRole('dialog', { name: 'hero.walk' })).toBeInTheDocument();
  });

  it('表示中の格子変更を検知してプレビューを自動更新し、getAnim の Busy 再試行と TooLarge フォールバックに対応する', async () => {
    // 1. 表示中の格子更新でプレビューが自動追従（入力済み prefix は保持）
    const gridItem = summary({ id: 50, title: 'sheet', ext: 'png', animated: true });
    const grid4 = imageAsset({
      itemId: 50,
      width: 32,
      height: 32,
      settings: {
        ...imageAsset().settings,
        grid: {
          cellW: 16,
          cellH: 16,
          offsetX: 0,
          offsetY: 0,
          gapX: 0,
          gapY: 0,
          count: null,
        },
      },
      effective: { pixelArt: true, animated: true, frameCount: 4 },
    });
    const grid16 = imageAsset({
      ...grid4,
      settings: {
        ...grid4.settings,
        grid: { ...grid4.settings.grid!, cellW: 8, cellH: 8 },
      },
      effective: { pixelArt: true, animated: true, frameCount: 16 },
    });
    vi.mocked(getItemDetail).mockResolvedValue(makeDetail(gridItem));
    vi.mocked(getAsset).mockResolvedValueOnce(grid4).mockResolvedValueOnce(grid16);

    openPngSequenceDialog(50);
    const { unmount } = render(<PngSequenceExportDialog />);
    await waitFor(() =>
      expect(screen.getByTestId('png-seq-preview')).toHaveTextContent('sheet_0004.png'),
    );
    fireEvent.change(screen.getByLabelText(t.prefix), { target: { value: 'custom_pref' } });

    act(() => {
      invalidateItems([50]);
      bumpRevision();
    });
    await waitFor(() =>
      expect(screen.getByTestId('png-seq-preview')).toHaveTextContent('custom_pref_0016.png'),
    );
    unmount();
    closePngSequenceDialog();

    // 2. getAnim の Busy はキャンセル可能バックオフ後に 1 回再試行してタグを取得し、閉じる時は再試行をキャンセルする
    const animItem = summary({ id: 51, title: 'big', ext: 'aseprite', animated: true });
    vi.mocked(getItemDetail).mockResolvedValue(makeDetail(animItem));
    vi.mocked(getAsset).mockResolvedValue(imageAsset({ itemId: 51, ext: 'aseprite' }));
    vi.mocked(getAnim)
      .mockRejectedValueOnce(new IpcError({ code: 'Busy', message: 'busy' }))
      .mockResolvedValueOnce(SAMPLE_ANIM);

    openPngSequenceDialog(51);
    const v2 = render(<PngSequenceExportDialog busyRetryDelayMs={10} />);
    await waitFor(() => expect(getAnim).toHaveBeenCalledTimes(2));
    expect(screen.getByRole('option', { name: /walk/ })).toBeInTheDocument();
    v2.unmount();
    closePngSequenceDialog();

    // バックオフ待機中にアンマウントしたら 2 回目の getAnim は呼ばれない
    vi.mocked(getAnim).mockClear();
    vi.mocked(getAnim).mockRejectedValueOnce(new IpcError({ code: 'Busy', message: 'busy' }));
    openPngSequenceDialog(51);
    const vCancel = render(<PngSequenceExportDialog busyRetryDelayMs={250} />);
    await waitFor(() => expect(getAnim).toHaveBeenCalledTimes(1));
    vCancel.unmount();
    closePngSequenceDialog();
    await new Promise((r) => setTimeout(r, 30));
    expect(getAnim).toHaveBeenCalledTimes(1);

    // 3. getAnim が TooLarge かつ effective.frameCount が null でも、注意表示＋書き出しボタン有効を維持し、
    //    背景リフレッシュが一時失敗しても読み込み済みなら書き出しボタンを無効化しない
    const hugeItem = summary({ id: 52, title: 'huge', ext: 'aseprite', animated: true });
    vi.mocked(getItemDetail).mockResolvedValue(makeDetail(hugeItem));
    vi.mocked(getAsset)
      .mockResolvedValueOnce(
        imageAsset({
          itemId: 52,
          ext: 'aseprite',
          effective: { pixelArt: true, animated: true, frameCount: null },
        }),
      )
      .mockRejectedValueOnce(new Error('temporary refresh error'));
    vi.mocked(getAnim).mockRejectedValueOnce(
      new IpcError({ code: 'TooLarge', message: 'too large' }),
    );
    vi.mocked(pickExportFolder).mockResolvedValue('/Users/me/out');

    openPngSequenceDialog(52);
    render(<PngSequenceExportDialog busyRetryDelayMs={0} />);
    expect(await screen.findByTestId('png-seq-tags-unavailable')).toHaveTextContent(
      t.animTagsUnavailable,
    );
    expect(screen.getByTestId('png-seq-preview')).toHaveTextContent(
      t.previewUnknownCount('huge_0001.png'),
    );
    fireEvent.click(screen.getByRole('button', { name: t.choose }));
    await waitFor(() => expect(screen.getByRole('button', { name: t.start })).toBeEnabled());

    // 背景リフレッシュが失敗しても既存 loaded があれば書き出しボタンは無効化されない
    act(() => {
      bumpRevision();
    });
    expect(await screen.findByRole('alert')).toHaveTextContent('temporary refresh error');
    expect(screen.getByRole('button', { name: t.start })).toBeEnabled();
  });
});

describe('itemMenu の「連番 PNG 書き出し…」表示条件', () => {
  const findSeqEntry = (entries: MenuEntry[]): MenuAction | undefined =>
    entries.find(
      (e): e is MenuAction =>
        e !== 'separator' && !isSubmenu(e) && e.label === jaLibrary.itemMenu.exportPngSequence,
    );

  it('非ゴミ箱の単一アニメ画像／格子スプライトにのみ表示され、静止画・動画・複数選択・ユニット・ゴミ箱には出ない', () => {
    const cache = new Map<number, ItemSummaryDto>([
      [1, summary({ id: 1, kind: 'image', ext: 'aseprite', animated: true, frameCount: 8 })],
      [2, summary({ id: 2, kind: 'image', ext: 'png', animated: true, frameCount: 4 })],
      [3, summary({ id: 3, kind: 'image', ext: 'png', animated: false, frameCount: 1 })],
      [4, summary({ id: 4, kind: 'video', ext: 'mp4', animated: false })],
    ]);
    vi.mocked(getCached).mockImplementation((id) => cache.get(id));

    // 単一アニメ画像：出る＆クリックでダイアログが開く
    const entry1 = findSeqEntry(itemMenu([1]));
    expect(entry1).toBeDefined();
    entry1?.onSelect();
    expect(usePngSequenceStore.getState().itemId).toBe(1);
    closePngSequenceDialog();

    // 単一格子スプライトシート（animated=true）：出る
    expect(findSeqEntry(itemMenu([2]))).toBeDefined();

    // 静止画・動画・複数選択・ユニット：出ない
    expect(findSeqEntry(itemMenu([3]))).toBeUndefined();
    expect(findSeqEntry(itemMenu([4]))).toBeUndefined();
    expect(findSeqEntry(itemMenu([1, 2]))).toBeUndefined();
    expect(findSeqEntry(itemMenu([unitEntry(1)]))).toBeUndefined();

    // ゴミ箱の中：出ない
    useViewStore.setState({ view: { kind: 'trash' } });
    expect(findSeqEntry(itemMenu([1]))).toBeUndefined();
  });
});
