import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { jaApp } from '../../i18n/ja/app';
import { jaLibrary } from '../../i18n/ja/library';
import { libraryCacheUsage } from '../../ipc/library';
import { useLibraryStore } from '../../stores/libraryStore';
import { useSettingsStore } from '../../stores/settingsStore';
import { DEFAULT_CANVAS_BG, useThemeStore } from '../../stores/themeStore';
import { useViewStore } from '../../stores/viewStore';
import { updatePlayerPrefs } from '../player/playerActions';
import { DEFAULT_PREFS, usePlayerStore } from '../player/playerStore';
import { SettingsSheet } from './SettingsSheet';

vi.mock('../player/playerActions', () => ({ updatePlayerPrefs: vi.fn() }));
vi.mock('../downloads/ToolsPanel', () => ({ ToolsPanel: () => <div>外部ツールの欄</div> }));
vi.mock('../../ipc/mlModels', () => ({
  listMlModels: vi.fn(async () => ({
    vision: {
      available: true,
      displayName: 'Apple Vision（被写体・人物選択）',
      summary: 'OS 標準フレームワークを使用（追加ダウンロード不要・0 MB）',
    },
    models: [],
    totalInstalledBytes: 0,
    modelsDir: '/Users/me/Library/Application Support/dev.kura.Kura/models',
    modelsDirExists: false,
  })),
  downloadMlModel: vi.fn(async () => 1),
  cancelMlModel: vi.fn(async () => true),
  importLocalMlModel: vi.fn(),
  deleteMlModel: vi.fn(async () => null),
  onMlModelProgress: vi.fn(async () => () => undefined),
}));
vi.mock('../../ipc/downloads', () => ({
  downloadArchives: vi.fn(async () => [{ tool: 'ytDlp', entries: 12, sizeBytes: 300 }]),
  clearDownloadArchive: vi.fn(async () => null),
  toolCommand: () => 'yt-dlp',
}));
vi.mock('../../ipc/library', () => ({
  listBackups: vi.fn(async () => []),
  backupNow: vi.fn(),
  checkLibrary: vi.fn(),
  libraryUsage: vi.fn(async () => ({
    libraryBytes: 1_200_000,
    volumeTotalBytes: 8_000_000,
    volumeAvailableBytes: 3_000_000,
  })),
  revealPath: vi.fn(),
  libraryInfo: vi.fn(async () => ({ integrity: null })),
  libraryCacheUsage: vi.fn(async () => ({
    thumbsBytes: 2_500_000,
    thumbsFiles: 1_234,
    peaksBytes: 34_000,
    peaksFiles: 3,
    animBytes: 0,
    animFiles: 0,
  })),
}));
vi.mock('@tauri-apps/api/path', () => ({ homeDir: async () => '/Users/me' }));

const t = jaApp.settings;

describe('SettingsSheet', () => {
  beforeEach(() => {
    localStorage.clear();
    delete document.documentElement.dataset.theme;
    delete document.documentElement.dataset.canvasBg;
    useSettingsStore.setState({ open: true, tab: 'general' });
    useViewStore.setState({ collapseUnits: false });
    useThemeStore.setState({
      preference: 'dark',
      resolved: 'dark',
      canvasBg: DEFAULT_CANVAS_BG,
      themeRevision: 0,
    });
  });

  it('閉じているときは何も出さない', () => {
    useSettingsStore.setState({ open: false });
    const { container } = render(<SettingsSheet />);
    expect(container).toBeEmptyDOMElement();
  });

  it('一般：画像の表示時間を変え、まとめて表示を切り替える', () => {
    render(<SettingsSheet />);
    expect(screen.getByRole('heading', { name: t.title })).toBeInTheDocument();
    const select = screen.getByLabelText(t.imageDuration) as HTMLSelectElement;
    const values = Array.from(select.options).map((o) => Number(o.value));
    expect(values).toEqual([2, 3, 5, 8, 10, 15, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120]);
    fireEvent.change(select, { target: { value: '10' } });
    expect(updatePlayerPrefs).toHaveBeenCalledWith({ imageDurationMs: 10_000 });
    fireEvent.change(select, { target: { value: '120' } });
    expect(updatePlayerPrefs).toHaveBeenCalledWith({ imageDurationMs: 120_000 });
    fireEvent.click(screen.getByRole('switch', { name: jaLibrary.library.collapseUnits }));
    expect(useViewStore.getState().collapseUnits).toBe(true);
  });

  it('一般：選んだ短い音声をすぐ鳴らす（既定でオン。切ると sfxAudition を保存する。M11）', () => {
    usePlayerStore.setState({ prefs: DEFAULT_PREFS });
    render(<SettingsSheet />);
    const sfx = screen.getByRole('switch', { name: jaLibrary.asset.sfx });
    expect(sfx).toBeChecked();
    expect(screen.getByText(jaLibrary.asset.sfxHint)).toBeInTheDocument();
    fireEvent.click(sfx);
    expect(updatePlayerPrefs).toHaveBeenCalledWith({ sfxAudition: false });
  });

  it('一般：外観セクションでテーマ（システム／ダーク／ライト）と 7 種キャンバス背景を切り替えられる（M28-2）', () => {
    render(<SettingsSheet />);
    const ap = jaApp.appearance;
    expect(screen.getByRole('heading', { name: ap.section })).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: ap.themes.light }));
    expect(useThemeStore.getState().preference).toBe('light');
    expect(useThemeStore.getState().resolved).toBe('light');
    expect(document.documentElement.dataset.theme).toBe('light');

    fireEvent.click(screen.getByRole('button', { name: ap.themes.dark }));
    expect(useThemeStore.getState().preference).toBe('dark');
    expect(document.documentElement.dataset.theme).toBe('dark');

    fireEvent.click(screen.getByRole('radio', { name: ap.canvasBgOptions.white }));
    expect(useThemeStore.getState().canvasBg).toBe('white');
    expect(document.documentElement.dataset.canvasBg).toBe('white');
  });

  it('ダウンロード：外部ツールの欄と、取得済みの記録の件数', async () => {
    render(<SettingsSheet />);
    fireEvent.click(screen.getByRole('button', { name: t.tabs.downloads }));
    expect(screen.getByText('外部ツールの欄')).toBeInTheDocument();
    expect(await screen.findByText(t.archiveEntries('12'))).toBeInTheDocument();
  });

  it('AIモデル：タブ切替でプライバシー案内と Apple Vision 行を表示する（M32b-1）', async () => {
    render(<SettingsSheet />);
    fireEvent.click(screen.getByRole('button', { name: t.tabs.models }));
    expect(screen.getByRole('note', { name: t.models.privacyTitle })).toBeInTheDocument();
    expect(await screen.findByText('Apple Vision（被写体・人物選択）')).toBeInTheDocument();
  });

  it('ライブラリ：容量に、サムネイル・波形・アニメのキャッシュを別の行で出す（数えている間はそう出す）', async () => {
    useLibraryStore.setState({
      info: {
        name: 'Kura',
        path: '/Users/me/Kura.kuralib',
        itemCount: 3,
        integrity: null,
        sessionId: 1,
      },
    });
    useSettingsStore.setState({ open: true, tab: 'library' });
    let finish: () => void = () => undefined;
    vi.mocked(libraryCacheUsage).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = () =>
            resolve({
              thumbsBytes: 2_500_000,
              thumbsFiles: 1_234,
              peaksBytes: 34_000,
              peaksFiles: 3,
              animBytes: 0,
              animFiles: 0,
            });
        }),
    );
    render(<SettingsSheet />);
    const m = jaLibrary.mediaView;
    const row = (label: string) => screen.getByText(label).nextElementSibling?.textContent;
    expect(row(m.cacheThumbs)).toBe(m.cacheCounting);
    expect(row(m.cachePeaks)).toBe(m.cacheCounting);
    finish();
    expect(await screen.findByText(m.cacheValue('2.5 MB', '1,234'))).toBeInTheDocument();
    expect(row(m.cachePeaks)).toBe(m.cacheValue('34.0 KB', '3'));
    expect(row(m.cacheAnim)).toBe(m.cacheValue('0 B', '0'));
    // ライブラリのファイルの行は別
    expect(row(t.libraryBytes)).not.toBe(row(m.cacheThumbs));
  });

  it('キャッシュを数えられなければ —', async () => {
    useLibraryStore.setState({
      info: {
        name: 'Kura',
        path: '/Users/me/Kura.kuralib',
        itemCount: 3,
        integrity: null,
        sessionId: 1,
      },
    });
    useSettingsStore.setState({ open: true, tab: 'library' });
    vi.mocked(libraryCacheUsage).mockRejectedValueOnce(new Error('読めません'));
    render(<SettingsSheet />);
    const label = screen.getByText(jaLibrary.mediaView.cacheAnim);
    await vi.waitFor(() => expect(label.nextElementSibling?.textContent).toBe('—'));
  });

  it('完了で閉じる', () => {
    render(<SettingsSheet />);
    fireEvent.click(screen.getByRole('button', { name: t.done }));
    expect(useSettingsStore.getState().open).toBe(false);
  });
});
