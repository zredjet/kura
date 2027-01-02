import { type ReactNode, useCallback, useEffect, useRef, useState } from 'react';

import { createCachedLazy, LazySlot } from '../../app/lazyComponent';

import { jaApp } from '../../i18n/ja/app';
import { jaLibrary } from '../../i18n/ja/library';
import { type AnimDto, type AssetDto, setAssetSettings } from '../../ipc/asset';
import { fileUrl } from '../../ipc/media';
import { isIpcError } from '../../ipc/result';
import { onLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { bumpRevision } from '../../stores/revisionStore';
import { openPngSequenceDialog } from '../export/pngSequenceStore';
import {
  type AnimControlsProps,
  AnimPlayer,
  type AnimPlayerHooks,
  stripSource,
} from './AnimPlayer';
import styles from './Asset.module.css';
import type { AssetData } from './useAssetData';

const t = jaLibrary.asset;
const ModelViewerLazy = createCachedLazy(() =>
  import('./model/ModelViewer').then((m) => m.ModelViewer),
);

/** FontFace を作る API（テストでダミーにする。jsdom には FontFace がない）。 */
export interface FontLoader {
  load(family: string, url: string): Promise<{ release(): void }>;
}

/**
 * ライブラリのフォントを FontFace で kura:// から読んで登録する（design.md §3.1「フォントの見本」。外部のフォントは
 * 読まないが、ライブラリのフォントの試し表示は例外。CSP の font-src kura:）。
 */
export const fontLoader: FontLoader = {
  async load(family, url) {
    const face = new FontFace(family, `url("${url}")`);
    await face.load();
    document.fonts.add(face);
    return { release: () => document.fonts.delete(face) };
  },
};

/** 書体の名前（ハッシュごとに 1 つ。利用者の書体名とぶつからないよう接頭辞を付ける）。 */
export function specimenFamily(hash: string): string {
  return `kura-specimen-${hash.slice(0, 16)}`;
}

/** ライブラリのフォントを読む。読めたら書体の名前、読めない・読んでいる間は null。離れたら登録を外す。 */
export function useFontFace(hash: string | null, loader: FontLoader = fontLoader): string | null {
  const [loaded, setLoaded] = useState<string | null>(null);
  useEffect(() => {
    if (hash === null) {
      return;
    }
    const family = specimenFamily(hash);
    let alive = true;
    let release: (() => void) | null = null;
    let pending: Promise<{ release(): void }>;
    try {
      pending = loader.load(family, fileUrl(hash));
    } catch {
      return;
    }
    pending.then(
      (handle) => {
        if (alive) {
          release = () => handle.release();
          setLoaded(family);
        } else {
          handle.release();
        }
      },
      () => undefined,
    );
    return () => {
      alive = false;
      release?.();
    };
  }, [hash, loader]);
  return hash !== null && loaded === specimenFamily(hash) ? loaded : null;
}

/** フォントの見本（上に「永あAa」を --text-specimen、下に「いろはにほへと ABCabc 0123」を --text-lg）。 */
export function FontSpecimen({
  family,
  name,
  className,
  centered = false,
}: {
  family: string;
  name: string;
  /** 枠を変えるとき（クイックルック）。既定はインスペクタの 220px の枠。 */
  className?: string;
  /** 枠の中で縦横とも中央に寄せる（クイックルック）。既定は左寄せ（インスペクタ）。 */
  centered?: boolean;
}) {
  return (
    <div className={className ?? styles.frame}>
      <div
        className={centered ? `${styles.specimen} ${styles.specimenCentered}` : styles.specimen}
        style={{ fontFamily: `"${family}"` }}
        role="img"
        aria-label={t.specimenLabel(name)}
      >
        <span className={styles.specimenLarge} aria-hidden="true">
          {t.specimenLarge}
        </span>
        <span className={styles.specimenSmall} aria-hidden="true">
          {t.specimenSmall}
        </span>
      </div>
    </div>
  );
}

interface AnimTagWriteEntry {
  tagName: string | null;
  sessionId: number | null;
  onSettled: () => void;
  onSuccess: () => void;
  onRollback: () => void;
}

interface AnimTagWriteQueue {
  inFlight: boolean;
  pending: AnimTagWriteEntry | null;
  /** キューがアイドルへ戻る際に漏れなく解放する全待機コールバック（2 ペイン同時合流時の saving 固着防止）。 */
  settledListeners: Array<() => void>;
}

/** `(sessionSeq, itemId)` ごとに `anim_tag` 永続化を直列化し、進行中の連続変更を最新 1 件へ合流させる。 */
const animTagQueues = new Map<string, AnimTagWriteQueue>();

function flushSettled(queue: AnimTagWriteQueue): void {
  const listeners = queue.settledListeners.splice(0);
  for (const fn of listeners) {
    fn();
  }
}

onLibraryReset(() => {
  for (const queue of animTagQueues.values()) {
    flushSettled(queue);
  }
  animTagQueues.clear();
});

function enqueueAnimTagWrite(sessionSeq: number, itemId: number, entry: AnimTagWriteEntry): void {
  const key = `${sessionSeq}:${itemId}`;
  let queue = animTagQueues.get(key);
  if (!queue) {
    queue = { inFlight: false, pending: null, settledListeners: [] };
    animTagQueues.set(key, queue);
  }
  queue.settledListeners.push(entry.onSettled);
  if (queue.inFlight) {
    queue.pending = entry;
    return;
  }

  const run = (current: AnimTagWriteEntry) => {
    queue.inFlight = true;
    setAssetSettings([itemId], { animTag: current.tagName ?? '' }, current.sessionId).then(
      () => {
        if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
          animTagQueues.delete(key);
          flushSettled(queue);
          return;
        }
        const next = queue.pending;
        if (next) {
          queue.pending = null;
          run(next);
          return;
        }
        animTagQueues.delete(key);
        flushSettled(queue);
        current.onSuccess();
      },
      (error: unknown) => {
        if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
          animTagQueues.delete(key);
          flushSettled(queue);
          return;
        }
        const next = queue.pending;
        if (next) {
          // 既に新しい選択が投入されているので失敗した古い要求のロールバックは行わず次を確定する
          queue.pending = null;
          run(next);
          return;
        }
        animTagQueues.delete(key);
        flushSettled(queue);
        if (!isIpcError(error, 'Conflict')) {
          notify(jaApp.common.failed(error instanceof Error ? error.message : String(error)));
        }
        current.onRollback();
      },
    );
  };

  run(entry);
}

/**
 * 選択した Aseprite タグを `asset_settings.anim_tag` へ直列永続化し、他ペイン（インスペクタ⇔クイックルック）へ
 * 同期するフック。進行中の連続変更は最新値 1 件へ合流し、保存失敗時は永続化済みタグへロールバックする。
 */
function usePersistAnimTag(itemId: number): {
  onTagChange: (tagName: string | null) => void;
  saving: boolean;
  syncVersion: number;
} {
  const [savingItemId, setSavingItemId] = useState<number | null>(null);
  const [syncVersion, setSyncVersion] = useState(0);
  const activeItemRef = useRef<number | null>(itemId);
  useEffect(() => {
    activeItemRef.current = itemId;
    return () => {
      activeItemRef.current = null;
    };
  }, [itemId]);

  const onTagChange = useCallback(
    (tagName: string | null) => {
      const { sessionSeq, info } = useLibraryStore.getState();
      const sessionId = info?.sessionId ?? null;
      setSavingItemId(itemId);
      enqueueAnimTagWrite(sessionSeq, itemId, {
        tagName,
        sessionId,
        onSettled: () => {
          setSavingItemId((prev) => (prev === itemId ? null : prev));
        },
        onSuccess: () => {
          // sessionSeq 一致確認済みなので、遷移／アンマウント後も他ペイン同期のため必ず bumpRevision する
          bumpRevision();
        },
        onRollback: () => {
          if (activeItemRef.current === itemId) {
            setSyncVersion((v) => v + 1);
          }
        },
      });
    },
    [itemId],
  );

  return { onTagChange, saving: savingItemId === itemId, syncVersion };
}

/** アニメのプレビュー（インスペクタの 220px の枠と、その下の操作の行）。 */
export function AnimStage({
  asset,
  anim,
  canExport = true,
}: {
  asset: AssetDto;
  anim: AnimDto;
  canExport?: boolean;
}) {
  const { onTagChange, saving, syncVersion } = usePersistAnimTag(asset.itemId);
  const onExportSequence = canExport
    ? (activeTag: string | null) => openPngSequenceDialog(asset.itemId, activeTag)
    : undefined;
  return (
    <div className={styles.stage}>
      <AnimPlayer
        key={`${asset.itemId}:${anim.hash}:${anim.rev}`}
        source={stripSource(anim)}
        pixelArt={asset.effective.pixelArt}
        alpha={asset.facts?.image.alpha ?? null}
        initialTag={asset.settings.animTag}
        syncVersion={syncVersion}
        ignoreExternalTagSync={saving}
        onTagChange={onTagChange}
        onExportSequence={onExportSequence}
      />
    </div>
  );
}

/**
 * クイックルック・シアターのアニメ（ステージいっぱいの枠と、その下の操作の行）。シアターは操作の行に位置の class と
 * `data-chrome` などを足し、上の操作・再生バーと一緒に隠す・出す（M12）。
 */
export function QuickLookAnim({
  asset,
  anim,
  controls,
  registerQuickLookKeys = false,
  canExport = false,
  ...hooks
}: {
  asset: AssetDto;
  anim: AnimDto;
  controls?: AnimControlsProps;
  registerQuickLookKeys?: boolean;
  canExport?: boolean;
} & AnimPlayerHooks) {
  const { onTagChange, saving, syncVersion } = usePersistAnimTag(asset.itemId);
  const onExportSequence = canExport
    ? (activeTag: string | null) => openPngSequenceDialog(asset.itemId, activeTag)
    : undefined;
  return (
    <div className={styles.fillStage}>
      <AnimPlayer
        key={`${asset.itemId}:${anim.hash}:${anim.rev}`}
        source={stripSource(anim)}
        pixelArt={asset.effective.pixelArt}
        alpha={asset.facts?.image.alpha ?? null}
        initialTag={asset.settings.animTag}
        syncVersion={syncVersion}
        ignoreExternalTagSync={saving}
        onTagChange={onTagChange}
        onExportSequence={onExportSequence}
        registerQuickLookKeys={registerQuickLookKeys}
        frameHeight="fill"
        controls={controls}
        {...hooks}
      />
    </div>
  );
}

/**
 * インスペクタのプレビューを置き換えるもの（アニメ・フォントの見本）。置き換えないときは null（今のプレビューの枠の
 * まま。ストリップを作れない・フォントを読めないときもサムネイルに戻る）。
 */
export function useAssetStage(
  data: AssetData,
  loader?: FontLoader,
  options?: { canExport?: boolean; title?: string },
): ReactNode | null {
  const { asset, anim } = data;
  const family = useFontFace(asset?.kind === 'font' ? asset.hash : null, loader);
  if (!asset) {
    return null;
  }
  if (asset.kind === 'font' && family) {
    return (
      <div className={styles.stage}>
        <FontSpecimen family={family} name={asset.font?.family ?? asset.hash} />
      </div>
    );
  }
  if (asset.kind === 'image' && anim.status === 'ready') {
    return <AnimStage asset={asset} anim={anim.anim} canExport={options?.canExport ?? true} />;
  }
  if (asset.kind === 'model' && asset.ext.toLowerCase() === 'glb') {
    return (
      <div className={styles.stage}>
        <LazySlot silent fallback={null} onReset={ModelViewerLazy.reset}>
          <ModelViewerLazy.Component
            key={`${asset.itemId}:${asset.hash}`}
            hash={asset.hash}
            title={options?.title ?? asset.hash}
            size="inspector"
            unsupported={asset.model?.unsupported}
          />
        </LazySlot>
      </div>
    );
  }
  return null;
}
