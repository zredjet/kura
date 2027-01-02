import { useCallback, useEffect, useId, useState } from 'react';

import { createCachedLazy, LazySlot } from '../../app/lazyComponent';

import { CanvasBgPicker } from '../../components/CanvasBgPicker/CanvasBgPicker';
import { ChevronLeftIcon } from '../../components/icons/ChevronLeftIcon';
import { ChevronRightIcon } from '../../components/icons/ChevronRightIcon';
import { CloseIcon } from '../../components/icons/CloseIcon';
import { KindArt } from '../../components/KindArt/KindArt';
import { MediaImage } from '../../components/MediaImage/MediaImage';
import { stillOriginal } from '../../components/MediaImage/still';
import { jaLibrary } from '../../i18n/ja/library';
import { isUnitEntry } from '../../ipc/items';
import { hasDuration, isPlayable } from '../../ipc/kinds';
import { fileUrl, playUrl } from '../../ipc/media';
import { formatCount } from '../../lib/format';
import { getCached, requestItems, useItemCacheVersion } from '../../stores/itemCache';
import { useLibraryStore } from '../../stores/libraryStore';
import { useViewStore } from '../../stores/viewStore';
import { FontSpecimen, QuickLookAnim, useFontFace } from '../asset/AssetStage';
import { canEdit, openEditor } from '../editor/editorKinds';
import { useEditorStore } from '../editor/editorStore';
import { usePngSequenceStore } from '../export/pngSequenceStore';
import { useAssetData } from '../asset/useAssetData';
import { loopOf } from '../asset/useLoopRange';
import { WaveformView } from '../asset/WaveformView';
import { usePlayerStore } from '../player/playerStore';
import styles from './QuickLook.module.css';
import { QuickLookControls } from './QuickLookControls';
import { applyVolume, beginMediaScrub, endMediaScrub, seekMedia } from './quickLookMedia';

const t = jaLibrary.quickLook;
const ModelViewerLazy = createCachedLazy(() =>
  import('../asset/model/ModelViewer').then((m) => m.ModelViewer),
);

/**
 * クイックルック（design.md §3.1：黒地の全画面、上に名前と「3 / 128」、左右に移動、esc で閉じる）。画像エディタを開いて
 * いる間は描かない（クイックルックの層はエディタより上なので、隠さないとエディタが下に隠れる）。開いているフラグは残すので、
 * エディタを閉じるとクイックルックに戻る。動画・音声は WebKit の標準の操作を使わず、下に自前のカプセルを置く（ADR-230）。
 */
export function QuickLook() {
  const shown = useViewStore((s) => s.quickLook);
  const editing = useEditorStore((s) => s.phase !== 'closed');
  const pngDialogOpen = usePngSequenceStore((s) => s.itemId !== null);
  const open = shown && !editing && !pngDialogOpen;
  const selectedId = useViewStore((s) => s.selection.focus);
  const select = useViewStore((s) => s.select);
  const setQuickLook = useViewStore((s) => s.setQuickLook);
  const ids = useLibraryStore((s) => s.list?.ids);
  const trashView = useViewStore((s) => s.view.kind === 'trash');
  useItemCacheVersion((s) => s.version);
  const titleId = useId();

  const index = selectedId !== null && ids ? ids.indexOf(selectedId) : -1;
  const item = selectedId !== null ? getCached(selectedId) : undefined;
  // 素材（M11）：アニメはストリップを canvas で回し、音声は波形と再生の位置を出す
  const assetData = useAssetData(open && item && item.kind !== 'video' ? item.id : null);
  const asset = assetData.asset?.itemId === item?.id ? assetData.asset : null;
  const anim = asset && assetData.anim.status === 'ready' ? assetData.anim.anim : null;
  // 動画・音声の要素（自前のカプセル・波形のシークが動かす。置いたときにプレーヤーと同じ音量にする）
  const [media, setMedia] = useState<HTMLMediaElement | null>(null);
  const attachMedia = useCallback((el: HTMLMediaElement | null) => {
    if (el) {
      applyVolume(el, usePlayerStore.getState().prefs.volume);
    }
    setMedia(el);
  }, []);
  const audioSeconds = useCallback(() => media?.currentTime ?? null, [media]);
  const specimen = useFontFace(open && item?.kind === 'font' ? item.hash : null);

  useEffect(() => {
    if (open && selectedId !== null && !item) {
      requestItems([selectedId]);
    }
  }, [open, selectedId, item]);

  if (!open || selectedId === null || !ids || index < 0) {
    return null;
  }
  // ユニットのタイルはスキップして、前後のアイテムへ
  const neighbor = (delta: number): number | undefined => {
    for (let i = index + delta; i >= 0 && i < ids.length; i += delta) {
      const id = ids[i];
      if (id !== undefined && !isUnitEntry(id)) {
        return id;
      }
    }
    return undefined;
  };
  const go = (delta: number) => {
    const next = neighbor(delta);
    if (next !== undefined) {
      select(next);
    }
  };

  return (
    <div
      className={styles.overlay}
      data-surface="dark"
      role="dialog"
      aria-modal="true"
      aria-labelledby={titleId}
    >
      <header className={styles.header}>
        <h2 id={titleId} className={styles.title}>
          {item?.title ?? ''}
        </h2>
        <span className={styles.position}>
          {t.position(formatCount(index + 1), formatCount(ids.length))}
        </span>
        {(item?.kind === 'image' ||
          (item?.kind === 'model' && item.ext.toLowerCase() === 'glb')) && (
          <CanvasBgPicker variant="popover" compact />
        )}
        {item && canEdit(item) && !trashView && (
          // 画像エディタ（M12）：画像 1 件のときだけ。閉じるとクイックルックに戻る
          <button
            type="button"
            className={styles.edit}
            title={`${t.edit}（⌘E）`}
            onClick={() => void openEditor(item)}
          >
            {t.edit}
          </button>
        )}
        <button
          type="button"
          className={styles.close}
          aria-label={t.close}
          onClick={() => setQuickLook(false)}
        >
          <CloseIcon size={16} strokeWidth={2.2} />
        </button>
      </header>

      <div
        className={styles.stage}
        data-canvas-stage={
          item?.kind === 'image' || (item?.kind === 'model' && item.ext.toLowerCase() === 'glb')
            ? 'true'
            : undefined
        }
      >
        {asset && anim && (
          <QuickLookAnim
            key={`${asset.itemId}:${anim.hash}:${anim.rev}`}
            asset={asset}
            anim={anim}
            registerQuickLookKeys
            canExport={!trashView}
          />
        )}
        {item?.kind === 'image' && !anim && (
          // 元のファイル（ブラウザで表示できない形式は大きいサムネイル）。透過は市松模様、ドット絵は整数倍。
          // アニメはストリップを待つ間・作れないときも先頭のコマ（WebKit が <img> で回さないように大きいサムネイル）
          <MediaImage
            key={item.id}
            source={item}
            size="l"
            fit="contain"
            original={stillOriginal(item, fileUrl(item.hash), asset?.effective.animated)}
            className={styles.media}
          />
        )}
        {item?.kind === 'video' && (
          // 手元のメディアには字幕ファイルがないので、字幕の規則は当てはまらない
          // eslint-disable-next-line jsx-a11y/media-has-caption
          <video
            key={item.id}
            ref={attachMedia}
            className={styles.media}
            src={playUrl(item.hash)}
            autoPlay
          />
        )}
        {item?.kind === 'audio' && (
          <div key={item.id} className={styles.audio}>
            <MediaImage source={item} size="l" fit="cover" className={styles.art} />
            {/* 手元のメディアには字幕ファイルがない */}
            {/* eslint-disable-next-line jsx-a11y/media-has-caption */}
            <audio ref={attachMedia} src={playUrl(item.hash)} autoPlay />
            <WaveformView
              hash={item.hash}
              version={asset?.facts?.analyzedAt ?? null}
              loop={loopOf(asset)}
              positionSeconds={audioSeconds}
              className={styles.wave}
              onSeek={media ? (ms) => seekMedia(media, ms) : undefined}
              onScrubStart={media ? () => beginMediaScrub(media) : undefined}
              onScrubEnd={media ? () => endMediaScrub(media) : undefined}
            />
          </div>
        )}
        {item?.kind === 'font' && specimen && (
          <FontSpecimen
            key={item.id}
            family={specimen}
            name={asset?.font?.family ?? item.title}
            className={styles.specimen}
            centered
          />
        )}
        {item?.kind === 'model' && item.ext.toLowerCase() === 'glb' && (
          <LazySlot silent fallback={null} onReset={ModelViewerLazy.reset}>
            <ModelViewerLazy.Component
              key={`${item.id}:${item.hash}`}
              hash={item.hash}
              title={item.title}
              size="quickLook"
              unsupported={asset?.model?.unsupported}
            />
          </LazySlot>
        )}
        {/* フォント（見本を読めるまで）・glb 以外の 3D：描いたサムネイル（フォントは文字の形を mask にする）。なければ種類の画像 */}
        {item &&
          !isPlayable(item.kind) &&
          !(item.kind === 'font' && specimen) &&
          !(item.kind === 'model' && item.ext.toLowerCase() === 'glb') && (
            <MediaImage
              key={item.id}
              source={item}
              size="l"
              fit="contain"
              className={styles.asset}
              fallback={<KindArt kind={item.kind} className={styles.kindArt} />}
            />
          )}
      </div>

      {item && hasDuration(item.kind) && media && (
        <div className={styles.footer}>
          <QuickLookControls key={item.id} media={media} itemId={item.id} />
        </div>
      )}

      <button
        type="button"
        className={`${styles.nav} ${styles.prev}`}
        aria-label={t.previous}
        disabled={neighbor(-1) === undefined}
        onClick={() => go(-1)}
      >
        <ChevronLeftIcon size={22} strokeWidth={2} />
      </button>
      <button
        type="button"
        className={`${styles.nav} ${styles.next}`}
        aria-label={t.next}
        disabled={neighbor(1) === undefined}
        onClick={() => go(1)}
      >
        <ChevronRightIcon size={22} strokeWidth={2} />
      </button>
    </div>
  );
}
