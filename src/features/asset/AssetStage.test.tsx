import { act, fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { jaLibrary } from '../../i18n/ja/library';
import { type AnimDto, setAssetSettings } from '../../ipc/asset';
import { fileUrl } from '../../ipc/media';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { bumpRevision } from '../../stores/revisionStore';
import { useViewStore } from '../../stores/viewStore';
import { usePngSequenceStore } from '../export/pngSequenceStore';
import { handleLibraryKey } from '../library/useLibraryKeys';
import type { AnimClock } from './AnimPlayer';
import {
  AnimStage,
  type FontLoader,
  FontSpecimen,
  QuickLookAnim,
  specimenFamily,
  useAssetStage,
  useFontFace,
} from './AssetStage';
import { imageAsset } from './testAssets';
import type { AssetData } from './useAssetData';

vi.mock('../player/playerActions', () => ({ playerController: vi.fn() }));
vi.mock('../../ipc/asset', () => ({
  setAssetSettings: vi.fn(async () => 1),
}));
vi.mock('../../stores/revisionStore', () => ({
  bumpRevision: vi.fn(),
}));
vi.mock('../../stores/noticeStore', () => ({
  notify: vi.fn(),
}));

function loader(ok = true) {
  const release = vi.fn();
  const load = vi.fn(async () => {
    if (!ok) throw new Error('読めない');
    return { release };
  });
  return { loader: { load } as FontLoader, load, release };
}

const FONT = imageAsset({
  kind: 'font',
  ext: 'ttf',
  analysisState: 'not_needed',
  facts: null,
  font: {
    family: 'Kura Sans',
    style: 'Regular',
    fullName: null,
    postscriptName: null,
    glyphs: 10,
    faces: 1,
    variable: false,
    format: 'ttf',
  },
});

describe('インスペクタのプレビューを置き換えるもの', () => {
  it('ライブラリのフォントを kura:// の file から FontFace で読み、見本を出す。離れたら登録を外す', async () => {
    const f = loader();
    const { result, unmount } = renderHook(() => useFontFace(FONT.hash, f.loader));
    await waitFor(() => expect(result.current).toBe(specimenFamily(FONT.hash)));
    expect(f.load).toHaveBeenCalledWith(specimenFamily(FONT.hash), fileUrl(FONT.hash));
    unmount();
    expect(f.release).toHaveBeenCalled();
  });

  it('フォントの見本は「永あAa」と「いろはにほへと ABCabc 0123」を、その書体で', async () => {
    const f = loader();
    const data: AssetData = { asset: FONT, anim: { status: 'none' }, reload: vi.fn() };
    const { result } = renderHook(() => useAssetStage(data, f.loader));
    await waitFor(() => expect(result.current).not.toBeNull());
    render(<>{result.current as ReactNode}</>);
    const specimen = screen.getByRole('img', { name: jaLibrary.asset.specimenLabel('Kura Sans') });
    expect(specimen).toHaveStyle({ fontFamily: `"${specimenFamily(FONT.hash)}"` });
    expect(screen.getByText(jaLibrary.asset.specimenLarge)).toBeInTheDocument();
    expect(screen.getByText(jaLibrary.asset.specimenSmall)).toBeInTheDocument();
  });

  it('クイックルックの見本（centered）は枠の中で縦横とも中央に寄せる。インスペクタの見本は左寄せのまま', () => {
    // 画面の確認：クイックルックの min(720px, 80vw) × min(360px, 60vh) の枠の中で左寄せに出て、広い画面では左に寄っていた
    render(
      <>
        <FontSpecimen family="a" name="中央" centered />
        <FontSpecimen family="b" name="左" />
      </>,
    );
    const centered = screen.getByRole('img', { name: jaLibrary.asset.specimenLabel('中央') });
    expect(centered).toHaveStyle({
      justifyContent: 'center',
      alignItems: 'center',
      textAlign: 'center',
    });
    const inspector = screen.getByRole('img', { name: jaLibrary.asset.specimenLabel('左') });
    expect(inspector).toHaveStyle({ justifyContent: 'center' });
    expect(inspector).not.toHaveStyle({ alignItems: 'center' });
    expect(inspector).not.toHaveStyle({ textAlign: 'center' });
  });

  it('フォントを読めなければ置き換えない（サムネイルのまま）。アニメでない画像も置き換えない', async () => {
    const f = loader(false);
    const data: AssetData = { asset: FONT, anim: { status: 'none' }, reload: vi.fn() };
    const { result } = renderHook(() => useAssetStage(data, f.loader));
    await waitFor(() => expect(f.load).toHaveBeenCalled());
    expect(result.current).toBeNull();
    const still: AssetData = { asset: imageAsset(), anim: { status: 'tooLarge' }, reload: vi.fn() };
    expect(renderHook(() => useAssetStage(still, f.loader)).result.current).toBeNull();
  });

  describe('M29-2: anim_tag 永続化同期と連番 PNG ダイアログ起動', () => {
    const TAG_ANIM: AnimDto = {
      hash: 'ab'.repeat(32),
      version: 1,
      rev: 0,
      canvasW: 16,
      canvasH: 16,
      cols: 4,
      frameCount: 4,
      durations: [100, 100, 100, 100],
      tags: [{ name: 'walk', from: 0, to: 3, direction: 'forward', repeat: 0 }],
    };

    beforeEach(() => {
      vi.clearAllMocks();
      usePngSequenceStore.setState({ itemId: null, initialTag: null });
      useLibraryStore.setState({
        status: 'open',
        sessionSeq: 5,
        info: {
          sessionId: 42,
          path: '/tmp/L.kuralib',
          name: 'L',
          itemCount: 1,
          integrity: null,
        },
      });
    });

    it('AnimStage / QuickLookAnim でタグを選ぶと sessionId 付きで anim_tag を永続化し bumpRevision で同期する', async () => {
      const load = vi.fn(async () => ({}) as CanvasImageSource);
      const draw = vi.fn();
      const { unmount } = render(
        <QuickLookAnim
          asset={imageAsset({ itemId: 7 })}
          anim={TAG_ANIM}
          canExport
          load={load}
          draw={draw}
          reducedMotion
        />,
      );
      const select = screen.getByRole('combobox', { name: jaLibrary.asset.tag });
      fireEvent.change(select, { target: { value: 'walk' } });
      expect(setAssetSettings).toHaveBeenCalledWith([7], { animTag: 'walk' }, 42);
      await waitFor(() => expect(bumpRevision).toHaveBeenCalledTimes(1));

      // 連番 PNG ボタンから現在のタグ付きでダイアログを開く
      fireEvent.click(screen.getByRole('button', { name: jaLibrary.asset.exportSequence }));
      expect(usePngSequenceStore.getState()).toEqual({
        itemId: 7,
        initialTag: 'walk',
        openedSessionSeq: 5,
      });
      unmount();

      // AnimStage で「すべてのコマ」に戻すと空文字を送信してクリアする
      render(
        <AnimStage
          asset={imageAsset({ itemId: 7, settings: { ...imageAsset().settings, animTag: 'walk' } })}
          anim={TAG_ANIM}
        />,
      );
      fireEvent.change(screen.getByRole('combobox', { name: jaLibrary.asset.tag }), {
        target: { value: '' },
      });
      expect(setAssetSettings).toHaveBeenLastCalledWith([7], { animTag: '' }, 42);
    });

    it('QuickLookAnim（registerQuickLookKeys）はクイックルック中のグローバル , / . で一時停止してアクティブタグ内をコマ送りする', async () => {
      let now = 1000;
      const cbs = new Map<number, () => void>();
      let nextId = 1;
      const clock: AnimClock = {
        now: () => now,
        request: (cb) => {
          const id = nextId++;
          cbs.set(id, cb);
          return id;
        },
        cancel: (id) => {
          cbs.delete(id);
        },
      };
      const anim: AnimDto = {
        ...TAG_ANIM,
        frameCount: 6,
        durations: [100, 100, 100, 100, 100, 100],
        tags: [{ name: 'run', from: 2, to: 4, direction: 'forward', repeat: 0 }],
      };
      useViewStore.setState({ quickLook: true });
      const { unmount } = render(
        <QuickLookAnim
          asset={imageAsset({ itemId: 9, settings: { ...imageAsset().settings, animTag: 'run' } })}
          anim={anim}
          registerQuickLookKeys
          clock={clock}
          draw={vi.fn()}
          load={vi.fn(async () => ({}) as CanvasImageSource)}
          reducedMotion={false}
        />,
      );
      await waitFor(() => expect(cbs.size).toBe(1));
      act(() => {
        now += 0;
        const run = [...cbs.values()];
        cbs.clear();
        run.forEach((cb) => cb());
      });
      // run タグ（3–5 コマ目）の先頭：3 / 6
      expect(screen.getByText('3 / 6')).toBeInTheDocument();

      // グローバル `.` で一時停止して 4 / 6 へ
      act(() => {
        expect(
          handleLibraryKey(
            new KeyboardEvent('keydown', { key: '.', code: 'Period', cancelable: true }),
          ),
        ).toBe(true);
      });
      expect(cbs.size).toBe(0);
      expect(screen.getByText('4 / 6')).toBeInTheDocument();

      // グローバル `,` で 3 / 6 へ、もう一度 `,` でタグ末尾の 5 / 6 へ折り返す
      act(() => {
        expect(
          handleLibraryKey(
            new KeyboardEvent('keydown', { key: ',', code: 'Comma', cancelable: true }),
          ),
        ).toBe(true);
      });
      expect(screen.getByText('3 / 6')).toBeInTheDocument();
      act(() => {
        expect(
          handleLibraryKey(
            new KeyboardEvent('keydown', { key: ',', code: 'Comma', cancelable: true }),
          ),
        ).toBe(true);
      });
      expect(screen.getByText('5 / 6')).toBeInTheDocument();

      unmount();
      useViewStore.setState({ quickLook: false });
    });

    it('anim_tag 永続化は直列化・最新値へ合流し、確定時に再生位置をコマ 0 へ戻さず、失敗時はロールバックする（M29-2 回帰）', async () => {
      const deferred = <T,>() => {
        let resolve!: (v: T) => void;
        let reject!: (e: unknown) => void;
        const promise = new Promise<T>((res, rej) => {
          resolve = res;
          reject = rej;
        });
        return { promise, resolve, reject };
      };
      const multiTagAnim: AnimDto = {
        ...TAG_ANIM,
        frameCount: 6,
        durations: [100, 100, 100, 100, 100, 100],
        tags: [
          { name: 'walk', from: 0, to: 1, direction: 'forward', repeat: 0 },
          { name: 'jump', from: 2, to: 3, direction: 'forward', repeat: 0 },
          { name: 'idle', from: 4, to: 5, direction: 'forward', repeat: 0 },
        ],
      };

      const d1 = deferred<number>();
      const d2 = deferred<number>();
      vi.mocked(setAssetSettings).mockReturnValueOnce(d1.promise).mockReturnValueOnce(d2.promise);

      const load = vi.fn(async () => ({}) as CanvasImageSource);
      const draw = vi.fn();
      const { rerender, unmount } = render(
        <QuickLookAnim
          asset={imageAsset({ itemId: 11 })}
          anim={multiTagAnim}
          load={load}
          draw={draw}
          reducedMotion
        />,
      );

      const select = screen.getByRole('combobox', { name: jaLibrary.asset.tag });
      // walk 送信中に jump → idle へ連続変更すると直列化され、中間の jump は合流されて idle だけ送られる
      fireEvent.change(select, { target: { value: 'walk' } });
      fireEvent.change(select, { target: { value: 'jump' } });
      fireEvent.change(select, { target: { value: 'idle' } });
      expect(setAssetSettings).toHaveBeenCalledTimes(1);
      expect(setAssetSettings).toHaveBeenCalledWith([11], { animTag: 'walk' }, 42);

      // 既に idle の 2 コマ目（step 1 = 6 / 6）へ進めておく
      fireEvent.click(screen.getByRole('button', { name: jaLibrary.asset.nextFrame }));
      expect(screen.getByText('6 / 6')).toBeInTheDocument();

      // 1 件目完了 → 合流済みの idle が送信され、まだ bumpRevision は呼ばれない
      await act(async () => {
        d1.resolve(1);
      });
      expect(setAssetSettings).toHaveBeenCalledTimes(2);
      expect(setAssetSettings).toHaveBeenLastCalledWith([11], { animTag: 'idle' }, 42);
      expect(bumpRevision).not.toHaveBeenCalled();

      // 2 件目完了 → bumpRevision が 1 回だけ呼ばれる
      await act(async () => {
        d2.resolve(1);
      });
      await waitFor(() => expect(bumpRevision).toHaveBeenCalledTimes(1));

      // 保存反映で外部 initialTag が 'idle' へ変わっても、現在の再生位置（6 / 6）はコマ 0 へ戻らない
      rerender(
        <QuickLookAnim
          asset={imageAsset({
            itemId: 11,
            settings: { ...imageAsset().settings, animTag: 'idle' },
          })}
          anim={multiTagAnim}
          load={load}
          draw={draw}
          reducedMotion
        />,
      );
      expect(select).toHaveValue('idle');
      expect(screen.getByText('6 / 6')).toBeInTheDocument();

      // 保存失敗時はエラー通知し、永続化済みの 'idle' へロールバックする
      vi.mocked(setAssetSettings).mockRejectedValueOnce(new Error('保存失敗'));
      fireEvent.change(select, { target: { value: 'walk' } });
      expect(select).toHaveValue('walk');
      await waitFor(() => expect(notify).toHaveBeenCalled());
      await waitFor(() => expect(select).toHaveValue('idle'));

      // 同一セッションのままアンマウント後に遅着成功した場合は他ペイン同期のため bumpRevision が呼ばれる
      const d3 = deferred<number>();
      vi.mocked(setAssetSettings).mockReturnValueOnce(d3.promise);
      fireEvent.change(select, { target: { value: 'walk' } });
      unmount();
      await act(async () => {
        d3.resolve(1);
      });
      await waitFor(() => expect(bumpRevision).toHaveBeenCalledTimes(2));

      // 別セッションへ切り替わった後の遅着成功では bumpRevision を呼ばない
      const d4 = deferred<number>();
      vi.mocked(setAssetSettings).mockReturnValueOnce(d4.promise);
      const vStale = render(
        <QuickLookAnim
          asset={imageAsset({ itemId: 11 })}
          anim={multiTagAnim}
          load={load}
          draw={draw}
          reducedMotion
        />,
      );
      fireEvent.change(screen.getByRole('combobox', { name: jaLibrary.asset.tag }), {
        target: { value: 'walk' },
      });
      useLibraryStore.setState({ sessionSeq: 6 });
      await act(async () => {
        d4.resolve(1);
      });
      expect(bumpRevision).toHaveBeenCalledTimes(2);
      vStale.unmount();
    });

    it('2 ペイン同時書込合流時に両方の saving が解除され、同一ハッシュ別 itemId 移動で状態を引き継がない（M29-2 再レビュー回帰）', async () => {
      const deferred = <T,>() => {
        let resolve!: (v: T) => void;
        const promise = new Promise<T>((res) => {
          resolve = res;
        });
        return { promise, resolve };
      };
      const multiTagAnim: AnimDto = {
        ...TAG_ANIM,
        frameCount: 6,
        durations: [100, 100, 100, 100, 100, 100],
        tags: [
          { name: 'walk', from: 0, to: 1, direction: 'forward', repeat: 0 },
          { name: 'jump', from: 2, to: 3, direction: 'forward', repeat: 0 },
          { name: 'idle', from: 4, to: 5, direction: 'forward', repeat: 0 },
        ],
      };

      const d1 = deferred<number>();
      const d2 = deferred<number>();
      vi.mocked(setAssetSettings).mockReturnValueOnce(d1.promise).mockReturnValueOnce(d2.promise);

      const load = vi.fn(async () => ({}) as CanvasImageSource);
      const draw = vi.fn();
      const baseAsset = imageAsset({ itemId: 21 });
      const { rerender, unmount } = render(
        <>
          <div data-testid="pane-a">
            <QuickLookAnim
              asset={baseAsset}
              anim={multiTagAnim}
              load={load}
              draw={draw}
              reducedMotion
            />
          </div>
          <div data-testid="pane-b">
            <QuickLookAnim
              asset={baseAsset}
              anim={multiTagAnim}
              load={load}
              draw={draw}
              reducedMotion
            />
          </div>
        </>,
      );

      const [selectA, selectB] = screen.getAllByRole('combobox', { name: jaLibrary.asset.tag });
      // ペイン A が walk 送信中にペイン B が idle を合流させる
      fireEvent.change(selectA!, { target: { value: 'walk' } });
      fireEvent.change(selectB!, { target: { value: 'idle' } });

      await act(async () => {
        d1.resolve(1);
      });
      await act(async () => {
        d2.resolve(1);
      });

      // キュー完了後、ペイン A の saving も確実に解除されており、外部 initialTag='jump' への同期を受け付ける
      const jumpAsset = imageAsset({
        itemId: 21,
        settings: { ...imageAsset().settings, animTag: 'jump' },
      });
      rerender(
        <>
          <div data-testid="pane-a">
            <QuickLookAnim
              asset={jumpAsset}
              anim={multiTagAnim}
              load={load}
              draw={draw}
              reducedMotion
            />
          </div>
          <div data-testid="pane-b">
            <QuickLookAnim
              asset={jumpAsset}
              anim={multiTagAnim}
              load={load}
              draw={draw}
              reducedMotion
            />
          </div>
        </>,
      );
      await waitFor(() => expect(selectA).toHaveValue('jump'));
      expect(selectB).toHaveValue('jump');
      unmount();

      // 同一ハッシュ・同一 rev の別 itemId（21 -> 22）へ移動しても前のタグ・コマ位置を引き継がない
      const vSwitch = render(
        <QuickLookAnim
          asset={imageAsset({
            itemId: 21,
            settings: { ...imageAsset().settings, animTag: 'walk' },
          })}
          anim={multiTagAnim}
          load={load}
          draw={draw}
          reducedMotion
        />,
      );
      fireEvent.click(screen.getByRole('button', { name: jaLibrary.asset.nextFrame }));
      expect(screen.getByText('2 / 6')).toBeInTheDocument();

      vSwitch.rerender(
        <QuickLookAnim
          asset={imageAsset({
            itemId: 22,
            settings: { ...imageAsset().settings, animTag: 'idle' },
          })}
          anim={multiTagAnim}
          load={load}
          draw={draw}
          reducedMotion
        />,
      );
      expect(screen.getByRole('combobox', { name: jaLibrary.asset.tag })).toHaveValue('idle');
      expect(screen.getByText('5 / 6')).toBeInTheDocument();
      vSwitch.unmount();
    });
  });
});
