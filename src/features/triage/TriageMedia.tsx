import { useCallback, useState } from 'react';

import { KindArt } from '../../components/KindArt/KindArt';
import { MediaImage } from '../../components/MediaImage/MediaImage';
import { stillOriginal } from '../../components/MediaImage/still';
import type { ItemSummaryDto } from '../../ipc/items';
import { hasDuration, isPlayable } from '../../ipc/kinds';
import { fileUrl, playUrl } from '../../ipc/media';
import { FontSpecimen, QuickLookAnim, useFontFace } from '../asset/AssetStage';
import { useAssetData } from '../asset/useAssetData';
import { loopOf } from '../asset/useLoopRange';
import { WaveformView } from '../asset/WaveformView';
import { QuickLookControls } from '../library/QuickLookControls';
import { applyVolume, beginMediaScrub, endMediaScrub, seekMedia } from '../library/quickLookMedia';
import { usePlayerStore } from '../player/playerStore';
import styles from './TriageOverlay.module.css';

/**
 * トリアージ中央のメディア表示。クイックルックと同じ部品を使い、CSP（`kura://` のみ、
 * `blob:`/`data:` 不使用）とドット絵・市松・アニメ・波形・フォント見本をそのまま共有する。
 */
export function TriageMedia({ item }: { item: ItemSummaryDto }) {
  const assetData = useAssetData(item.kind !== 'video' ? item.id : null);
  const asset = assetData.asset?.itemId === item.id ? assetData.asset : null;
  const anim = asset && assetData.anim.status === 'ready' ? assetData.anim.anim : null;
  const [media, setMedia] = useState<HTMLMediaElement | null>(null);
  const attachMedia = useCallback((el: HTMLMediaElement | null) => {
    if (el) {
      applyVolume(el, usePlayerStore.getState().prefs.volume);
    }
    setMedia(el);
  }, []);
  const audioSeconds = useCallback(() => media?.currentTime ?? null, [media]);
  const specimen = useFontFace(item.kind === 'font' ? item.hash : null);

  return (
    <div className={styles.mediaWrap}>
      <div className={styles.mediaStage}>
        {asset && anim && (
          <QuickLookAnim
            key={`${anim.hash}:${anim.rev}`}
            asset={asset}
            anim={anim}
            registerQuickLookKeys
          />
        )}
        {item.kind === 'image' && !anim && (
          <MediaImage
            key={item.id}
            source={item}
            size="l"
            fit="contain"
            original={stillOriginal(item, fileUrl(item.hash), asset?.effective.animated)}
            className={styles.media}
          />
        )}
        {item.kind === 'video' && (
          // 手元のメディアには字幕ファイルがない
          // eslint-disable-next-line jsx-a11y/media-has-caption
          <video
            key={item.id}
            ref={attachMedia}
            className={styles.media}
            src={playUrl(item.hash)}
            autoPlay
          />
        )}
        {item.kind === 'audio' && (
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
        {item.kind === 'font' && specimen && (
          <FontSpecimen
            key={item.id}
            family={specimen}
            name={asset?.font?.family ?? item.title}
            className={styles.specimen}
            centered
          />
        )}
        {!isPlayable(item.kind) && !(item.kind === 'font' && specimen) && (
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
      {hasDuration(item.kind) && media && (
        <div className={styles.mediaControls}>
          <QuickLookControls key={item.id} media={media} itemId={item.id} />
        </div>
      )}
    </div>
  );
}
