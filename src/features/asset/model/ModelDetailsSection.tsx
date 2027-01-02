import { useEffect, useId, useRef, useState } from 'react';

import { jaLibrary } from '../../../i18n/ja/library';
import { getModelDetails, type ModelDetailsDto } from '../../../ipc/asset';
import { isIpcError } from '../../../ipc/result';
import { onLibraryReset } from '../../../stores/libraryReset';
import { useLibraryStore } from '../../../stores/libraryStore';
import { countText } from '../describe';
import styles from './ModelViewer.module.css';

const t = jaLibrary.asset;

function linearToSrgbByte(c: number): number {
  const clamped = Math.max(0, Math.min(1, Number.isFinite(c) ? c : 0));
  const srgb = clamped <= 0.0031308 ? clamped * 12.92 : 1.055 * clamped ** (1 / 2.4) - 0.055;
  return Math.round(Math.max(0, Math.min(1, srgb)) * 255);
}

function rgbaCss(factor: readonly (number | null)[]): string {
  const r = linearToSrgbByte(factor[0] ?? 1);
  const g = linearToSrgbByte(factor[1] ?? 1);
  const b = linearToSrgbByte(factor[2] ?? 1);
  const rawA = factor[3];
  const a = Math.max(0, Math.min(1, typeof rawA === 'number' && Number.isFinite(rawA) ? rawA : 1));
  return `rgba(${r}, ${g}, ${b}, ${a.toFixed(2)})`;
}

function formatNum(value: number | null): string {
  if (typeof value !== 'number' || !Number.isFinite(value)) return '0';
  return value.toFixed(2).replace(/\.?0+$/, '') || '0';
}

function boundsText(
  min: readonly (number | null)[] | null,
  max: readonly (number | null)[] | null,
): string {
  if (
    !min ||
    !max ||
    min.length < 3 ||
    max.length < 3 ||
    min.some((v) => typeof v !== 'number' || !Number.isFinite(v)) ||
    max.some((v) => typeof v !== 'number' || !Number.isFinite(v))
  ) {
    return t.none;
  }
  const dx = Math.abs((max[0] as number) - (min[0] as number));
  const dy = Math.abs((max[1] as number) - (min[1] as number));
  const dz = Math.abs((max[2] as number) - (min[2] as number));
  if (!Number.isFinite(dx) || !Number.isFinite(dy) || !Number.isFinite(dz)) {
    return t.none;
  }
  return t.modelDetailsBoundsValue(formatNum(dx), formatNum(dy), formatNum(dz));
}

function attributesText(details: ModelDetailsDto): string {
  const parts: string[] = [];
  if (details.hasNormals) parts.push(t.modelAttrNormals);
  if (details.hasUvs) parts.push(t.modelAttrUvs);
  if (details.hasVertexColors) parts.push(t.modelAttrColors);
  return parts.length > 0 ? parts.join('・') : t.modelAttrNone;
}

type LoadState =
  { status: 'loading' } | { status: 'ready'; details: ModelDetailsDto } | { status: 'error' };

/**
 * 3D `.glb` のメッシュ・材質・アニメーション・拡張機能の詳細セクション（インスペクタ用、オンデマンド取得）。
 */
export function ModelDetailsSection({ itemId }: { itemId: number }) {
  const [expanded, setExpanded] = useState(true);
  const [state, setState] = useState<LoadState>({ status: 'loading' });
  const reqSeqRef = useRef(0);
  const bodyId = useId();
  const sessionSeq = useLibraryStore((s) => s.sessionSeq);

  useEffect(() => {
    const resetSub = onLibraryReset(() => {
      reqSeqRef.current += 1;
      setState({ status: 'loading' });
    });
    return resetSub;
  }, []);

  useEffect(() => {
    const seq = ++reqSeqRef.current;
    const activeSessionSeq = useLibraryStore.getState().sessionSeq;
    const sessionId = useLibraryStore.getState().info?.sessionId ?? null;
    let alive = true;

    getModelDetails(itemId, sessionId).then(
      (details) => {
        if (
          !alive ||
          reqSeqRef.current !== seq ||
          useLibraryStore.getState().sessionSeq !== activeSessionSeq
        ) {
          return;
        }
        setState({ status: 'ready', details });
      },
      (error: unknown) => {
        if (
          !alive ||
          reqSeqRef.current !== seq ||
          useLibraryStore.getState().sessionSeq !== activeSessionSeq ||
          isIpcError(error, 'Conflict')
        ) {
          return;
        }
        setState({ status: 'error' });
      },
    );

    return () => {
      alive = false;
    };
  }, [itemId, sessionSeq]);

  return (
    <div className={styles.detailsWrap}>
      <button
        type="button"
        className={styles.detailsToggle}
        aria-expanded={expanded}
        aria-controls={bodyId}
        onClick={() => setExpanded((prev) => !prev)}
      >
        <span>{t.modelDetailsToggle}</span>
        <span aria-hidden="true">{expanded ? '−' : '+'}</span>
      </button>

      {expanded && (
        <div id={bodyId} className={styles.detailsBody}>
          {state.status === 'loading' && <p className={styles.note}>{t.modelDetailsLoading}</p>}
          {state.status === 'error' && <p className={styles.note}>{t.modelDetailsError}</p>}
          {state.status === 'ready' && <DetailsContent details={state.details} />}
        </div>
      )}
    </div>
  );
}

function DetailsContent({ details }: { details: ModelDetailsDto }) {
  const fallbackText = details.fallbackReason
    ? (t.modelFallbackReasons[details.fallbackReason] ?? t.modelFallbackDefault)
    : t.modelFallbackDefault;

  return (
    <>
      <div className={styles.detailsGroup}>
        <h4 className={styles.groupTitle}>{t.modelDetailsGeometry}</h4>
        <dl className={styles.kv}>
          <dt>{t.vertices}</dt>
          <dd>{countText(details.vertices)}</dd>
          <dt>{t.triangles}</dt>
          <dd>{countText(details.triangles)}</dd>
          <dt>{t.modelDetailsPrimitives}</dt>
          <dd>{countText(details.primitives)}</dd>
          <dt>{t.modelDetailsNodes}</dt>
          <dd>{countText(details.nodes)}</dd>
          <dt>{t.modelDetailsTextures}</dt>
          <dd>{countText(details.textures)}</dd>
          <dt>{t.modelDetailsSkins}</dt>
          <dd>{countText(details.skins)}</dd>
          <dt>{t.modelDetailsBounds}</dt>
          <dd>{boundsText(details.boundsMin, details.boundsMax)}</dd>
          <dt>{t.modelDetailsAttributes}</dt>
          <dd>{attributesText(details)}</dd>
        </dl>
        <p className={styles.note}>
          {details.interactiveEligible
            ? t.modelDetailsInteractiveOk
            : details.fallbackReason === 'unsupported' || details.fallbackReason === 'no_geometry'
              ? t.modelDetailsInteractiveUnsupported(fallbackText)
              : t.modelDetailsInteractiveFallback(fallbackText)}
        </p>
      </div>

      {details.materialList.length > 0 && (
        <div className={styles.detailsGroup}>
          <h4 className={styles.groupTitle}>
            {t.modelDetailsMaterials(countText(details.materials))}
          </h4>
          <ul className={styles.itemList}>
            {details.materialList.map((mat, index) => {
              const alphaLabel = t.modelDetailsAlphaModes[mat.alphaMode] ?? mat.alphaMode;
              const texLabels: string[] = [];
              if (mat.hasBaseColorTexture) texLabels.push(t.modelDetailsTexBase);
              if (mat.hasNormalTexture) texLabels.push(t.modelDetailsTexNormal);
              if (mat.hasMetallicRoughnessTexture) texLabels.push(t.modelDetailsTexMr);
              return (
                <li key={index} className={styles.listRow}>
                  <div className={styles.rowHead}>
                    <span
                      className={styles.swatch}
                      style={{ backgroundColor: rgbaCss(mat.baseColorFactor) }}
                      aria-hidden="true"
                    />
                    <span className={styles.rowName}>
                      {mat.name || t.modelDetailsMaterialFallback(index + 1)}
                    </span>
                  </div>
                  <span className={styles.rowMeta}>
                    {t.modelDetailsPbr(
                      formatNum(mat.metallicFactor),
                      formatNum(mat.roughnessFactor),
                    )}
                  </span>
                  <div className={styles.tagRow}>
                    <span className={styles.tag}>{alphaLabel}</span>
                    {mat.doubleSided && (
                      <span className={styles.tag}>{t.modelDetailsDoubleSided}</span>
                    )}
                    {texLabels.map((label) => (
                      <span key={label} className={styles.tag}>
                        {label}
                      </span>
                    ))}
                  </div>
                </li>
              );
            })}
          </ul>
          {details.materialsTruncated && (
            <p className={styles.note}>
              {t.modelDetailsTruncated(
                countText(details.materialList.length),
                countText(details.materials),
              )}
            </p>
          )}
        </div>
      )}

      {details.meshList.length > 0 && (
        <div className={styles.detailsGroup}>
          <h4 className={styles.groupTitle}>{t.modelDetailsMeshes(countText(details.meshes))}</h4>
          <ul className={styles.itemList}>
            {details.meshList.map((mesh, index) => (
              <li key={index} className={styles.listRow}>
                <span className={styles.rowName}>
                  {mesh.name || t.modelDetailsMeshFallback(index + 1)}
                </span>
                <span className={styles.rowMeta}>
                  {t.modelDetailsMeshStats(
                    countText(mesh.vertices),
                    countText(mesh.triangles),
                    countText(mesh.primitives),
                  )}
                </span>
              </li>
            ))}
          </ul>
          {details.meshesTruncated && (
            <p className={styles.note}>
              {t.modelDetailsTruncated(
                countText(details.meshList.length),
                countText(details.meshes),
              )}
            </p>
          )}
        </div>
      )}

      {details.animationList.length > 0 && (
        <div className={styles.detailsGroup}>
          <h4 className={styles.groupTitle}>
            {t.modelDetailsAnimations(countText(details.animations))}
          </h4>
          <ul className={styles.itemList}>
            {details.animationList.map((anim, index) => (
              <li key={index} className={styles.listRow}>
                <span className={styles.rowName}>
                  {anim.name || t.modelDetailsAnimationFallback(index + 1)}
                </span>
                <span className={styles.rowMeta}>
                  {t.modelDetailsAnimationStats(countText(anim.channels), countText(anim.samplers))}
                </span>
              </li>
            ))}
          </ul>
          {details.animationsTruncated && (
            <p className={styles.note}>
              {t.modelDetailsTruncated(
                countText(details.animationList.length),
                countText(details.animations),
              )}
            </p>
          )}
        </div>
      )}

      {details.extensionsUsed.length > 0 && (
        <div className={styles.detailsGroup}>
          <h4 className={styles.groupTitle}>{t.modelDetailsExtensions}</h4>
          <div className={styles.tagRow}>
            {details.extensionsUsed.map((ext) => (
              <span key={ext} className={styles.tag}>
                {ext}
              </span>
            ))}
          </div>
        </div>
      )}
    </>
  );
}
