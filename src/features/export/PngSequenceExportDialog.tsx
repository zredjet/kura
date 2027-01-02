import { useEffect, useId, useMemo, useRef, useState } from 'react';
import { Button } from '../../components/Button/Button';
import { Dialog } from '../../components/Dialog/Dialog';
import { Segmented } from '../../components/Segmented/Segmented';
import { Select } from '../../components/Select/Select';
import { Switch } from '../../components/Switch/Switch';
import { jaApp as jaA } from '../../i18n/ja/app';
import { jaLibrary as jaL } from '../../i18n/ja/library';
import { exporting, pngSequence } from '../../i18n/ja/workflows/export';
import { type AnimDto, type AnimTagDto, type AssetDto, getAnim, getAsset } from '../../ipc/asset';
import { pickExportFolder } from '../../ipc/dialogs';
import {
  exportPngSequence,
  type PngSequenceModeDto,
  type SequenceScopeDto,
  type TagFrameOrderDto,
} from '../../ipc/export';
import { getItemDetail } from '../../ipc/items';
import { revealPath } from '../../ipc/library';
import { isIpcError } from '../../ipc/result';
import { summarizeTag } from '../../lib/asset/timeline';
import { formatCount } from '../../lib/format';
import { useItemCacheVersion } from '../../stores/itemCache';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { useRevisionStore } from '../../stores/revisionStore';
import { formatTagDuration } from '../asset/AnimPlayer';
import styles from './Export.module.css';
import {
  defaultPrefixOf,
  gridTotalCells,
  MAX_SEQUENCE_FRAMES,
  parseCodecAnimInfo,
  previewPngSequence,
} from './pngSequencePreview';
import { closePngSequenceDialog, usePngSequenceStore } from './pngSequenceStore';
const t = pngSequence;
const ta = jaL.asset;

type ScopeSelectKind = 'allFrames' | 'allTags' | `tag:${string}`;
type CollisionMode = 'abort' | 'overwrite';

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** `getAnim` の `Busy` 再試行バックオフ既定値（ms）。 */
export const BUSY_RETRY_DELAY_MS = 250;

/**
 * 連番 PNG 書き出しダイアログ（M29-2）。
 * アニメーション画像（Aseprite / GIF / WebP / APNG）または格子設定済みスプライトシートを、
 * 1 コマずつの可逆 PNG＋任意 JSON サイドカーとして書き出す。
 */
export function PngSequenceExportDialog({
  busyRetryDelayMs = BUSY_RETRY_DELAY_MS,
}: {
  /** テストで `Busy` バックオフを短縮するための上書き（省けば 250ms）。 */
  busyRetryDelayMs?: number;
} = {}) {
  const itemId = usePngSequenceStore((s) => s.itemId);
  const initialTag = usePngSequenceStore((s) => s.initialTag);
  const openedSessionSeq = usePngSequenceStore((s) => s.openedSessionSeq);
  const sessionSeq = useLibraryStore((s) => s.sessionSeq);
  const stale = itemId !== null && openedSessionSeq !== null && openedSessionSeq !== sessionSeq;

  useEffect(() => {
    if (stale) {
      closePngSequenceDialog();
    }
  }, [stale]);

  if (itemId === null || stale) return null;
  return (
    <SequenceDialog
      key={`${openedSessionSeq ?? sessionSeq}:${itemId}:${initialTag ?? ''}`}
      itemId={itemId}
      initialTag={initialTag}
      mountSessionSeq={openedSessionSeq ?? sessionSeq}
      busyRetryDelayMs={busyRetryDelayMs}
    />
  );
}

interface LoadedItem {
  title: string;
  asset: AssetDto;
  anim: AnimDto | null;
  fallbackFrameCount: number | null;
  fallbackDurations: number[];
  fallbackTags: AnimTagDto[];
  animTagsUnavailable: boolean;
}

function waitCancellable(ms: number, signal: AbortSignal): Promise<boolean> {
  if (signal.aborted) return Promise.resolve(false);
  if (ms <= 0) return Promise.resolve(true);
  return new Promise<boolean>((resolve) => {
    const onAbort = () => {
      clearTimeout(timer);
      resolve(false);
    };
    const timer = setTimeout(() => {
      signal.removeEventListener('abort', onAbort);
      resolve(true);
    }, ms);
    signal.addEventListener('abort', onAbort, { once: true });
  });
}

async function fetchAnimWithBusyRetry(
  itemId: number,
  signal: AbortSignal,
  delayMs: number,
): Promise<AnimDto | null> {
  try {
    return await getAnim(itemId);
  } catch (error: unknown) {
    if (isIpcError(error, 'Busy')) {
      const ok = await waitCancellable(delayMs, signal);
      if (!ok) return null;
      try {
        return await getAnim(itemId);
      } catch {
        return null;
      }
    }
    return null;
  }
}

function SequenceDialog({
  itemId,
  initialTag,
  mountSessionSeq,
  busyRetryDelayMs,
}: {
  itemId: number;
  initialTag: string | null;
  mountSessionSeq: number;
  busyRetryDelayMs: number;
}) {
  const titleId = useId();
  const sessionSeq = useLibraryStore((s) => s.sessionSeq);
  const cacheVersion = useItemCacheVersion((s) => s.version);
  const revision = useRevisionStore((s) => s.revision);
  const initializedRef = useRef(false);

  const [loaded, setLoaded] = useState<LoadedItem | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);

  const [destDir, setDestDir] = useState<string | null>(null);
  const [createSubfolder, setCreateSubfolder] = useState<boolean>(true);
  const [prefix, setPrefix] = useState<string>('');
  const [digits, setDigits] = useState<3 | 4>(4);
  const [scopeKey, setScopeKey] = useState<ScopeSelectKind>('allFrames');
  const [tagOrder, setTagOrder] = useState<TagFrameOrderDto>('expandDirection');
  const [skipEmptyCells, setSkipEmptyCells] = useState<boolean>(false);
  const [writeJsonSidecar, setWriteJsonSidecar] = useState<boolean>(true);
  const [collision, setCollision] = useState<CollisionMode>('abort');
  const [busy, setBusy] = useState<boolean>(false);
  const [submitError, setSubmitError] = useState<string | null>(null);

  const aliveRef = useRef(true);
  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
    };
  }, []);

  // ライブラリが切り替わったら即座に閉じる
  useEffect(() => {
    if (sessionSeq !== mountSessionSeq) {
      closePngSequenceDialog();
    }
  }, [sessionSeq, mountSessionSeq]);

  // アイテム詳細・素材情報・アニメタグ情報を読み込む。
  // 表示中に格子やタグ設定が更新された場合も cacheVersion / revision の変化でプレビューを自動追従させる。
  useEffect(() => {
    let alive = true;
    const controller = new AbortController();
    const seq = useLibraryStore.getState().sessionSeq;
    Promise.all([getItemDetail(itemId), getAsset(itemId)])
      .then(async ([detail, asset]) => {
        if (!alive || useLibraryStore.getState().sessionSeq !== seq) return;
        let anim: AnimDto | null = null;
        let animTagsUnavailable = false;
        let fallbackFrameCount: number | null = null;
        let fallbackDurations: number[] = [];
        let fallbackTags: AnimTagDto[] = [];

        if (asset.settings.grid === null && asset.effective.animated) {
          anim = await fetchAnimWithBusyRetry(itemId, controller.signal, busyRetryDelayMs);
          if (!alive || useLibraryStore.getState().sessionSeq !== seq) return;
          if (anim === null) {
            const codecFallback = parseCodecAnimInfo(detail.codecInfo);
            if (codecFallback) {
              fallbackFrameCount = codecFallback.frameCount;
              fallbackDurations = codecFallback.durations;
              fallbackTags = codecFallback.tags;
            }
            if (fallbackTags.length === 0) {
              animTagsUnavailable = true;
            }
          }
        }
        if (!alive || useLibraryStore.getState().sessionSeq !== seq) return;

        const resolvedTags = anim?.tags ?? fallbackTags;
        setLoaded({
          title: detail.item.title,
          asset,
          anim,
          fallbackFrameCount,
          fallbackDurations,
          fallbackTags,
          animTagsUnavailable,
        });
        setLoadError(null);

        if (!initializedRef.current) {
          initializedRef.current = true;
          setPrefix(defaultPrefixOf(detail.item.title, detail.item.ext));
          const candidateTag = initialTag ?? asset.settings.animTag;
          if (
            asset.settings.grid === null &&
            candidateTag &&
            resolvedTags.some((x) => x.name === candidateTag)
          ) {
            setScopeKey(`tag:${candidateTag}`);
          } else {
            setScopeKey('allFrames');
          }
        } else {
          // 既に開いている間の更新：入力中の prefix 等は保ち、無効になった scopeKey だけ安全に戻す
          setScopeKey((prev) => {
            if (asset.settings.grid !== null) return 'allFrames';
            if (prev === 'allTags' && resolvedTags.length === 0) return 'allFrames';
            if (prev.startsWith('tag:')) {
              const name = prev.slice('tag:'.length);
              if (!resolvedTags.some((x) => x.name === name)) return 'allFrames';
            }
            return prev;
          });
        }
      })
      .catch((error: unknown) => {
        if (!alive || useLibraryStore.getState().sessionSeq !== seq) return;
        setLoadError(t.loadFailed(messageOf(error)));
      });
    return () => {
      alive = false;
      controller.abort();
    };
  }, [itemId, initialTag, cacheVersion, revision, busyRetryDelayMs]);

  const sourceMode: 'animated' | 'grid' = loaded?.asset.settings.grid ? 'grid' : 'animated';
  const tags = useMemo(() => loaded?.anim?.tags ?? loaded?.fallbackTags ?? [], [loaded]);
  const durations = useMemo(
    () => loaded?.anim?.durations ?? loaded?.fallbackDurations ?? [],
    [loaded],
  );

  const frameCount = useMemo(() => {
    if (!loaded) return 0;
    if (sourceMode === 'grid') {
      return gridTotalCells(loaded.asset.width, loaded.asset.height, loaded.asset.settings.grid);
    }
    return (
      loaded.anim?.frameCount ?? loaded.fallbackFrameCount ?? loaded.asset.effective.frameCount ?? 0
    );
  }, [loaded, sourceMode]);

  const scope: SequenceScopeDto = useMemo(() => {
    if (scopeKey === 'allFrames') return { type: 'allFrames' };
    if (scopeKey === 'allTags') return { type: 'allTags' };
    return { type: 'tag', name: scopeKey.slice('tag:'.length) };
  }, [scopeKey]);

  const scopeOptions = useMemo(() => {
    const out: { value: ScopeSelectKind; label: string }[] = [
      { value: 'allFrames', label: t.scopeAllFrames },
    ];
    for (const tag of tags) {
      const s = summarizeTag(durations, tag);
      const range = ta.tagRange(formatCount(s.fromFrame), formatCount(s.toFrame));
      const dir = ta.tagDirections[s.direction] ?? s.direction;
      const dur = formatTagDuration(s.durationMs);
      out.push({
        value: `tag:${tag.name}`,
        label: t.scopeTag(ta.tagOptionLabel(tag.name, range, dir, dur)),
      });
    }
    if (tags.length > 0) {
      out.push({ value: 'allTags', label: t.scopeAllTags });
    }
    return out;
  }, [tags, durations]);

  const preview = useMemo(
    () =>
      previewPngSequence({
        mode: sourceMode,
        prefix,
        digits,
        createSubfolder,
        writeJsonSidecar,
        frameCount,
        tags,
        scope,
        tagOrder,
      }),
    [
      sourceMode,
      prefix,
      digits,
      createSubfolder,
      writeJsonSidecar,
      frameCount,
      tags,
      scope,
      tagOrder,
    ],
  );

  // プレビュー帯上限（TooLarge）かつ解析未完了等でフレーム数不明でも、実効値がアニメなら全フレーム書き出しを許可する
  const canExportUnknownCount =
    loaded !== null &&
    sourceMode === 'animated' &&
    loaded.asset.effective.animated &&
    scope.type === 'allFrames' &&
    frameCount === 0;

  const chooseDest = async () => {
    const picked = await pickExportFolder(t.pickTitle);
    if (!picked || !aliveRef.current) return;
    if (useLibraryStore.getState().sessionSeq !== mountSessionSeq) return;
    setDestDir(picked);
    setSubmitError(null);
  };

  const handleClose = () => {
    if (busy) return;
    closePngSequenceDialog();
  };

  const handleStart = async () => {
    if (
      !loaded ||
      !destDir ||
      busy ||
      (!canExportUnknownCount && preview.frameCount === 0) ||
      preview.exceedsCap
    ) {
      return;
    }
    const seq = useLibraryStore.getState().sessionSeq;
    const sessionId = useLibraryStore.getState().info?.sessionId ?? null;
    if (seq !== mountSessionSeq) {
      closePngSequenceDialog();
      return;
    }

    const mode: PngSequenceModeDto =
      sourceMode === 'grid'
        ? { type: 'grid', skipEmptyCells }
        : { type: 'animated', scope, tagOrder };

    setBusy(true);
    setSubmitError(null);
    try {
      const result = await exportPngSequence(
        {
          itemId,
          destDir,
          prefix,
          digits,
          createSubfolder,
          overwrite: collision === 'overwrite',
          writeJsonSidecar,
          mode,
        },
        sessionId,
      );
      if (!aliveRef.current || useLibraryStore.getState().sessionSeq !== seq) {
        return;
      }
      closePngSequenceDialog();
      const msg =
        result.skippedEmptyCount > 0
          ? t.doneWithSkipped(formatCount(result.frameCount), formatCount(result.skippedEmptyCount))
          : t.done(formatCount(result.frameCount));
      notify(msg, {
        label: exporting.reveal,
        run: () => {
          revealPath(result.outputDir).catch((err: unknown) =>
            notify(jaA.common.failed(messageOf(err))),
          );
        },
      });
    } catch (error: unknown) {
      if (!aliveRef.current || useLibraryStore.getState().sessionSeq !== seq) {
        return;
      }
      setBusy(false);
      setSubmitError(messageOf(error));
    }
  };

  const modeSummary = useMemo(() => {
    if (!loaded) return null;
    if (sourceMode === 'grid' && loaded.asset.settings.grid) {
      const g = loaded.asset.settings.grid;
      return t.modeGrid(formatCount(g.cellW), formatCount(g.cellH), formatCount(frameCount));
    }
    return frameCount > 0 ? t.modeAnimated(formatCount(frameCount)) : t.modeAnimatedUnknown;
  }, [loaded, sourceMode, frameCount]);

  return (
    <Dialog labelledBy={titleId} onClose={handleClose}>
      <div className={styles.head}>
        <h2 id={titleId} className={styles.title}>
          {t.title}
        </h2>
        {loaded && (
          <p className={styles.sub}>
            {loaded.title}
            {modeSummary ? ` · ${modeSummary}` : ''}
          </p>
        )}
      </div>

      <div className={styles.body}>
        {!loaded && !loadError && (
          <p className={styles.hint} role="status">
            {t.loading}
          </p>
        )}
        {loadError && (
          <p className={styles.error} role="alert">
            {loadError}
          </p>
        )}

        {loaded && (
          <>
            <div className={styles.group}>
              <div className={styles.dest}>
                <span className={styles.rowLabel}>{t.dest}</span>
                <p className={styles.path}>{destDir ?? t.noDest}</p>
                <Button size="sm" disabled={busy} onClick={() => void chooseDest()}>
                  {t.choose}
                </Button>
              </div>
              <label className={styles.row}>
                <span className={styles.rowLabel}>{t.createSubfolder}</span>
                <Switch checked={createSubfolder} disabled={busy} onChange={setCreateSubfolder} />
              </label>
            </div>

            <div className={styles.group}>
              <label className={styles.field}>
                <span className={styles.rowLabel}>{t.prefix}</span>
                <input
                  type="text"
                  className={styles.input}
                  value={prefix}
                  placeholder={t.prefixPlaceholder}
                  disabled={busy}
                  onChange={(e) => {
                    setPrefix(e.target.value);
                    setSubmitError(null);
                  }}
                />
              </label>

              <div className={styles.row}>
                <span className={styles.rowLabel}>{t.digits}</span>
                <Segmented
                  label={t.digits}
                  value={String(digits)}
                  disabled={busy}
                  options={[
                    { value: '3', label: t.digitsValue(3) },
                    { value: '4', label: t.digitsValue(4) },
                  ]}
                  onChange={(v) => setDigits(v === '3' ? 3 : 4)}
                />
              </div>

              {sourceMode === 'animated' && (
                <>
                  <div className={styles.row}>
                    <span className={styles.rowLabel}>{t.scope}</span>
                    <Select
                      aria-label={t.scope}
                      value={scopeKey}
                      disabled={busy}
                      options={scopeOptions}
                      onChange={(v) => {
                        setScopeKey(v as ScopeSelectKind);
                        setSubmitError(null);
                      }}
                    />
                  </div>
                  {loaded.animTagsUnavailable && (
                    <p className={styles.hint} data-testid="png-seq-tags-unavailable">
                      {t.animTagsUnavailable}
                    </p>
                  )}
                  {scope.type !== 'allFrames' && (
                    <div className={styles.row}>
                      <span className={styles.rowLabel}>{t.tagOrder}</span>
                      <Segmented
                        label={t.tagOrder}
                        value={tagOrder}
                        disabled={busy}
                        options={[
                          { value: 'expandDirection', label: t.tagOrderExpand },
                          { value: 'sourceOrder', label: t.tagOrderSource },
                        ]}
                        onChange={(v) =>
                          setTagOrder(v === 'sourceOrder' ? 'sourceOrder' : 'expandDirection')
                        }
                      />
                    </div>
                  )}
                </>
              )}

              {sourceMode === 'grid' && (
                <label className={styles.row}>
                  <span className={styles.rowLabel}>{t.skipEmptyCells}</span>
                  <Switch checked={skipEmptyCells} disabled={busy} onChange={setSkipEmptyCells} />
                </label>
              )}

              <label className={styles.row}>
                <span className={styles.rowLabel}>{t.writeJsonSidecar}</span>
                <Switch checked={writeJsonSidecar} disabled={busy} onChange={setWriteJsonSidecar} />
              </label>

              <div className={styles.row}>
                <span className={styles.rowLabel}>{t.collision}</span>
                <Segmented
                  label={t.collision}
                  value={collision}
                  disabled={busy}
                  options={[
                    { value: 'abort', label: t.collisionAbort },
                    { value: 'overwrite', label: t.collisionOverwrite },
                  ]}
                  onChange={(v) => {
                    setCollision(v === 'overwrite' ? 'overwrite' : 'abort');
                    setSubmitError(null);
                  }}
                />
              </div>
            </div>

            <div className={styles.group}>
              <span className={styles.rowLabel}>{t.preview}</span>
              <div className={styles.seqPreview} data-testid="png-seq-preview">
                {preview.subfolder && (
                  <span className={styles.seqPreviewSub}>
                    {t.previewSubfolder(preview.subfolder)}
                  </span>
                )}
                {preview.firstFile && preview.lastFile ? (
                  <span className={styles.seqPreviewLine}>
                    {sourceMode === 'grid' && skipEmptyCells
                      ? preview.frameCount === 1
                        ? t.previewSingleMax(preview.firstFile)
                        : t.previewRangeMax(
                            preview.firstFile,
                            preview.lastFile,
                            formatCount(preview.frameCount),
                          )
                      : preview.frameCount === 1
                        ? t.previewSingle(preview.firstFile)
                        : t.previewRange(
                            preview.firstFile,
                            preview.lastFile,
                            formatCount(preview.frameCount),
                          )}
                  </span>
                ) : canExportUnknownCount ? (
                  <span className={styles.seqPreviewLine}>
                    {t.previewUnknownCount(`${preview.prefix}_${'1'.padStart(digits, '0')}.png`)}
                  </span>
                ) : (
                  <span className={styles.hint}>{t.previewEmpty}</span>
                )}
                {preview.sidecarFile && (preview.frameCount > 0 || canExportUnknownCount) && (
                  <span className={styles.seqPreviewLine}>
                    {t.previewSidecar(preview.sidecarFile)}
                  </span>
                )}
              </div>
              {preview.exceedsCap && (
                <p className={styles.error} role="alert">
                  {t.previewCapExceeded(
                    formatCount(preview.frameCount),
                    formatCount(MAX_SEQUENCE_FRAMES),
                  )}
                </p>
              )}
            </div>
          </>
        )}

        {submitError && (
          <p className={styles.error} role="alert">
            {submitError}
          </p>
        )}
      </div>

      <div className={styles.actions}>
        <Button disabled={busy} onClick={handleClose}>
          {jaA.common.cancel}
        </Button>
        <Button
          variant="primary"
          disabled={
            busy ||
            !loaded ||
            !destDir ||
            (loadError !== null && loaded === null) ||
            (!canExportUnknownCount && preview.frameCount === 0) ||
            preview.exceedsCap
          }
          onClick={() => void handleStart()}
        >
          {busy ? t.exporting : t.start}
        </Button>
      </div>
    </Dialog>
  );
}
