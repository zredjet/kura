import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../i18n/ja';
import {
  importStarterRecipe,
  listRecipes,
  listStarterRecipes,
  type RecipeSummaryDto,
  type StarterRecipeMetaDto,
} from '../../ipc/recipes';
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
  },
  {
    id: 'lossless-webp',
    name: '可逆 WebP 変換',
    description: '画素を劣化させずに可逆 WebP（VP8L）形式で書き出します。',
    mediaKind: 'image',
    opsSummary: '出力形式：WebP（可逆 VP8L）',
    note: '静止画・8bit・16,384 px 以下が対象です。',
  },
  {
    id: 'web-srgb-resize',
    name: 'sRGB Web リサイズ（長辺 1920px）',
    description: 'Display P3 などの広色域画像を標準 sRGB 色空間へ変換します。',
    mediaKind: 'image',
    opsSummary: '色空間変換（sRGB） → リサイズ（幅 1920px・Lanczos3）',
    note: '幅 1920px 基準（高さ自動）で縦横比を維持してリサイズします。',
  },
  {
    id: 'sprite-trim-grid',
    name: 'スプライト余白トリム＋グリッド設定',
    description: '素材のグリッド設定を読み込み、余白トリムに合わせて原点を補正します。',
    mediaKind: 'image',
    opsSummary: 'グリッド設定（素材設定） → 余白トリム',
    note: '適用対象アイテムに「グリッド」設定が必要です。',
  },
  {
    id: 'photo-auto-adjust',
    name: '写真の自動補正（自動レベル＋自動 WB）',
    description: '黒点・白点とホワイトバランスを自動で補正します。',
    mediaKind: 'image',
    opsSummary: '自動レベル → 自動ホワイトバランス',
    note: '1 枚の静止画が対象です。',
  },
  {
    id: 'audio-lufs14-ogg',
    name: 'LUFS 正規化（−14 LUFS）＋リミッター＋Ogg 出力',
    description: '積分ラウドネスを −14 LUFS へ正規化し、Ogg Vorbis で書き出します。',
    mediaKind: 'audio',
    opsSummary: 'ラウドネス正規化（−14 LUFS） → リミッター（−1 dBTP） → Ogg 出力',
    note: '約 400 ms 未満の短い効果音や無音音声は警告付きでそのまま通過します。',
  },
  {
    id: 'sfx-fade-inout',
    name: '効果音フェードイン／アウト',
    description: '効果音の冒頭と末尾に等パワー曲線のフェードを掛けます。',
    mediaKind: 'audio',
    opsSummary: 'フェード（IN 10 ms / OUT 30 ms・等パワー）',
    note: '長さ 30 ms 未満の極短音声には適用できません。',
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
    createdAt: 1,
    updatedAt: 1,
  };
}

const t = ja.recipes.starters;

describe('StarterRecipesView とサイドバー導線', () => {
  beforeEach(() => {
    vi.clearAllMocks();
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

  it('マイレシピ 0 件でもサイドバーからスターター集を開け、全 7 件と注意書き・メディア絞り込みを表示する', async () => {
    render(<RecipeList />);
    const row = screen.getByRole('button', { name: ja.sidebar.starterRecipes });
    expect(row).toBeInTheDocument();
    fireEvent.click(row);
    expect(useViewStore.getState().starterRecipes).toBe(true);

    render(<StarterRecipesView />);
    await waitFor(() => {
      expect(screen.getByText('可逆 WebP 変換')).toBeInTheDocument();
    });

    // 空オンボーディング案内と全 7 件
    expect(screen.getByText(t.emptyHint)).toBeInTheDocument();
    expect(screen.getByText(t.count('7'))).toBeInTheDocument();
    for (const starter of STARTERS) {
      expect(screen.getByText(starter.name)).toBeInTheDocument();
      expect(screen.getByText(starter.opsSummary)).toBeInTheDocument();
      if (starter.note) {
        expect(screen.getByText(starter.note)).toBeInTheDocument();
      }
    }

    // 絞り込み（画像 5 件・音声 2 件・すべて 7 件）
    const filterGroup = screen.getByRole('group', { name: t.filterLabel });
    fireEvent.click(within(filterGroup).getByRole('button', { name: t.filterAudio }));
    expect(screen.queryByText('可逆 WebP 変換')).toBeNull();
    expect(screen.getByText('LUFS 正規化（−14 LUFS）＋リミッター＋Ogg 出力')).toBeInTheDocument();
    expect(screen.getByText('効果音フェードイン／アウト')).toBeInTheDocument();

    fireEvent.click(within(filterGroup).getByRole('button', { name: t.filterImage }));
    expect(screen.getByText('可逆 WebP 変換')).toBeInTheDocument();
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

    // 1 回目の取り込み
    fireEvent.click(addBtn);
    await waitFor(() => {
      expect(importStarterRecipe).toHaveBeenCalledWith('lossless-webp');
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
});
