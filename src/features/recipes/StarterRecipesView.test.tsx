import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { jaLibrary } from '../../i18n/ja/library';
import { recipes } from '../../i18n/ja/workflows/recipes';
import type { LibraryInfoDto } from '../../ipc/library';
import {
  importStarterRecipe,
  listRecipes,
  listStarterRecipes,
  type RecipeSummaryDto,
  type StarterRecipeMetaDto,
} from '../../ipc/recipes';
import { useLibraryStore } from '../../stores/libraryStore';
import { useNoticeStore } from '../../stores/noticeStore';
import { useViewStore } from '../../stores/viewStore';
import { RecipeList } from '../sidebar/RecipeList';
import { useRecipeStore } from './recipeStore';
import { StarterRecipesView } from './StarterRecipesView';

vi.mock('../../ipc/recipes', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/recipes')>()),
  listStarterRecipes: vi.fn(),
  importStarterRecipe: vi.fn(),
  listRecipes: vi.fn(),
}));

const STARTERS: StarterRecipeMetaDto[] = [
  {
    id: 'pixel-art-trim-4x',
    name: '透明余白トリム＋ドット絵 4 倍拡大',
    description:
      '周囲の透明な余白を自動で切り落とし、最近傍補間（Nearest）で縦横 4 倍にくっきり拡大します。',
    mediaKind: 'image',
    opsSummary: '余白トリム → リサイズ 4×（最近傍）',
    note: '静止画およびアニメーション（全コマ共通の余白統合）に対応。',
    mlInputs: [],
    preSteps: [],
  },
  {
    id: 'lossless-webp',
    name: '可逆 WebP 変換',
    description: '画素を劣化させずに可逆 WebP（VP8L）形式で書き出します。',
    mediaKind: 'image',
    opsSummary: '出力形式：WebP（可逆 VP8L）',
    note: '静止画・8bit・16,384 px 以下が対象です。',
    mlInputs: [],
    preSteps: [],
  },
  {
    id: 'web-srgb-resize',
    name: 'sRGB Web リサイズ（幅 1920px）',
    description:
      'Display P3 などの広色域画像を標準 sRGB 色空間へ変換し、アスペクト比を維持したまま幅 1920px 固定（Lanczos3）でリサイズします。',
    mediaKind: 'image',
    opsSummary: '色空間変換（sRGB） → リサイズ（幅 1920px・Lanczos3）',
    note: '幅 1920px 固定（高さ自動・アスペクト比維持）でリサイズします。幅 1920px 未満の小さい画像も幅 1920px へ拡大されます。',
    mlInputs: [],
    preSteps: [],
  },
  {
    id: 'sprite-grid-16',
    name: 'スプライトシート格子設定（16×16）',
    description:
      '素材のグリッド設定を読み込んでスプライトシートへ埋め込みます（見本編集時の既定は 16×16 px）。',
    mediaKind: 'image',
    opsSummary: 'グリッド設定（素材設定・既定 16×16）',
    note: '一括適用時は対象アイテムの「グリッド」設定が必要です（未設定のアイテムはエラー）。',
    mlInputs: [],
    preSteps: [],
  },
  {
    id: 'photo-auto-adjust',
    name: '写真の自動補正（自動レベル＋自動 WB）',
    description: '黒点・白点とホワイトバランスを自動で補正します。',
    mediaKind: 'image',
    opsSummary: '自動レベル → 自動ホワイトバランス',
    note: '1 枚の静止画が対象です。',
    mlInputs: [],
    preSteps: [],
  },
  {
    id: 'audio-lufs14-ogg',
    name: 'LUFS 正規化（−14 LUFS）＋リミッター＋Ogg 出力',
    description: '積分ラウドネスを −14 LUFS へ正規化し、Ogg Vorbis で書き出します。',
    mediaKind: 'audio',
    opsSummary: 'ラウドネス正規化（−14 LUFS） → リミッター（−1 dBTP） → Ogg 出力',
    note: '約 400 ms 未満の短い効果音や無音音声は警告付きでそのまま通過します。',
    mlInputs: [],
    preSteps: [],
  },
  {
    id: 'sfx-fade-inout',
    name: '効果音フェードイン／アウト',
    description: '効果音の冒頭と末尾に等パワー曲線のフェードを掛けます。',
    mediaKind: 'audio',
    opsSummary: 'フェード（IN 10 ms / OUT 30 ms・等パワー）',
    note: '長さ 30 ms 未満の極短音声には適用できません。',
    mlInputs: [],
    preSteps: [],
  },
  {
    id: 'subject-cutout-trim-png',
    name: '被写体切り抜き＋透明余白トリム（PNG）',
    description: 'Apple Vision で被写体を切り抜き、透明余白を切り落として PNG で書き出します。',
    mediaKind: 'image',
    opsSummary: 'ML: 被写体切り抜き（Vision） → 余白トリム → PNG 出力',
    note: '実行時に各静止画へ ML 推論を行います。',
    mlInputs: [
      {
        slot: 'subject_mask',
        generator: 'vision.foreground/1',
        paramsJson: {},
        decode: {},
      },
    ],
    preSteps: [],
  },
  {
    id: 'hq-cutout-trim-png',
    name: '高品質切り抜き＋透明余白トリム（BiRefNet・PNG）',
    description:
      'Core ML BiRefNet-lite で髪や輪郭まで高精度に切り抜き、透明余白を切り落として PNG で書き出します。',
    mediaKind: 'image',
    opsSummary: 'ML: 高品質切り抜き（BiRefNet） → 余白トリム → PNG 出力',
    note: '設定 › AIモデル から BiRefNet-lite の導入が必要です。',
    mlInputs: [
      {
        slot: 'subject_mask',
        generator: 'coreml.birefnet/1',
        paramsJson: {},
        decode: {},
      },
    ],
    preSteps: [],
  },
  {
    id: 'audio-trim-lufs14-ogg',
    name: '無音トリム＋ラウドネス正規化＋Ogg 書き出し',
    description:
      '前後無音を自動トリムして −14 LUFS 正規化＋−1 dBTP リミッターで Ogg Vorbis 出力します。',
    mediaKind: 'audio',
    opsSummary: '事前解析: 無音自動トリム → ラウドネス正規化 → リミッター → Ogg 出力',
    note: '全体が無音の音声はスキップされます。',
    mlInputs: [],
    preSteps: [
      {
        type: 'audioTrimSilence',
        thresholdDb: -60,
        minSilenceMs: 100,
        padMs: 10,
      },
    ],
  },
];

function makeSummary(id: number, name: string): RecipeSummaryDto {
  return {
    id,
    name,
    description: '',
    kind: 'each',
    nodes: 1,
    ops: ['image.trim_alpha'],
    bindings: 0,
    mlInputs: [],
    preSteps: [],
    createdAt: 1,
    updatedAt: 1,
  };
}

function makeLibraryInfo(sessionId: number): LibraryInfoDto {
  return {
    path: `/tmp/lib-${sessionId}.kuralib`,
    name: `Library ${sessionId}`,
    sessionId,
    itemCount: 0,
    totalBytes: 0,
    engineAvailable: true,
    upgraded: false,
  } as unknown as LibraryInfoDto;
}

const t = recipes.starters;

describe('StarterRecipesView とサイドバー導線', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useLibraryStore.setState({
      status: 'open',
      info: makeLibraryInfo(42),
      sessionSeq: 1,
    });
    useRecipeStore.setState({ list: [], renaming: null });
    useViewStore.setState({ recipe: null, starterRecipes: false });
    useNoticeStore.setState({ message: null });
    vi.mocked(listStarterRecipes).mockResolvedValue(STARTERS);
  });

  afterEach(() => {
    useRecipeStore.setState({ list: [], renaming: null });
    useViewStore.setState({ recipe: null, starterRecipes: false });
    useNoticeStore.setState({ message: null });
  });

  it('マイレシピ 0 件でもサイドバーからスターター集を開け、全 9 件（schema 2 の 2 件含む）とバッジ・注意書き・メディア絞り込みを表示する', async () => {
    render(<RecipeList />);
    const row = screen.getByRole('button', { name: jaLibrary.sidebar.starterRecipes });
    expect(row).toBeInTheDocument();
    fireEvent.click(row);
    expect(useViewStore.getState().starterRecipes).toBe(true);

    render(<StarterRecipesView />);
    await waitFor(() => {
      expect(screen.getByText('可逆 WebP 変換')).toBeInTheDocument();
    });

    // 空オンボーディング案内と全 10 件
    expect(screen.getByText(t.emptyHint)).toBeInTheDocument();
    expect(screen.getByText(t.count('10'))).toBeInTheDocument();
    for (const starter of STARTERS) {
      expect(screen.getByText(starter.name)).toBeInTheDocument();
      expect(screen.getByText(starter.opsSummary)).toBeInTheDocument();
      if (starter.note) {
        expect(screen.getByText(starter.note)).toBeInTheDocument();
      }
    }
    expect(screen.getByText(recipes.mlBadge('vision.foreground/1'))).toBeInTheDocument();
    expect(screen.getByText(recipes.mlBadge('coreml.birefnet/1'))).toBeInTheDocument();
    expect(screen.getByText(recipes.preStepSilenceBadge)).toBeInTheDocument();

    // 絞り込み（画像 7 件・音声 3 件・すべて 10 件）
    const filterGroup = screen.getByRole('group', { name: t.filterLabel });
    fireEvent.click(within(filterGroup).getByRole('button', { name: t.filterAudio }));
    expect(screen.queryByText('可逆 WebP 変換')).toBeNull();
    expect(screen.getByText('LUFS 正規化（−14 LUFS）＋リミッター＋Ogg 出力')).toBeInTheDocument();
    expect(screen.getByText('効果音フェードイン／アウト')).toBeInTheDocument();
    expect(screen.getByText('無音トリム＋ラウドネス正規化＋Ogg 書き出し')).toBeInTheDocument();

    fireEvent.click(within(filterGroup).getByRole('button', { name: t.filterImage }));
    expect(screen.getByText('可逆 WebP 変換')).toBeInTheDocument();
    expect(screen.getByText('被写体切り抜き＋透明余白トリム（PNG）')).toBeInTheDocument();
    expect(screen.queryByText('効果音フェードイン／アウト')).toBeNull();
  });

  it('1 クリック追加で IPC 呼び出し・マイレシピ再読込・トースト通知を行い、再インポートの重複名も自然に処理する', async () => {
    const first = makeSummary(10, '可逆 WebP 変換');
    const second = makeSummary(11, '可逆 WebP 変換 (2)');
    vi.mocked(importStarterRecipe).mockResolvedValueOnce(first).mockResolvedValueOnce(second);
    vi.mocked(listRecipes).mockResolvedValueOnce([first]).mockResolvedValueOnce([first, second]);

    render(<StarterRecipesView />);
    const cardTitle = await screen.findByText('可逆 WebP 変換');
    const card = cardTitle.closest('li');
    if (!card) throw new Error('card not found');
    const addBtn = within(card).getByRole('button', { name: t.add });

    // 1 回目の取り込み（現在の sessionId = 42 を渡す）
    fireEvent.click(addBtn);
    await waitFor(() => {
      expect(importStarterRecipe).toHaveBeenCalledWith('lossless-webp', 42);
      expect(useRecipeStore.getState().list).toHaveLength(1);
    });
    expect(useNoticeStore.getState().message).toBe(t.added('可逆 WebP 変換'));
    // マイレシピが 1 件以上になったので空案内は消える
    expect(screen.queryByText(t.emptyHint)).toBeNull();

    // 2 回目の取り込み（重複名 suffix (2) でもエラーにならず追加）
    fireEvent.click(addBtn);
    await waitFor(() => {
      expect(useRecipeStore.getState().list).toHaveLength(2);
    });
    expect(useNoticeStore.getState().message).toBe(t.added('可逆 WebP 変換 (2)'));
    expect(useRecipeStore.getState().list[1]?.name).toBe('可逆 WebP 変換 (2)');
  });

  it('同期 ref ロックにより連打しても 1 回しか IPC を送らない', async () => {
    let resolveImport!: (v: RecipeSummaryDto) => void;
    vi.mocked(importStarterRecipe).mockReturnValueOnce(
      new Promise<RecipeSummaryDto>((resolve) => {
        resolveImport = resolve;
      }),
    );
    const added = makeSummary(20, '可逆 WebP 変換');
    vi.mocked(listRecipes).mockResolvedValueOnce([added]);

    render(<StarterRecipesView />);
    const cardTitle = await screen.findByText('可逆 WebP 変換');
    const card = cardTitle.closest('li');
    if (!card) throw new Error('card not found');
    const addBtn = within(card).getByRole('button', { name: t.add });

    // React の再描画を挟まず同期的に連続クリックしても 1 回のみ呼ばれる
    fireEvent.click(addBtn);
    fireEvent.click(addBtn);
    fireEvent.click(addBtn);
    expect(importStarterRecipe).toHaveBeenCalledTimes(1);

    await act(async () => {
      resolveImport(added);
    });
    await waitFor(() => {
      expect(useRecipeStore.getState().list).toHaveLength(1);
    });
  });

  it('ライブラリ切替後・アンマウント後の遅延解決では refreshRecipes も通知も行わない', async () => {
    // 1. ライブラリ切替
    let resolveSwitch!: (v: RecipeSummaryDto) => void;
    vi.mocked(importStarterRecipe).mockReturnValueOnce(
      new Promise<RecipeSummaryDto>((resolve) => {
        resolveSwitch = resolve;
      }),
    );
    const { unmount } = render(<StarterRecipesView />);
    const cardTitle = await screen.findByText('可逆 WebP 変換');
    const card = cardTitle.closest('li')!;
    fireEvent.click(within(card).getByRole('button', { name: t.add }));
    expect(importStarterRecipe).toHaveBeenCalledWith('lossless-webp', 42);

    // 応答前にライブラリ B へ切替
    act(() => {
      useLibraryStore.setState({
        status: 'open',
        info: makeLibraryInfo(99),
        sessionSeq: 2,
      });
    });

    await act(async () => {
      resolveSwitch(makeSummary(30, '可逆 WebP 変換'));
      await Promise.resolve();
    });
    expect(listRecipes).not.toHaveBeenCalled();
    expect(useNoticeStore.getState().message).toBeNull();

    // 2. アンマウント後の遅延解決
    let resolveUnmount!: (v: RecipeSummaryDto) => void;
    vi.mocked(importStarterRecipe).mockReturnValueOnce(
      new Promise<RecipeSummaryDto>((resolve) => {
        resolveUnmount = resolve;
      }),
    );
    fireEvent.click(within(card).getByRole('button', { name: t.add }));
    expect(importStarterRecipe).toHaveBeenLastCalledWith('lossless-webp', 99);
    unmount();

    await act(async () => {
      resolveUnmount(makeSummary(31, '可逆 WebP 変換'));
      await Promise.resolve();
    });
    expect(listRecipes).not.toHaveBeenCalled();
    expect(useNoticeStore.getState().message).toBeNull();
  });

  it('スターター一覧の読込失敗時にエラーと再試行ボタンを出し、再試行で読み込める', async () => {
    vi.mocked(listStarterRecipes)
      .mockRejectedValueOnce(new Error('load failed'))
      .mockResolvedValueOnce(STARTERS);

    render(<StarterRecipesView />);
    const alert = await screen.findByRole('alert');
    expect(within(alert).getByText(t.loadFailed)).toBeInTheDocument();

    fireEvent.click(within(alert).getByRole('button', { name: t.retry }));
    await waitFor(() => {
      expect(screen.getByText('可逆 WebP 変換')).toBeInTheDocument();
    });
    expect(screen.queryByRole('alert')).toBeNull();
    expect(listStarterRecipes).toHaveBeenCalledTimes(2);
  });
});
