import { useCallback, useEffect, useMemo, useRef, useState } from 'react';

import { Button } from '../../components/Button/Button';
import { ImageIcon } from '../../components/icons/ImageIcon';
import { MusicIcon } from '../../components/icons/MusicIcon';
import { PlusIcon } from '../../components/icons/PlusIcon';
import { Segmented } from '../../components/Segmented/Segmented';
import { recipes } from '../../i18n/ja/workflows/recipes';
import {
  importStarterRecipe,
  listStarterRecipes,
  type StarterMediaKindDto,
  type StarterRecipeMetaDto,
} from '../../ipc/recipes';
import { isIpcError } from '../../ipc/result';
import { formatCount } from '../../lib/format';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { refreshRecipes } from './recipeActions';
import { useRecipeStore } from './recipeStore';
import styles from './StarterRecipesView.module.css';

const t = recipes.starters;

type MediaFilter = 'all' | StarterMediaKindDto;

/**
 * 組み込みスターターレシピ集（M27 段 3）：
 * マイレシピが 0 件でもサイドバーの「レシピ → スターター集」から開け、
 * 画像・音声の 7 種の組み込みレシピを 1 クリックでマイレシピへ追加できる。
 */
export function StarterRecipesView() {
  const myRecipesCount = useRecipeStore((s) => s.list.length);
  const currentSessionSeq = useLibraryStore((s) => s.sessionSeq);
  const [starters, setStarters] = useState<StarterRecipeMetaDto[] | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [filter, setFilter] = useState<MediaFilter>('all');
  const [importing, setImporting] = useState<{ id: string; sessionSeq: number } | null>(null);
  const aliveRef = useRef(true);
  const importingRef = useRef<{ seq: number; sessionSeq: number } | null>(null);
  const importSeqRef = useRef(0);
  const loadSeqRef = useRef(0);

  const fetchStarters = useCallback(() => {
    const seq = ++loadSeqRef.current;
    listStarterRecipes()
      .then((list) => {
        if (!aliveRef.current || loadSeqRef.current !== seq) return;
        setStarters(list);
        setLoadFailed(false);
      })
      .catch(() => {
        if (!aliveRef.current || loadSeqRef.current !== seq) return;
        setLoadFailed(true);
      });
  }, []);

  const handleRetryLoad = useCallback(() => {
    setLoadFailed(false);
    fetchStarters();
  }, [fetchStarters]);

  useEffect(() => {
    aliveRef.current = true;
    fetchStarters();
    return () => {
      aliveRef.current = false;
    };
  }, [fetchStarters]);

  const activeImportingId = importing?.sessionSeq === currentSessionSeq ? importing.id : null;

  const visible = useMemo(() => {
    if (!starters) return [];
    if (filter === 'all') return starters;
    return starters.filter((s) => s.mediaKind === filter);
  }, [starters, filter]);

  const handleImport = async (starter: StarterRecipeMetaDto) => {
    const libState = useLibraryStore.getState();
    const sessionId = libState.info?.sessionId;
    const sessionSeq = libState.sessionSeq;
    if (libState.status !== 'open' || sessionId == null) return;
    if (importingRef.current?.sessionSeq === sessionSeq) return;

    const reqSeq = ++importSeqRef.current;
    importingRef.current = { seq: reqSeq, sessionSeq };
    setImporting({ id: starter.id, sessionSeq });
    try {
      const added = await importStarterRecipe(starter.id, sessionId);
      if (
        !aliveRef.current ||
        importSeqRef.current !== reqSeq ||
        useLibraryStore.getState().sessionSeq !== sessionSeq
      ) {
        return;
      }
      await refreshRecipes();
      if (
        !aliveRef.current ||
        importSeqRef.current !== reqSeq ||
        useLibraryStore.getState().sessionSeq !== sessionSeq
      ) {
        return;
      }
      notify(t.added(added.name));
    } catch (error) {
      if (
        !aliveRef.current ||
        importSeqRef.current !== reqSeq ||
        useLibraryStore.getState().sessionSeq !== sessionSeq
      ) {
        return;
      }
      notify(t.addFailed(isIpcError(error) ? error.message : String(error)));
    } finally {
      if (importingRef.current?.seq === reqSeq) {
        importingRef.current = null;
      }
      if (aliveRef.current && importSeqRef.current === reqSeq) {
        setImporting(null);
      }
    }
  };

  return (
    <div className={styles.view}>
      <header className={styles.head}>
        <div className={styles.heading}>
          <h1 className={styles.title}>{t.title}</h1>
          <span className={styles.summary}>
            {starters ? t.count(formatCount(starters.length)) : ''}
          </span>
        </div>
        <Segmented
          label={t.filterLabel}
          value={filter}
          options={[
            { value: 'all', label: t.filterAll },
            { value: 'image', label: t.filterImage },
            { value: 'audio', label: t.filterAudio },
          ]}
          onChange={(v) => setFilter(v as MediaFilter)}
        />
      </header>
      <div
        className={styles.scroll}
        aria-busy={starters === null && !loadFailed ? 'true' : undefined}
      >
        <p className={styles.intro}>{t.subtitle}</p>
        {myRecipesCount === 0 && <p className={styles.emptyHint}>{t.emptyHint}</p>}
        {loadFailed && (
          <div className={styles.error} role="alert">
            <span>{t.loadFailed}</span>
            <Button variant="secondary" size="sm" onClick={handleRetryLoad}>
              {t.retry}
            </Button>
          </div>
        )}
        {visible.length > 0 && (
          <ul className={styles.grid}>
            {visible.map((starter) => {
              const isAudio = starter.mediaKind === 'audio';
              const busy = activeImportingId === starter.id;
              return (
                <li key={starter.id} className={styles.card}>
                  <div className={styles.cardBody}>
                    <div className={styles.cardTop}>
                      <h2 className={styles.cardTitle}>{starter.name}</h2>
                      <span className={styles.mediaBadge}>
                        {isAudio ? (
                          <MusicIcon size={12} strokeWidth={1.8} />
                        ) : (
                          <ImageIcon size={12} strokeWidth={1.8} />
                        )}
                        {isAudio ? t.mediaAudio : t.mediaImage}
                      </span>
                    </div>
                    <p className={styles.cardDesc}>{starter.description}</p>
                    {(starter.mlInputs.length > 0 || starter.preSteps.length > 0) && (
                      <div className={styles.metaBadges}>
                        {starter.mlInputs.map((m) => (
                          <span key={m.slot} className={styles.featureBadge}>
                            {recipes.mlBadge(m.generator)}
                          </span>
                        ))}
                        {starter.preSteps.map((p, idx) =>
                          p.type === 'audioTrimSilence' ? (
                            <span key={`pre-${idx}`} className={styles.featureBadge}>
                              {recipes.preStepSilenceBadge}
                            </span>
                          ) : null,
                        )}
                      </div>
                    )}
                    <p className={styles.opsLine}>{starter.opsSummary}</p>
                    {starter.note && <p className={styles.note}>{starter.note}</p>}
                  </div>
                  <div className={styles.cardFooter}>
                    <Button
                      variant="primary"
                      size="sm"
                      disabled={activeImportingId !== null}
                      onClick={() => void handleImport(starter)}
                    >
                      <PlusIcon size={14} strokeWidth={2} />
                      {busy ? t.adding : t.add}
                    </Button>
                  </div>
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </div>
  );
}
