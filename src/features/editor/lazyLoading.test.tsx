/**
 * Phase 3.3 遅延ロード＋横断 /tri-review 回帰テスト：
 * 1. 動的 import 待機中のライブラリ切替（onLibraryReset）で古いエディタが開かず closed に戻ること
 * 2. 連続 openEditor(A) → openEditor(B)（有効 DTO で phase:'open' 到達）＋異種切替での前 openEdit 中止
 * 3. キー・メニュー再送の背後漏洩防止（対照実験付き）＋LoadingModalFallback のフォーカス退避・Esc キャンセル
 * 4. 遅延 <Theater /> の <video> 未接続開始・接続前 seek 保持・detach/reattach 復帰
 * 5. 本番 startJobEvents() 配線経由での起動時保存失敗通知（editorSave をテストから直接 import しない）
 * 6. Editor の adapterPending ゲート（初回 Rulers/Controller 購読漏れ防止）・error 時非自動再読込・ダイアログ優先フォーカス
 * 7. LazyErrorBoundary / createCachedLazy のチャンク失敗からの局所復旧（App の <main> 非消滅）と同期キャッシュ
 * 8. NearDupOverlay 未ロード時の Triage 相互排他と遅延マウント中の phash 完了イベント捕捉
 */

import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { type ReactElement, useEffect } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { replayKey } from '../../app/appMenu';
import { createCachedLazy, LazySlot, LoadingModalFallback } from '../../app/lazyComponent';
import { editor } from '../../i18n/ja/editor';
import type { EditOpenedDto } from '../../ipc/edit';
import { cancelOpenEdit, listPendingSaves, openEdit } from '../../ipc/edit';
import type { ItemSummaryDto } from '../../ipc/items';
import { listJobs, onJobProgress, type JobProgress } from '../../ipc/jobs';
import { startJobEvents, useJobsStore } from '../../stores/jobsStore';
import { notifyLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';
import { useNoticeStore } from '../../stores/noticeStore';
import { useSettingsStore } from '../../stores/settingsStore';
import { useViewStore } from '../../stores/viewStore';
import { setRating, trashEntries } from '../library/actions';
import { handleLibraryKey } from '../library/useLibraryKeys';
import { useNearDupStore } from '../nearDup/nearDupStore';
import { PlaybackController } from '../player/engine/PlaybackController';
import type { MediaPort, Queue } from '../player/engine/types';
import { useTriageStore } from '../triage/triageStore';
import { Editor } from './Editor';
import {
  _resetEditorKindsForTest,
  _setKindLoaderForTest,
  editorKindModule,
  type EditorKindModule,
  openEditor,
  registerEditorKind,
} from './editorKinds';
import { closeEditor, useEditorStore } from './editorStore';

vi.mock('../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/edit')>()),
  openEdit: vi.fn(),
  closeEdit: vi.fn(async () => null),
  cancelOpenEdit: vi.fn(async () => null),
  listPendingSaves: vi.fn(async () => []),
  listEditFormats: vi.fn(async () => ({ formats: [] })),
  viewEdit: vi.fn(async () => ({
    status: {
      head: 0,
      savedHead: 0,
      dirty: false,
      canUndo: false,
      canRedo: false,
      provisional: false,
      saving: null,
      needsReopen: false,
    },
    doc: { base: null, order: [], nodes: [], outputs: [] },
    view: {
      type: 'shown',
      view: {
        type: 'image',
        level: 0,
        width: 64,
        height: 64,
        rev: 1,
        warnings: [],
        frame: 0,
        frames: 1,
      },
    },
    selection: null,
    created: [],
    rejected: null,
    notices: [],
  })),
}));

vi.mock('../../ipc/jobs', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/jobs')>()),
  listJobs: vi.fn(async () => []),
  onJobProgress: vi.fn(),
}));

vi.mock('../../ipc/nearDup', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/nearDup')>()),
  getNearDupStatus: vi.fn(async () => ({
    running: true,
    totalImages: 10,
    hashedImages: 5,
    missingImages: 5,
    unhashedImages: 5,
    lastRunAt: null,
  })),
  getNearDupGroups: vi.fn(async () => ({ groups: [], totalGroups: 0, truncated: false })),
}));

vi.mock('../library/actions', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../library/actions')>()),
  trashEntries: vi.fn(async () => {}),
  setRating: vi.fn(async () => {}),
}));

function makeItem(id: number, kind: ItemSummaryDto['kind'] = 'image'): ItemSummaryDto {
  return {
    id,
    hash: String(id).padStart(64, 'a'),
    ext: kind === 'video' ? 'mp4' : kind === 'audio' ? 'wav' : 'png',
    kind,
    title: `item-${id}`,
    width: 64,
    height: 64,
    durationMs: kind === 'video' ? 5000 : null,
    rating: 0,
    pixelArt: false,
    thumbState: 'ready',
    thumbRev: 1,
    proxyState: 'not_needed',
  } as unknown as ItemSummaryDto;
}

function makeOpenedDto(session: string): EditOpenedDto {
  return {
    session,
    source: {
      type: 'image',
      width: 64,
      height: 64,
      format: 'png',
      frames: 1,
      animated: false,
    },
    originalFormat: 'png',
    draft: { exists: false, opened: false, fresh: false, updatedAt: null },
    recipe: null,
    layersUnfolded: false,
    layerImportWarnings: [],
    result: {
      status: {
        head: 0,
        savedHead: 0,
        dirty: false,
        canUndo: false,
        canRedo: false,
        provisional: false,
        saving: null,
        needsReopen: false,
      },
      doc: { base: null, order: [], nodes: [], outputs: [] },
      view: {
        type: 'shown',
        view: {
          type: 'image',
          level: 0,
          width: 64,
          height: 64,
          rev: 1,
          warnings: [],
          frame: 0,
          frames: 1,
        },
      },
      selection: null,
      created: [],
      rejected: null,
      notices: [],
    },
  } as unknown as EditOpenedDto;
}

function fakeKindModule(
  kind: 'image' | 'audio',
  onCreate: (item: ItemSummaryDto) => void,
  StageComp?: () => ReactElement,
): EditorKindModule {
  const Empty = () => null;
  return {
    adapter: {
      kind,
      create: (item) => {
        onCreate(item);
        return {
          initialViewport: () => ({
            type: 'image',
            frame: 0,
            rect: null,
            scale: 1,
            interacting: false,
            focus: null,
          }),
          opened: () => undefined,
          viewport: () => ({
            type: 'image',
            frame: 0,
            rect: null,
            scale: 1,
            interacting: false,
            focus: null,
          }),
          onRejected: () => undefined,
          applyView: () => undefined,
          onFailed: () => undefined,
          settle: () => undefined,
          dispose: () => undefined,
        };
      },
    },
    ui: {
      Stage: StageComp ?? Empty,
      Tools: Empty,
      Meta: Empty,
      Capsule: Empty,
      Status: Empty,
      Ops: Empty,
    },
    keys: {},
  };
}

describe('Phase 3.3 遅延ロード回帰テスト', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    _resetEditorKindsForTest();
    void closeEditor({ restoreFocus: false });
    useTriageStore.setState({ open: false });
    useNearDupStore.getState().resetForLibrary();
    useSettingsStore.getState().close();
    useNoticeStore.getState().clear();
    useJobsStore.getState().resetForLibrary();
    useLibraryStore.setState({
      status: 'open',
      sessionSeq: 1,
      switching: false,
      info: {
        name: 'Lib A',
        path: '/tmp/lib-a.kuralib',
        itemCount: 1,
        integrity: null,
        sessionId: 1,
      },
      list: { ids: new Uint32Array([10]), aspects: new Uint16Array([1000]), groups: [] },
    });
    useViewStore.setState({
      view: { kind: 'all' },
      selection: { ids: [10], anchor: 10, focus: 10 },
      playlist: null,
      downloads: false,
      tags: false,
      recipe: null,
      starterRecipes: false,
      quickLook: false,
    });
  });

  afterEach(() => {
    _resetEditorKindsForTest();
    void closeEditor({ restoreFocus: false });
    useTriageStore.setState({ open: false });
    useNearDupStore.getState().resetForLibrary();
    useSettingsStore.getState().close();
  });

  it('1. 動的 import 待機中にライブラリが切り替わった場合、古いエディタは開かれず closed へ戻る', async () => {
    let resolveLoad: (mod: EditorKindModule) => void = () => undefined;
    const created: number[] = [];
    _setKindLoaderForTest(
      () =>
        new Promise<EditorKindModule>((resolve) => {
          resolveLoad = resolve;
        }),
    );

    const opening = openEditor(makeItem(10, 'image'));
    expect(useEditorStore.getState()).toMatchObject({
      phase: 'opening',
      kind: 'image',
      adapterPending: true,
    });

    // 本番と同じライブラリ切替（onLibraryReset + sessionSeq 増加）
    useLibraryStore.setState((s) => ({ sessionSeq: s.sessionSeq + 1 }));
    notifyLibraryReset();
    resolveLoad(fakeKindModule('image', (item) => created.push(item.id)));
    await opening;

    expect(created).toEqual([]);
    expect(openEdit).not.toHaveBeenCalled();
    expect(useEditorStore.getState()).toMatchObject({
      phase: 'closed',
      item: null,
      adapterPending: false,
    });
  });

  it('2. 連続 openEditor(A) → openEditor(B) は B のみ phase:open に到達し、異種切替で実行中 openEdit を確実にキャンセルする', async () => {
    vi.mocked(openEdit).mockImplementation(async (id) => makeOpenedDto(`sess-${id}`));
    let resolveLoad: (mod: EditorKindModule) => void = () => undefined;
    const created: number[] = [];
    _setKindLoaderForTest(
      () =>
        new Promise<EditorKindModule>((resolve) => {
          resolveLoad = resolve;
        }),
    );

    const openA = openEditor(makeItem(11, 'image'));
    const openB = openEditor(makeItem(22, 'image'));
    expect(useEditorStore.getState().item?.id).toBe(22);

    resolveLoad(fakeKindModule('image', (item) => created.push(item.id)));
    await Promise.all([openA, openB]);

    expect(created).toEqual([22]);
    expect(useEditorStore.getState()).toMatchObject({
      phase: 'open',
      item: expect.objectContaining({ id: 22 }),
      session: 'sess-22',
      adapterPending: false,
    });

    // 2b: 長時間の音声 openEdit 実行中に未ロード画像エディタへ切替え→画像ロード失敗しても音声を cancelOpenEdit する
    _resetEditorKindsForTest();
    void closeEditor({ restoreFocus: false });
    vi.mocked(cancelOpenEdit).mockClear();
    vi.mocked(openEdit).mockImplementationOnce(() => new Promise(() => undefined));
    registerEditorKind(
      'audio',
      fakeKindModule('audio', () => undefined),
    );
    _setKindLoaderForTest(async (kind) => {
      if (kind === 'image') throw new Error('chunk failed');
      return fakeKindModule('audio', () => undefined);
    });

    void openEditor(makeItem(30, 'audio'));
    await Promise.resolve();
    await openEditor(makeItem(31, 'image'));

    expect(cancelOpenEdit).toHaveBeenCalledWith(30);
    expect(useEditorStore.getState()).toMatchObject({ phase: 'error', adapterPending: false });
  });

  it('3. キー・メニュー再送の背後漏洩防止（対照実験付き）と LoadingModalFallback のフォーカス退避・Esc 中断', () => {
    // 対照実験：何も開いていないときは 3 キーが評価として処理される
    const rate = new KeyboardEvent('keydown', { key: '3', cancelable: true });
    expect(handleLibraryKey(rate)).toBe(true);
    expect(setRating).toHaveBeenCalledTimes(1);
    vi.mocked(setRating).mockClear();

    // 3a: エディタ opening（DOM 未マウント）で抑止
    useEditorStore.setState({ phase: 'opening', kind: 'image', item: makeItem(10, 'image') });
    const del = new KeyboardEvent('keydown', { key: 'Backspace', metaKey: true, cancelable: true });
    expect(handleLibraryKey(del)).toBe(false);
    expect(handleLibraryKey(rate)).toBe(false);
    expect(trashEntries).not.toHaveBeenCalled();
    expect(setRating).not.toHaveBeenCalled();

    // 3b: トリアージ open 待機中でも抑止
    useEditorStore.setState({ phase: 'closed', kind: null, item: null });
    useTriageStore.setState({ open: true });
    expect(handleLibraryKey(del)).toBe(false);
    useTriageStore.setState({ open: false });

    // 3c: フォルダボタンにフォーカス中に設定シートを開いた直後、replayKey(⌘⌫) は背後フォルダへ届かない
    const folderBtn = document.createElement('button');
    const folderKeySpy = vi.fn();
    folderBtn.addEventListener('keydown', folderKeySpy);
    document.body.appendChild(folderBtn);
    folderBtn.focus();

    useSettingsStore.getState().show();
    replayKey({ key: 'Backspace', code: 'Backspace', meta: true }, folderBtn);
    expect(folderKeySpy).not.toHaveBeenCalled();

    // 3d: LoadingModalFallback はフォーカスを奪い、Esc でキャンセル＋元ボタンへフォーカス復帰する
    const onCancel = vi.fn(() => useSettingsStore.getState().close());
    const { unmount } = render(
      <LoadingModalFallback dataAttr={{ 'data-sheet': '' }} onCancel={onCancel} />,
    );
    expect(document.activeElement).not.toBe(folderBtn);
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(folderBtn);
    unmount();
    folderBtn.remove();
  });

  it('4. 遅延 <Theater /> の <video> 未接続開始・接続前 seek 保持・detach/reattach 復帰がすべて動作する', async () => {
    const videoItem = makeItem(77, 'video');
    const makeFakeMedia = (): MediaPort & {
      fire: (ev: string) => void;
      playCalls: number;
      pauseCalls: number;
      readyState: number;
    } => {
      const listeners = new Map<string, Set<() => void>>();
      const m = {
        src: '',
        currentTime: 0,
        duration: 5,
        volume: 1,
        preload: '',
        paused: true,
        readyState: 0,
        playCalls: 0,
        pauseCalls: 0,
        play: vi.fn(() => {
          m.paused = false;
          m.playCalls += 1;
          return Promise.resolve();
        }),
        pause: vi.fn(() => {
          m.paused = true;
          m.pauseCalls += 1;
        }),
        load: vi.fn(),
        removeAttribute: vi.fn(),
        addEventListener: (ev: string, fn: () => void) => {
          if (!listeners.has(ev)) listeners.set(ev, new Set());
          listeners.get(ev)!.add(fn);
        },
        removeEventListener: (ev: string, fn: () => void) => {
          listeners.get(ev)?.delete(fn);
        },
        fire: (ev: string) => {
          for (const fn of listeners.get(ev) ?? []) fn();
        },
      };
      return m as unknown as MediaPort & {
        fire: (ev: string) => void;
        playCalls: number;
        pauseCalls: number;
        readyState: number;
      };
    };

    const controller = new PlaybackController({
      clock: { now: () => 0, setTimeout: () => 1, clearTimeout: () => undefined },
      createMedia: () => makeFakeMedia(),
      fetchItems: async () => [videoItem],
      report: async () => false,
      requestProxies: async () => undefined,
      playUrl: (hash) => `kura://localhost/play/${hash}`,
      preloadImage: () => undefined,
    });

    const queue: Queue = {
      seed: 's',
      itemIds: [77],
      unitIds: [null],
      indexInUnit: [0],
      unitLen: [1],
      groupIndex: [],
      groups: [],
      startMs: [0],
      endMs: [null],
      imageDurationMs: [null],
      startIndex: 0,
      startPositionMs: 0,
      totalMs: 5000,
      granularity: 'file',
      playlist: null,
    };

    controller.start(queue, 0, 0, 1);
    await new Promise((r) => setTimeout(r, 0));
    expect(controller.snapshot().phase).toBe('loading');

    // <video> 未接続中の seek(2500) が attachVideo 時に引き継がれる
    controller.seek(2500);

    const videoA = makeFakeMedia();
    controller.attachVideo(videoA);
    expect(videoA.src).toBe(`kura://localhost/play/${videoItem.hash}`);
    expect(videoA.currentTime).toBeCloseTo(2.5, 2);
    expect(videoA.playCalls).toBe(1);
    videoA.fire('loadeddata');
    expect(controller.snapshot().phase).toBe('playing');

    // detach → 別要素 videoB への reattach で旧要素停止・新要素へ再生引き継ぎ
    videoA.currentTime = 3.2;
    controller.attachVideo(null);
    expect(videoA.pauseCalls).toBe(1);

    const videoB = makeFakeMedia();
    controller.attachVideo(videoB);
    expect(videoB.src).toBe(`kura://localhost/play/${videoItem.hash}`);
    expect(videoB.currentTime).toBeCloseTo(3.2, 2);
    expect(videoB.playCalls).toBe(1);
    controller.close();
  });

  it('5. App の本番起動経路（startJobEvents）だけで、エディタ未オープン起動時でも保存失敗通知が届く', async () => {
    // テストから editorSave を直接 import せず、App モジュールの実配線経由で購読されていることを検証
    await import('../../app/App');
    expect(editorKindModule('image')).toBeNull();
    expect(editorKindModule('audio')).toBeNull();

    let jobCb: ((ev: JobProgress) => void) | null = null;
    vi.mocked(onJobProgress).mockImplementationOnce(async (cb) => {
      jobCb = cb;
      return () => undefined;
    });
    vi.mocked(listPendingSaves).mockResolvedValueOnce([
      {
        job: 501,
        itemId: 10,
        itemTitle: 'hero.png',
        mode: { type: 'overwrite' },
        state: 'running',
        progress: 0.4,
        message: null,
      },
    ]);
    vi.mocked(listJobs).mockResolvedValueOnce([
      {
        id: 501,
        kind: 'edit',
        state: 'failed',
        progress: 0.4,
        message: 'ディスク容量が不足しています',
        resultJson: null,
        errorCode: 'DiskFull',
        createdAt: 0,
        startedAt: 0,
        finishedAt: 1,
      },
    ]);

    const stop = startJobEvents();
    try {
      await useJobsStore.getState().readSaves();
      expect(jobCb).not.toBeNull();
      jobCb!({
        id: 501,
        sessionId: 1,
        kind: 'edit',
        state: 'failed',
        progress: 0.4,
        message: 'ディスク容量が不足しています',
        resultJson: null,
      });

      await waitFor(() => {
        expect(useNoticeStore.getState().message).toContain('hero.png');
      });
      expect(editorKindModule('image')).toBeNull();
      expect(editorKindModule('audio')).toBeNull();
    } finally {
      stop();
    }
  });

  it('6. Editor は adapterPending 中に Stage を先行マウントせず、error 時の自動再読込を行わず、ダイアログのフォーカスを奪わない', async () => {
    let controllerLive = false;
    const stageSubSnapshots: boolean[] = [];
    const StageProbe = () => {
      useEffect(() => {
        stageSubSnapshots.push(controllerLive);
      }, []);
      return <div data-testid="stage-probe" />;
    };

    const loaderSpy = vi.fn(async () => {
      const mod = fakeKindModule(
        'image',
        () => {
          controllerLive = true;
        },
        StageProbe,
      );
      // 実モジュールのトップレベル registerEditorKind と同じタイミングを再現
      registerEditorKind('image', mod);
      return mod;
    });
    _setKindLoaderForTest(loaderSpy);
    vi.mocked(openEdit).mockResolvedValueOnce(makeOpenedDto('sess-first'));

    render(<Editor />);
    await act(async () => {
      await openEditor(makeItem(40, 'image'));
    });

    // Stage がマウントされた瞬間には既に controllerLive === true（先行マウントによる購読漏れなし）
    expect(stageSubSnapshots).toEqual([true]);

    // 6b: ロード失敗（phase: 'error'）時に Editor が勝手に 2 回目の loadEditorKind を発火しない
    _resetEditorKindsForTest();
    void closeEditor({ restoreFocus: false });
    const failLoader = vi.fn(async () => {
      throw new Error('network error');
    });
    _setKindLoaderForTest(failLoader);
    await act(async () => {
      await openEditor(makeItem(41, 'image'));
    });
    expect(useEditorStore.getState().phase).toBe('error');
    expect(failLoader).toHaveBeenCalledTimes(1);

    // 6c: すでにダイアログが開いている場合は Editor の openId effect がフォーカスを奪わない
    const dlgBtn = document.createElement('button');
    const dlgWrap = document.createElement('div');
    dlgWrap.setAttribute('role', 'dialog');
    dlgWrap.appendChild(dlgBtn);
    document.body.appendChild(dlgWrap);
    dlgBtn.focus();

    act(() => {
      useEditorStore.setState({
        phase: 'waiting',
        openId: 999,
        kind: 'image',
        item: makeItem(42, 'image'),
        sheet: { kind: 'pendingSave' },
        adapterPending: false,
      });
    });
    expect(document.activeElement).toBe(dlgBtn);
    dlgWrap.remove();
  });

  it('7. LazySlot + createCachedLazy はチャンク読込失敗時も <main> を消さず再試行で復旧し、解決後は同期描画する', async () => {
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    const errSpy = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    let attempt = 0;
    const DemoLazy = createCachedLazy<Record<string, never>>(async () => {
      attempt += 1;
      if (attempt === 1) throw new Error('chunk-boom');
      return function DemoView() {
        return <p data-testid="demo-loaded">ok</p>;
      };
    });

    const onClose = vi.fn();
    render(
      <>
        <main data-testid="app-main">shell</main>
        <LazySlot
          fallback={<p data-testid="loading">loading</p>}
          onReset={DemoLazy.reset}
          onClose={onClose}
        >
          <DemoLazy.Component />
        </LazySlot>
      </>,
    );

    // 失敗しても <main> は残り、再試行ボタンが出る
    await waitFor(() => {
      expect(screen.getByRole('alertdialog')).toBeInTheDocument();
    });
    expect(screen.getByTestId('app-main')).toBeInTheDocument();

    // 再試行で 2 回目が成功して表示される
    fireEvent.click(screen.getByRole('button', { name: editor.retry }));
    await waitFor(() => {
      expect(screen.getByTestId('demo-loaded')).toBeInTheDocument();
    });
    expect(DemoLazy.isLoaded()).toBe(true);

    // 解決済みキャッシュはフォールバックを一切出さずに同期描画する
    const { queryByTestId } = render(
      <LazySlot fallback={<p data-testid="second-loading">loading</p>}>
        <DemoLazy.Component />
      </LazySlot>,
    );
    expect(queryByTestId('second-loading')).toBeNull();
    warnSpy.mockRestore();
    errSpy.mockRestore();
  });

  it('8. NearDupOverlay 未マウントでも openNearDup で Triage が即座に閉じ、phash 完了イベントも取りこぼさない', async () => {
    let jobCb: ((ev: JobProgress) => void) | null = null;
    vi.mocked(onJobProgress).mockImplementationOnce(async (cb) => {
      jobCb = cb;
      return () => undefined;
    });

    const stop = startJobEvents();
    try {
      // Triage を開いた状態で、NearDupOverlay を一度も描画せず openNearDup を呼ぶ
      useTriageStore.setState({ open: true });
      await useNearDupStore.getState().openNearDup();
      expect(useTriageStore.getState().open).toBe(false);
      expect(useNearDupStore.getState().open).toBe(true);

      // NearDupOverlay が未マウントのまま phash 完了イベントが届いても即座に再読込が走る
      const { getNearDupStatus } = await import('../../ipc/nearDup');
      const callsBefore = vi.mocked(getNearDupStatus).mock.calls.length;
      jobCb!({
        id: 700,
        sessionId: 1,
        kind: 'phash',
        state: 'done',
        progress: 1,
        message: null,
        resultJson: null,
      });
      await waitFor(() => {
        expect(vi.mocked(getNearDupStatus).mock.calls.length).toBeGreaterThan(callsBefore);
      });
    } finally {
      stop();
    }
  });
});
