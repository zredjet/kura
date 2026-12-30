import { useEffect, useMemo, useState } from 'react';

import { Button } from '../../components/Button/Button';
import { ImageIcon } from '../../components/icons/ImageIcon';
import { MusicIcon } from '../../components/icons/MusicIcon';
import { PlusIcon } from '../../components/icons/PlusIcon';
import { Segmented } from '../../components/Segmented/Segmented';
import { ja } from '../../i18n/ja';
import {
  importStarterRecipe,
  listStarterRecipes,
  type StarterMediaKindDto,
  type StarterRecipeMetaDto,
} from '../../ipc/recipes';
import { isIpcError } from '../../ipc/result';
import { formatCount } from '../../lib/format';
import { notify } from '../../stores/noticeStore';
import { refreshRecipes } from './recipeActions';
import { useRecipeStore } from './recipeStore';
import styles from './StarterRecipesView.module.css';

const t = ja.recipes.starters;

type MediaFilter = 'all' | StarterMediaKindDto;

/**
 * 組み込みスターターレシピ集（M27 段 3）：
 * マイレシピが 0 件でもサイドバーの「レシピ → スターター集」から開け、
 * 画像・音声の 7 種の組み込みレシピを 1 クリックでマイレシピへ追加できる。
 */
export function StarterRecipesView() {
  const myRecipesCount = useRecipeStore((s) => s.list.length);
  const [starters, setStarters] = useState<StarterRecipeMetaDto[] | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [filter, setFilter] = useState<MediaFilter>('all');
  const [importingId, setImportingId] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    listStarterRecipes()
      .then((list) => {
        if (!alive) return;
        setStarters(list);
        setLoadFailed(false);
      })
      .catch(() => {
        if (!alive) return;
        setLoadFailed(true);
      });
    return () => {
      alive = false;
    };
  }, []);

  const visible = useMemo(() => {
    if (!starters) return [];
    if (filter === 'all') return starters;
    return starters.filter((s) => s.mediaKind === filter);
  }, [starters, filter]);

  const handleImport = async (starter: StarterRecipeMetaDto) => {
    if (importingId !== null) return;
    setImportingId(starter.id);
    try {
      const added = await importStarterRecipe(starter.id);
      await refreshRecipes();
      notify(t.added(added.name));
    } catch (error) {
      notify(t.addFailed(isIpcError(error) ? error.message : String(error)));
    } finally {
      setImportingId(null);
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
          <p className={styles.error} role="alert">
            {t.loadFailed}
          </p>
        )}
        {visible.length > 0 && (
          <ul className={styles.grid}>
            {visible.map((starter) => {
              const isAudio = starter.mediaKind === 'audio';
              const busy = importingId === starter.id;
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
                    <p className={styles.opsLine}>{starter.opsSummary}</p>
                    {starter.note && <p className={styles.note}>{starter.note}</p>}
                  </div>
                  <div className={styles.cardFooter}>
                    <Button
                      variant="primary"
                      size="sm"
                      disabled={importingId !== null}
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
