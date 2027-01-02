import { useEffect, useId, useMemo, useRef, useState } from 'react';

import { Button } from '../../../components/Button/Button';
import { Dialog } from '../../../components/Dialog/Dialog';
import { Segmented } from '../../../components/Segmented/Segmented';
import { Switch } from '../../../components/Switch/Switch';
import { editorAudio } from '../../../i18n/ja/editor/audio';
import { pickAudioReferenceFile } from '../../../ipc/dialogs';
import {
  cancelEqMatch,
  computeEqMatch,
  type EditEqMatchReferenceDto,
  type EditEqMatchResultDto,
} from '../../../ipc/edit';
import { getItems, type ItemSummaryDto, queryIds } from '../../../ipc/items';
import { notify } from '../../../stores/noticeStore';
import editorStyles from '../Editor.module.css';
import { useEditorStore } from '../editorStore';
import styles from './Audio.module.css';
import {
  addEqNode,
  applyEqMatchToNode,
  closeEqMatch,
  openedAudio,
  useAudioStore,
  useEqMatchBlocked,
} from './audioStore';
import { readEq } from './eqModel';

const tm = editorAudio.eqMatch;

type RefSourceTab = 'library' | 'file';

const SVG_W = 460;
const SVG_H = 148;
const PAD_L = 36;
const PAD_R = 12;
const PAD_T = 12;
const PAD_B = 22;
const PLOT_W = SVG_W - PAD_L - PAD_R;
const PLOT_H = SVG_H - PAD_T - PAD_B;
const DB_RANGE = 18;
const GRID_FREQS = [50, 100, 250, 500, 1_000, 2_000, 5_000, 10_000, 20_000];
const GRID_DBS = [-12, -6, 0, 6, 12];

function freqToSvgX(f: number, minF: number, maxF: number): number {
  const lo = Math.log2(Math.max(20, minF));
  const hi = Math.log2(Math.max(minF + 1, maxF));
  const t = Math.max(0, Math.min(1, (Math.log2(Math.max(20, f)) - lo) / (hi - lo)));
  return PAD_L + t * PLOT_W;
}

function dbToSvgY(db: number): number {
  const clamped = Math.max(-DB_RANGE, Math.min(DB_RANGE, db));
  const t = 0.5 - clamped / (2 * DB_RANGE);
  return PAD_T + t * PLOT_H;
}

function curvePath(
  freqs: readonly (number | null)[],
  dbs: readonly (number | null)[],
  maxF: number,
): string {
  const n = Math.min(freqs.length, dbs.length);
  if (n < 2) return '';
  const parts: string[] = [];
  for (let i = 0; i < n; i++) {
    const f = freqs[i];
    const db = dbs[i];
    if (f === null || f === undefined || db === null || db === undefined) continue;
    const x = freqToSvgX(f, 20, maxF).toFixed(1);
    const y = dbToSvgY(db).toFixed(1);
    parts.push(`${parts.length === 0 ? 'M' : 'L'}${x} ${y}`);
  }
  return parts.join(' ');
}

function fileBasename(path: string): string {
  const parts = path.split(/[/\\]/);
  return parts[parts.length - 1] || path;
}

/**
 * EQ マッチダイアログ（M34a。0 新エンジン操作、`audio.eq` v2 のバンド列へフィット）。
 * ライブラリ内音声アイテムまたは外部音声ファイルを参照し、強さ・最大バンド数・選択範囲のみ解析を調整しながら
 * 目標差分とフィット応答の SVG プレビューを確認し、1 Undo 単位で既存 `audio.eq` へ反映（または新規追加）する。
 */
export function EqMatchDialog() {
  const dialog = useAudioStore((s) => s.eqMatchDialog);
  if (!dialog) return null;
  return <EqMatchDialogBody key={dialog.node ?? 'new'} dialog={dialog} />;
}

function EqMatchDialogBody({ dialog }: { dialog: { node: number | null } }) {
  const selection = useAudioStore((s) => s.selection);
  const currentItemId = useEditorStore((s) => s.item?.id ?? null);
  const session = useEditorStore((s) => s.session);
  const headRev = useEditorStore((s) => s.status?.head ?? null);
  const blocked = useEqMatchBlocked();
  const titleId = useId();

  const hasSelection = selection !== null && selection.end > selection.start;
  const [tab, setTab] = useState<RefSourceTab>('library');
  const [search, setSearch] = useState('');
  const [itemsState, setItemsState] = useState<{
    query: string | null;
    rows: ItemSummaryDto[];
  }>({ query: null, rows: [] });
  const [selectedItemId, setSelectedItemId] = useState<number | null>(null);
  const [selectedFilePath, setSelectedFilePath] = useState<string | null>(null);
  const [strengthPct, setStrengthPct] = useState(75);
  const [maxBands, setMaxBands] = useState(10);
  const [selectionOnly, setSelectionOnly] = useState(hasSelection);
  const [retryNonce, setRetryNonce] = useState(0);

  const [matchState, setMatchState] = useState<{
    key: string;
    result: EditEqMatchResultDto | null;
    error: string | null;
  } | null>(null);
  const reqGen = useRef(0);
  const activeSession = session ?? openedAudio()?.ctx.session() ?? null;

  // ダイアログ閉鎖・セッション切替・アンマウント時に進行中の Rust 側 EQ マッチ解析を即時中止する
  useEffect(() => {
    return () => {
      if (activeSession) void cancelEqMatch(activeSession).catch(() => undefined);
    };
  }, [activeSession]);

  const handleClose = () => {
    if (activeSession) void cancelEqMatch(activeSession).catch(() => undefined);
    closeEqMatch();
  };

  const effectiveSelectionOnly = hasSelection && selectionOnly;
  const trimmedSearch = search.trim();
  const libraryQuery = trimmedSearch ? `type:audio ${trimmedSearch}` : 'type:audio';
  const loadingItems = tab === 'library' && itemsState.query !== libraryQuery;
  const items = itemsState.rows;

  // ライブラリ内音声アイテムの検索・読み込み
  useEffect(() => {
    if (tab !== 'library') return;
    let alive = true;
    const timer = setTimeout(() => {
      queryIds({ kind: 'all' }, { query: libraryQuery, sort: { key: 'name', desc: false } })
        .then((list) => {
          const ids = Array.from(list.ids)
            .filter((id) => id !== currentItemId)
            .slice(0, 60);
          if (ids.length === 0) return [] as ItemSummaryDto[];
          return getItems(ids);
        })
        .then((rows) => {
          if (!alive) return;
          setItemsState({ query: libraryQuery, rows: rows.filter((r) => r.kind === 'audio') });
        })
        .catch(() => {
          if (!alive) return;
          setItemsState({ query: libraryQuery, rows: [] });
        });
    }, 120);
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [tab, libraryQuery, currentItemId]);

  const reference: EditEqMatchReferenceDto | null = useMemo(() => {
    if (tab === 'library') {
      return selectedItemId === null ? null : { type: 'item', itemId: String(selectedItemId) };
    }
    return selectedFilePath ? { type: 'file', path: selectedFilePath } : null;
  }, [tab, selectedItemId, selectedFilePath]);

  const rangeStart = effectiveSelectionOnly && selection ? selection.start : null;
  const rangeEnd = effectiveSelectionOnly && selection ? selection.end : null;
  const requestKey =
    reference && activeSession
      ? JSON.stringify([
          activeSession,
          headRev,
          dialog.node,
          reference,
          strengthPct,
          maxBands,
          rangeStart,
          rangeEnd,
          retryNonce,
        ])
      : null;

  // リファレンス・スライダー・範囲・セッション・headRev 変更時にデバウンスしてライブ解析
  useEffect(() => {
    if (!reference || !requestKey || !activeSession) return;
    const gen = ++reqGen.current;
    const capturedSession = activeSession;
    const timer = setTimeout(() => {
      computeEqMatch(capturedSession, {
        nodeId: dialog.node,
        reference,
        strength: strengthPct / 100,
        maxBands,
        maxGainDb: 18,
        range:
          rangeStart !== null && rangeEnd !== null ? { start: rangeStart, end: rangeEnd } : null,
      })
        .then((res) => {
          if (gen !== reqGen.current) return;
          const liveSession = openedAudio()?.ctx.session() ?? useEditorStore.getState().session;
          if (liveSession !== capturedSession) return;
          const curHead = useEditorStore.getState().status?.head ?? null;
          if (curHead !== null && res.headRev !== undefined && curHead !== res.headRev) return;
          setMatchState({ key: requestKey, result: res, error: null });
        })
        .catch((err: unknown) => {
          if (gen !== reqGen.current) return;
          const liveSession = openedAudio()?.ctx.session() ?? useEditorStore.getState().session;
          if (liveSession !== capturedSession) return;
          setMatchState({
            key: requestKey,
            result: null,
            error: err instanceof Error ? err.message : tm.computeFailed,
          });
        });
    }, 140);
    return () => clearTimeout(timer);
  }, [
    activeSession,
    headRev,
    dialog.node,
    reference,
    requestKey,
    strengthPct,
    maxBands,
    rangeStart,
    rangeEnd,
    retryNonce,
  ]);

  const matched = requestKey !== null && matchState?.key === requestKey ? matchState : null;
  const computing = requestKey !== null && matched === null;
  const result = matched?.result ?? null;
  const error = matched?.error ?? null;

  const maxF = result ? Math.max(200, Math.min(24_000, result.targetRate / 2)) : 24_000;
  const diffPath = result ? curvePath(result.freqsHz, result.diffDb, maxF) : '';
  const fittedPath = result ? curvePath(result.freqsHz, result.fittedDb, maxF) : '';
  const resultFresh =
    result !== null &&
    (headRev === null || result.headRev === undefined || result.headRev === headRev);
  const canApply = !blocked && !computing && resultFresh && result.bands.length > 0;

  const handlePickFile = async () => {
    const picked = await pickAudioReferenceFile(tm.pickFileTitle, tm.pickFileFilter);
    if (picked) setSelectedFilePath(picked);
  };

  const handleApply = () => {
    if (blocked || !result || result.bands.length === 0) return;
    const liveSession = openedAudio()?.ctx.session() ?? useEditorStore.getState().session;
    const curHead = useEditorStore.getState().status?.head ?? null;
    if (
      (activeSession !== null && liveSession !== activeSession) ||
      (curHead !== null && result.headRev !== undefined && curHead !== result.headRev)
    ) {
      notify(tm.staleNotice);
      setRetryNonce((n) => n + 1);
      return;
    }
    const bands = readEq({ bands: result.bands }).bands;
    if (bands.length === 0) return;
    let applied: boolean;
    if (dialog.node !== null) {
      const targetNode = useEditorStore.getState().doc.nodes[dialog.node];
      if (!targetNode || targetNode.op !== 'audio.eq') {
        notify(tm.applyFailed);
        return;
      }
      applied = applyEqMatchToNode(dialog.node, bands);
    } else {
      applied = addEqNode(bands);
    }
    if (!applied) {
      notify(tm.applyFailed);
      return;
    }
    notify(tm.appliedNotice(bands.length));
    closeEqMatch();
  };

  return (
    <Dialog labelledBy={titleId} onClose={handleClose} size="md">
      <h2 id={titleId} className={editorStyles.sheetTitle}>
        {tm.title}
      </h2>

      <div className={styles.eqMatchBody}>
        <div className={styles.eqMatchSection}>
          <span className={styles.eqMatchLabel}>{tm.sourceLabel}</span>
          <Segmented
            label={tm.sourceLabel}
            value={tab}
            options={[
              { value: 'library', label: tm.tabLibrary },
              { value: 'file', label: tm.tabFile },
            ]}
            onChange={(v) => setTab(v as RefSourceTab)}
          />

          {tab === 'library' ? (
            <div className={styles.eqMatchPicker}>
              <input
                type="search"
                className={styles.eqMatchSearch}
                placeholder={tm.searchPlaceholder}
                aria-label={tm.searchPlaceholder}
                value={search}
                onChange={(e) => setSearch(e.target.value)}
              />
              <div className={styles.eqMatchList} role="listbox" aria-label={tm.tabLibrary}>
                {loadingItems ? (
                  <p className={styles.eqMatchEmpty}>{tm.libraryLoading}</p>
                ) : items.length === 0 ? (
                  <p className={styles.eqMatchEmpty}>{tm.libraryEmpty}</p>
                ) : (
                  items.map((item) => {
                    const active = item.id === selectedItemId;
                    return (
                      <button
                        key={item.id}
                        type="button"
                        role="option"
                        aria-selected={active}
                        className={styles.eqMatchItem}
                        onClick={() => setSelectedItemId(item.id)}
                      >
                        <span className={styles.eqMatchItemTitle}>{item.title}</span>
                        <span className={styles.eqMatchItemMeta}>{item.ext.toUpperCase()}</span>
                      </button>
                    );
                  })
                )}
              </div>
            </div>
          ) : (
            <div className={styles.eqMatchFileRow}>
              <Button variant="secondary" onClick={() => void handlePickFile()}>
                {tm.pickFile}
              </Button>
              <span className={styles.eqMatchFileName} title={selectedFilePath ?? undefined}>
                {selectedFilePath ? fileBasename(selectedFilePath) : tm.noFileSelected}
              </span>
            </div>
          )}
        </div>

        <div className={styles.eqMatchControls}>
          <label className={styles.eqMatchSliderRow}>
            <span className={styles.eqMatchLabel}>{tm.strength}</span>
            <input
              type="range"
              min={0}
              max={100}
              step={1}
              value={strengthPct}
              aria-label={tm.strength}
              onChange={(e) => setStrengthPct(Number(e.target.value))}
            />
            <span className={styles.eqMatchValue}>{strengthPct}%</span>
          </label>
          <label className={styles.eqMatchSliderRow}>
            <span className={styles.eqMatchLabel}>{tm.maxBands}</span>
            <input
              type="range"
              min={4}
              max={16}
              step={1}
              value={maxBands}
              aria-label={tm.maxBands}
              onChange={(e) => setMaxBands(Number(e.target.value))}
            />
            <span className={styles.eqMatchValue}>{maxBands}</span>
          </label>
          {hasSelection && (
            <label className={editorStyles.switchLabel}>
              <Switch checked={selectionOnly} onChange={setSelectionOnly} />
              {tm.selectionOnly}
            </label>
          )}
        </div>

        <div className={styles.eqMatchPreviewWrap}>
          <svg
            className={styles.eqMatchSvg}
            viewBox={`0 0 ${SVG_W} ${SVG_H}`}
            role="img"
            aria-label={tm.previewLabel}
          >
            {GRID_DBS.map((db) => {
              const y = dbToSvgY(db);
              return (
                <g key={db}>
                  <line
                    x1={PAD_L}
                    x2={SVG_W - PAD_R}
                    y1={y}
                    y2={y}
                    className={db === 0 ? styles.eqMatchGridZero : styles.eqMatchGrid}
                  />
                  <text x={PAD_L - 4} y={y + 3} textAnchor="end" className={styles.eqMatchAxis}>
                    {db > 0 ? `+${db}` : db < 0 ? `−${Math.abs(db)}` : '0'}
                  </text>
                </g>
              );
            })}
            {GRID_FREQS.filter((f) => f <= maxF).map((f) => {
              const x = freqToSvgX(f, 20, maxF);
              return (
                <g key={f}>
                  <line
                    x1={x}
                    x2={x}
                    y1={PAD_T}
                    y2={SVG_H - PAD_B}
                    className={styles.eqMatchGrid}
                  />
                  <text x={x} y={SVG_H - 6} textAnchor="middle" className={styles.eqMatchAxis}>
                    {f >= 1000 ? `${f / 1000}k` : String(f)}
                  </text>
                </g>
              );
            })}
            {diffPath && <path d={diffPath} className={styles.eqMatchDiffPath} />}
            {fittedPath && <path d={fittedPath} className={styles.eqMatchFittedPath} />}
          </svg>

          <div className={styles.eqMatchPreviewFooter}>
            <div className={styles.eqMatchLegend}>
              <span className={styles.eqMatchLegendItem}>
                <span className={styles.eqMatchLegendDiff} aria-hidden="true" />
                {tm.legendDiff}
              </span>
              <span className={styles.eqMatchLegendItem}>
                <span className={styles.eqMatchLegendFitted} aria-hidden="true" />
                {tm.legendFitted}
              </span>
            </div>
            <div className={styles.eqMatchStatus}>
              {computing && <span>{tm.computing}</span>}
              {!computing && error && (
                <>
                  <span className={styles.eqMatchError}>{error}</span>{' '}
                  <button
                    type="button"
                    className={editorStyles.pill}
                    data-eq-match-retry=""
                    onClick={() => setRetryNonce((n) => n + 1)}
                  >
                    {tm.retry}
                  </button>
                </>
              )}
              {!computing && !error && result?.warning && (
                <span className={styles.eqMatchWarning}>{result.warning}</span>
              )}
              {!computing && !error && result && !result.warning && (
                <span>
                  {tm.bandsSummary(result.bands.length, result.activeBandCount)} ·{' '}
                  {tm.ratesSummary(result.targetRate, result.referenceRate)}
                </span>
              )}
              {!computing && !error && !result && <span>{tm.emptyHint}</span>}
            </div>
          </div>
        </div>
      </div>

      <footer className={editorStyles.sheetActions}>
        <Button variant="secondary" onClick={handleClose}>
          {tm.cancel}
        </Button>
        <Button variant="primary" disabled={!canApply} onClick={handleApply}>
          {tm.apply}
        </Button>
      </footer>
    </Dialog>
  );
}
