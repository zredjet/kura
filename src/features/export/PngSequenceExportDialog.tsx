import { useEffect, useId, useMemo, useRef, useState } from 'react';

import { Button } from '../../components/Button/Button';
import { Dialog } from '../../components/Dialog/Dialog';
import { Segmented } from '../../components/Segmented/Segmented';
import { Select } from '../../components/Select/Select';
import { Switch } from '../../components/Switch/Switch';
import { ja } from '../../i18n/ja';
import { type AnimDto, type AssetDto, getAnim, getAsset } from '../../ipc/asset';
import { pickExportFolder } from '../../ipc/dialogs';
import {
  exportPngSequence,
  type PngSequenceModeDto,
  type SequenceScopeDto,
  type TagFrameOrderDto,
} from '../../ipc/export';
import { getItemDetail } from '../../ipc/items';
import { revealPath } from '../../ipc/library';
import { summarizeTag } from '../../lib/asset/timeline';
import { formatCount } from '../../lib/format';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { formatTagDuration } from '../asset/AnimPlayer';
import styles from './Export.module.css';
import {
  defaultPrefixOf,
  gridTotalCells,
  MAX_SEQUENCE_FRAMES,
  previewPngSequence,
} from './pngSequencePreview';
import { closePngSequenceDialog, usePngSequenceStore } from './pngSequenceStore';

const t = ja.pngSequence;
const ta = ja.asset;

type ScopeSelectKind = 'allFrames' | 'allTags' | `tag:${string}`;
type CollisionMode = 'abort' | 'overwrite';

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * 連番 PNG 書き出しダイアログ（M29-2）。
 * アニメーション画像（Aseprite / GIF / WebP / APNG）または格子設定済みスプライトシートを、
 * 1 コマずつの可逆 PNG＋任意 JSON サイドカーとして書き出す。
 */
export function PngSequenceExportDialog() {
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
    />
  );
}

interface LoadedItem {
  title: string;
  asset: AssetDto;
  anim: AnimDto | null;
}

function SequenceDialog({
  itemId,
  initialTag,
  mountSessionSeq,
}: {
  itemId: number;
  initialTag: string | null;
  mountSessionSeq: number;
}) {
  const titleId = useId();
  const sessionSeq = useLibraryStore((s) => s.sessionSeq);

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

  // アイテム詳細・素材情報・アニメタグ情報を読み込む（key に itemId/initialTag を含めているため初回のみ初期値 null）
  useEffect(() => {
    let alive = true;
    const seq = useLibraryStore.getState().sessionSeq;
    Promise.all([getItemDetail(itemId), getAsset(itemId)])
      .then(async ([detail, asset]) => {
        if (!alive || useLibraryStore.getState().sessionSeq !== seq) return;
        let anim: AnimDto | null = null;
        if (asset.settings.grid === null && asset.effective.animated) {
          try {
            anim = await getAnim(itemId);
          } catch {
            // プレビュー帯が TooLarge でもフレーム自体の連番書き出しは可能
            anim = null;
          }
        }
        if (!alive || useLibraryStore.getState().sessionSeq !== seq) return;
        setLoaded({ title: detail.item.title, asset, anim });
        setPrefix(defaultPrefixOf(detail.item.title));
        const candidateTag = initialTag ?? asset.settings.animTag;
        if (
          asset.settings.grid === null &&
          candidateTag &&
          anim?.tags.some((x) => x.name === candidateTag)
        ) {
          setScopeKey(`tag:${candidateTag}`);
        } else {
          setScopeKey('allFrames');
        }
      })
      .catch((error: unknown) => {
        if (!alive || useLibraryStore.getState().sessionSeq !== seq) return;
        setLoadError(t.loadFailed(messageOf(error)));
      });
    return () => {
      alive = false;
    };
  }, [itemId, initialTag]);

  const sourceMode: 'animated' | 'grid' = loaded?.asset.settings.grid ? 'grid' : 'animated';
  const tags = useMemo(() => loaded?.anim?.tags ?? [], [loaded]);
  const durations = useMemo(() => loaded?.anim?.durations ?? [], [loaded]);

  const frameCount = useMemo(() => {
    if (!loaded) return 0;
    if (sourceMode === 'grid') {
      return gridTotalCells(loaded.asset.width, loaded.asset.height, loaded.asset.settings.grid);
    }
    return loaded.anim?.frameCount ?? loaded.asset.effective.frameCount ?? 0;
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
    if (!loaded || !destDir || busy || preview.frameCount === 0 || preview.exceedsCap) return;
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
        label: ja.exporting.reveal,
        run: () => {
          revealPath(result.outputDir).catch((err: unknown) =>
            notify(ja.common.failed(messageOf(err))),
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
    return t.modeAnimated(formatCount(frameCount));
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
                    {preview.frameCount === 1
                      ? t.previewSingle(preview.firstFile)
                      : t.previewRange(
                          preview.firstFile,
                          preview.lastFile,
                          formatCount(preview.frameCount),
                        )}
                  </span>
                ) : (
                  <span className={styles.hint}>{t.previewEmpty}</span>
                )}
                {preview.sidecarFile && preview.frameCount > 0 && (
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
          {ja.common.cancel}
        </Button>
        <Button
          variant="primary"
          disabled={
            busy ||
            !loaded ||
            !destDir ||
            loadError !== null ||
            preview.frameCount === 0 ||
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
