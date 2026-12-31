import {
  type ComponentType,
  Fragment,
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from 'react';

import { ChevronDownIcon } from '../../components/icons/ChevronDownIcon';
import { ChevronRightIcon } from '../../components/icons/ChevronRightIcon';
import { ChevronUpIcon } from '../../components/icons/ChevronUpIcon';
import { CloseIcon } from '../../components/icons/CloseIcon';
import { ResetIcon } from '../../components/icons/ResetIcon';
import { WarningIcon } from '../../components/icons/WarningIcon';
import { Select } from '../../components/Select/Select';
import { Switch } from '../../components/Switch/Switch';
import { ja } from '../../i18n/ja';
import type { EditColorSpaceDto, EditNodeDto, JsonValue, OpDescriptor } from '../../ipc/edit';
import { getItemDetail } from '../../ipc/items';
import { AddOpPopover } from './AddOpPopover';
import {
  type BackboneUnit,
  findUnitForNode,
  parseBackboneUnits,
  unitDisplayName,
  unitSummary,
} from './backboneUnits';
import editorStyles from './Editor.module.css';
import styles from './OpsPanel.module.css';
import {
  moveNode,
  moveNodeTo,
  originalFormatOf,
  removeNode,
  resetNodeParams,
  selectNode,
  setNodeEnabled,
  setOutputFormat,
  useEditorStore,
} from './editorStore';
import { formatUnavailableText, outputChoice, unavailableNote, unavailableRow } from './formats';
import { formatsFor } from './kindTraits';
import {
  editableSpec,
  hasLaterPaint,
  opName,
  opSpec,
  paramsOf,
  type ParamValues,
  paramValue,
  visibleParams,
} from './opsCatalog';
import { issueText, ParamField } from './ParamFields';
import { registerParamDrag, unregisterParamDrag } from './paramSend';

const t = ja.editor;

/** 実行時の画像寸法・音声長さに依存するため静的既定値リセットを出さない操作。 */
const NO_RESET_OPS: ReadonlySet<string> = new Set([
  'image.crop',
  'image.canvas',
  'image.resize',
  'paint.actions',
  'audio.trim',
  'audio.set_loop',
  'audio.loop_crossfade',
  'audio.band_edit',
]);

/** ドラッグ並べ替えを開始する縦移動しきい値（px）。 */
const DRAG_THRESHOLD = 4;

/** 形式の名前。 */
function formatName(format: string | null | undefined): string {
  return format ? (t.formats[format] ?? format.toUpperCase()) : '';
}

/** JSON 値の再帰同値比較（浮動小数点は 1e-9 まで許容）。 */
function jsonEqual(a: JsonValue | undefined, b: JsonValue | undefined): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a === 'number' && typeof b === 'number') return Math.abs(a - b) <= 1e-9;
  if (a === null || b === null || typeof a !== 'object' || typeof b !== 'object') return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    return (
      Array.isArray(a) &&
      Array.isArray(b) &&
      a.length === b.length &&
      a.every((v, i) => jsonEqual(v, b[i]))
    );
  }
  const ka = Object.keys(a);
  const kb = Object.keys(b);
  if (ka.length !== kb.length) return false;
  return ka.every((k) => Object.prototype.hasOwnProperty.call(b, k) && jsonEqual(a[k], b[k]));
}

/** このノードが既定値から変化しており、1 操作でリセット可能か。 */
function isNodeResettable(
  node: EditNodeDto,
  desc: OpDescriptor | null,
  params: ParamValues,
): boolean {
  if (!desc || node.log || NO_RESET_OPS.has(node.op)) return false;
  return desc.schema.params.some(
    (spec) => !spec.hidden && !jsonEqual(paramValue(params, spec), spec.default),
  );
}

/** 引数の欄の既定値に使う大きさ（画像は今の出力の大きさ）。 */
type ParamSize = { w: number; h: number } | null;

/**
 * サンプルの引数を時間の欄にするためのノードごとのレートと長さ（音声。ノードの入力 0 のもの。分からなければ null で数の欄）。
 */
export interface ParamTime {
  rate(node: number): number | null;
  frames(node: number): number | null;
}

/**
 * 引数の欄の差し込み（種類のモジュールが渡す。カーネルは画像・音声のストアを読まない）：
 * - `eqBands` / `sidechain` / `hidden` / `note` / `header` / `headerAfter`：汎用 `ParamField` への差し込み
 * - `hasCustomBody` / `customBody`：画像の 6 種専用調整・回転部品のように本体全体を置き換える差し込み（M19 段 7）
 */
export interface ParamFieldOverrides {
  eqBands?: ComponentType<{ node: number }>;
  bandRegions?: ComponentType<{ node: number }>;
  sidechain?: ComponentType<{ node: number }>;
  hidden?(op: string, key: string): boolean;
  note?: ComponentType<{ node: number; op: string; param: string }>;
  header?: ComponentType<{ node: number; op: string }>;
  headerAfter?(op: string): string | null;
  hasCustomBody?(op: string): boolean;
  customBody?: ComponentType<{ node: EditNodeDto }>;
}

/**
 * 単一操作ノードの調整本体（リセット行・専用部品または汎用 `ParamField`・指摘・後ろ描画注記）。
 * `OpsPanel` のインライン展開と M22 案 L4 フローティング・ガラス編集パネルの両方から共有する。
 */
export function OpParamBody({
  node,
  repId = node.id,
  disabled = !node.enabled,
  locked = false,
  size,
  time,
  fields,
  colorSpace,
  nodeNote,
  footer,
}: {
  node: EditNodeDto;
  /** 後ろの描画検査（`hasLaterPaint`）に使う代表ノード ID（メインチェーン合流ノード）。 */
  repId?: number;
  disabled?: boolean;
  /** ロック済みレイヤー（またはロック親グループ配下）の編集保護（M22 段 6 M1）。 */
  locked?: boolean;
  size: ParamSize;
  time?: ParamTime;
  fields?: ParamFieldOverrides;
  colorSpace: EditColorSpaceDto;
  nodeNote?: ReactNode;
  footer?: ReactNode;
}) {
  const doc = useEditorStore((s) => s.doc);
  const issues = useEditorStore((s) => s.issues);
  const warnings = useEditorStore((s) => s.warnings);
  // 値を変えずに今のバージョンへ移せる古いバージョン（`audio.eq` v1 など）は今のバージョンの欄で直す（触ると今のバージョンに上がる）
  const desc = editableSpec(node.op, node.v);
  const latest = opSpec(node.op);
  const params = paramsOf(node);
  const all = [...issues, ...warnings];
  const shownKeys = new Set<string>();
  const canReset = isNodeResettable(node, desc, params);
  const name = opName(node.op);

  let body: ReactNode;
  if (!desc) {
    body = <p className={styles.opsHint}>{latest ? t.legacyOp : t.unknownOp}</p>;
  } else if (fields?.hasCustomBody?.(node.op) && fields.customBody) {
    const CustomBody = fields.customBody;
    body = <CustomBody key={node.id} node={node} />;
  } else {
    const shownParams = visibleParams(desc, params);
    const keep = (spec: (typeof shownParams.basic)[number]) => !fields?.hidden?.(node.op, spec.key);
    const basic = shownParams.basic.filter(keep);
    const advanced = shownParams.advanced.filter(keep);
    for (const spec of basic) shownKeys.add(spec.key);
    for (const spec of advanced) shownKeys.add(spec.key);
    const EqBands = fields?.eqBands;
    const BandRegions = fields?.bandRegions;
    const Sidechain = fields?.sidechain;
    const Note = fields?.note;
    const Header = fields?.header;
    const headerAfter = fields?.headerAfter?.(node.op) ?? null;
    // ノードと引数で key する（別のノードを選んだら欄を作り直し、前のノードの手元の値を持ち越さない）
    const bare = (spec: (typeof basic)[number]) =>
      spec.kind.type === 'eqBands' && node.op === 'audio.eq' && EqBands ? (
        <EqBands key={`${node.id}:${spec.key}`} node={node.id} />
      ) : spec.kind.type === 'bandRegions' && node.op === 'audio.band_edit' && BandRegions ? (
        <BandRegions key={`${node.id}:${spec.key}`} node={node.id} />
      ) : spec.key === 'sidechain' && node.op === 'audio.compress' && Sidechain ? (
        <Sidechain key={`${node.id}:${spec.key}`} node={node.id} />
      ) : (
        <ParamField
          key={`${node.id}:${spec.key}`}
          node={node.id}
          op={node.op}
          spec={spec}
          value={paramValue(params, spec)}
          issues={all}
          size={size}
          count={node.log?.field === spec.key ? node.log.count : null}
          time={time ? { rate: time.rate(node.id), frames: time.frames(node.id) } : undefined}
          colorSpace={colorSpace}
        />
      );
    const header = Header ? <Header key={`${node.id}:header`} node={node.id} op={node.op} /> : null;
    const headerPlaced = headerAfter !== null && basic.some((spec) => spec.key === headerAfter);
    const field = (spec: (typeof basic)[number]) =>
      Note || (header && spec.key === headerAfter) ? (
        <Fragment key={`${node.id}:${spec.key}`}>
          {bare(spec)}
          {Note && <Note node={node.id} op={node.op} param={spec.key} />}
          {spec.key === headerAfter && header}
        </Fragment>
      ) : (
        bare(spec)
      );
    body =
      basic.length + advanced.length === 0 ? (
        footer ? null : (
          <p className={styles.opsHint}>{t.noParams}</p>
        )
      ) : (
        <>
          {!headerPlaced && header}
          {basic.map(field)}
          {advanced.length > 0 && (
            <details className={styles.advanced}>
              <summary>{t.advanced}</summary>
              {advanced.map(field)}
            </details>
          )}
        </>
      );
  }

  // 指摘のうち、引数を指さないもの・今画面に出ていない引数（`hidden`・条件隠し・専用部品の引数）を指すもの
  const nodeIssues = issues.filter(
    (i) => i.node === node.id && (i.param === null || !shownKeys.has(i.param)),
  );
  const showBar = disabled || locked || canReset;

  return (
    <>
      {showBar && (
        <div className={styles.opBodyBar}>
          <span className={styles.opBodyBadges}>
            {locked && <span className={editorStyles.badge}>{t.layers.lockedBadge}</span>}
            {disabled && <span className={editorStyles.badge}>{t.disabledOp}</span>}
          </span>
          {canReset && (
            <button
              type="button"
              className={editorStyles.resetBtn}
              aria-label={t.resetOpLabel(name)}
              disabled={locked}
              onClick={() => {
                if (!locked) resetNodeParams(node.id);
              }}
            >
              <ResetIcon size={12} strokeWidth={2} />
              <span>{t.resetOp}</span>
            </button>
          )}
        </div>
      )}
      {locked ? (
        <fieldset disabled inert className={editorStyles.lockedFieldset} aria-disabled="true">
          {body}
          {footer}
        </fieldset>
      ) : (
        <>
          {body}
          {footer}
        </>
      )}
      {nodeNote}
      {nodeIssues.map((issue, i) => (
        <p key={i} className={editorStyles.paramIssue} role="alert">
          {issueText(issue)}
        </p>
      ))}
      {node.op !== 'paint.actions' && hasLaterPaint(doc, repId) && (
        <p className={editorStyles.note}>{t.laterPaint}</p>
      )}
    </>
  );
}

/** 展開中ノードのインライン本体（`.opBody`）。重複見出し `<h3>` を置かず、タブ・リセット行・引数・注記・警告を収める。 */
function OpInlineBody({
  unit,
  repNode,
  node,
  size,
  time,
  fields,
  colorSpace,
  nodeNote,
  activeTab,
  onSelectTab,
  maskPane,
  adjustFooter,
  hidden = false,
}: {
  unit: BackboneUnit;
  repNode: EditNodeDto;
  node: EditNodeDto;
  size: ParamSize;
  time?: ParamTime;
  fields?: ParamFieldOverrides;
  colorSpace: EditColorSpaceDto;
  nodeNote?: ReactNode;
  activeTab: 'adjust' | 'mask';
  onSelectTab: (tab: 'adjust' | 'mask') => void;
  maskPane?: ReactNode;
  adjustFooter?: ReactNode;
  hidden?: boolean;
}) {
  const tabsId = useId();
  const adjustTabRef = useRef<HTMLButtonElement>(null);
  const maskTabRef = useRef<HTMLButtonElement>(null);
  const name = opName(node.op);
  const showMaskTabs = unit.hasMask && maskPane !== undefined && maskPane !== null;
  const tab = showMaskTabs ? activeTab : 'adjust';
  const isDisabled = !repNode.enabled || !node.enabled;
  const adjustTabId = `${tabsId}-adjust`;
  const maskTabId = `${tabsId}-mask`;
  const panelId = `${tabsId}-panel`;

  const onTabKeyDown = (e: ReactKeyboardEvent<HTMLButtonElement>) => {
    let next: 'adjust' | 'mask' | null = null;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
      next = tab === 'adjust' ? 'mask' : 'adjust';
    } else if (e.key === 'Home') {
      next = 'adjust';
    } else if (e.key === 'End') {
      next = 'mask';
    }
    if (!next) return;
    e.preventDefault();
    e.stopPropagation();
    onSelectTab(next);
    (next === 'adjust' ? adjustTabRef : maskTabRef).current?.focus();
  };

  const tabContent =
    tab === 'mask' ? (
      <>
        {isDisabled && (
          <div className={styles.opBodyBar}>
            <span className={styles.opBodyBadges}>
              <span className={editorStyles.badge}>{t.disabledOp}</span>
            </span>
          </div>
        )}
        {maskPane}
      </>
    ) : (
      <OpParamBody
        node={node}
        repId={unit.repId}
        disabled={isDisabled}
        size={size}
        time={time}
        fields={fields}
        colorSpace={colorSpace}
        nodeNote={nodeNote}
        footer={adjustFooter}
      />
    );

  return (
    <section className={styles.opBody} data-op-body="" aria-label={name} hidden={hidden}>
      {showMaskTabs && (
        <div
          className={editorStyles.segFull}
          role="tablist"
          aria-label={t.selection.tabsLabel}
          data-key-owner="true"
        >
          <button
            ref={adjustTabRef}
            id={adjustTabId}
            type="button"
            role="tab"
            aria-selected={tab === 'adjust'}
            aria-controls={panelId}
            tabIndex={tab === 'adjust' ? 0 : -1}
            data-key-owner="true"
            onClick={() => onSelectTab('adjust')}
            onKeyDown={onTabKeyDown}
          >
            {t.selection.tabAdjust}
          </button>
          <button
            ref={maskTabRef}
            id={maskTabId}
            type="button"
            role="tab"
            aria-selected={tab === 'mask'}
            aria-controls={panelId}
            tabIndex={tab === 'mask' ? 0 : -1}
            data-key-owner="true"
            onClick={() => onSelectTab('mask')}
            onKeyDown={onTabKeyDown}
          >
            {t.selection.tabMask}
          </button>
        </div>
      )}
      {showMaskTabs ? (
        <div
          id={panelId}
          role="tabpanel"
          aria-labelledby={tab === 'mask' ? maskTabId : adjustTabId}
          className={editorStyles.opTabPanel}
        >
          {tabContent}
        </div>
      ) : (
        tabContent
      )}
    </section>
  );
}

interface DragState {
  id: number;
  from: number;
  slot: number;
}

/** 操作の並びの 1 項目（案 A インライン・アコーディオン＋案 3A マスクサムネイル＆2 タブ展開）。 */
function OpItem({
  unit,
  count,
  dragging,
  isDragged,
  dropBefore,
  dropAfter,
  badge,
  nodeNote,
  size,
  time,
  fields,
  colorSpace,
  activeTab,
  onSelectTab,
  maskThumb,
  maskPane,
  adjustFooter,
  onStartDrag,
  shouldSuppressClick,
}: {
  unit: BackboneUnit;
  count: number;
  dragging: boolean;
  isDragged: boolean;
  dropBefore: boolean;
  dropAfter: boolean;
  badge: string | null;
  nodeNote?: ReactNode;
  size: ParamSize;
  time?: ParamTime;
  fields?: ParamFieldOverrides;
  colorSpace: EditColorSpaceDto;
  activeTab: 'adjust' | 'mask';
  onSelectTab: (repId: number, tab: 'adjust' | 'mask') => void;
  maskThumb?: ReactNode;
  maskPane?: ReactNode;
  adjustFooter?: ReactNode;
  onStartDrag: (id: number, index: number, e: ReactPointerEvent<HTMLDivElement>) => void;
  shouldSuppressClick: (id: number) => boolean;
}) {
  const doc = useEditorStore((s) => s.doc);
  const repNode = doc.nodes[unit.repId];
  const primaryNode = doc.nodes[unit.primaryId] ?? repNode;
  const selected = useEditorStore(
    (s) =>
      s.selected !== null &&
      (s.selected === unit.repId ||
        s.selected === unit.primaryId ||
        unit.memberIds.includes(s.selected)),
  );
  const hasProblem = useEditorStore(
    (s) =>
      s.issues.some((i) => i.node !== null && unit.memberIds.includes(i.node)) ||
      s.warnings.some((w) => w.node !== null && unit.memberIds.includes(w.node)),
  );
  if (!repNode || !primaryNode) return null;
  const name = unitDisplayName(unit, doc);
  const summary = unitSummary(unit, doc);
  const expanded = selected && !dragging;

  return (
    <li
      className={styles.opItem}
      data-op-item={unit.repId}
      data-selected={selected || undefined}
      data-disabled={!repNode.enabled || undefined}
      data-dragging={isDragged || undefined}
      data-drop-before={dropBefore || undefined}
      data-drop-after={dropAfter || undefined}
    >
      <div className={styles.opRow} onPointerDown={(e) => onStartDrag(unit.repId, unit.index, e)}>
        <button
          type="button"
          className={styles.opMain}
          aria-expanded={expanded}
          aria-label={t.selectOp(name)}
          data-op-row={unit.repId}
          onClick={(e) => {
            if (shouldSuppressClick(unit.repId)) return;
            // macOS WebKit は <button> クリック時に自動でフォーカスを移さないため、⌫ 5 段階優先順位④用に同期する
            e.currentTarget.focus({ preventScroll: true });
            if (selected) {
              selectNode(null);
            } else {
              onSelectTab(unit.repId, 'adjust');
              selectNode(unit.primaryId);
            }
          }}
        >
          <span className={styles.opChevron} aria-hidden="true">
            {expanded ? (
              <ChevronDownIcon size={12} strokeWidth={2.1} />
            ) : (
              <ChevronRightIcon size={12} strokeWidth={2.1} />
            )}
          </span>
          <span className={styles.opName}>{name}</span>
          {summary && <span className={styles.opSummary}>{summary}</span>}
          {hasProblem && (
            <span className={styles.opProblemIcon} title={t.opProblem} aria-label={t.opProblem}>
              <WarningIcon size={13} strokeWidth={2} />
            </span>
          )}
          {badge && <span className={styles.opWidenBadge}>{badge}</span>}
        </button>
        {unit.hasMask && maskThumb && (
          <button
            type="button"
            data-op-nodrag="true"
            className={styles.opMaskThumbBtn}
            aria-label={t.selection.openMaskTab(name)}
            title={t.selection.openMaskTab(name)}
            onClick={(e) => {
              e.currentTarget.focus({ preventScroll: true });
              onSelectTab(unit.repId, 'mask');
              if (!selected) selectNode(unit.primaryId);
            }}
          >
            {maskThumb}
          </button>
        )}
        <span data-op-nodrag="true" className={styles.opSwitchWrap}>
          <Switch
            checked={repNode.enabled}
            aria-label={t.enableOp(name)}
            onChange={(on) => setNodeEnabled(unit.repId, on)}
          />
        </span>
        <span data-op-nodrag="true" className={styles.opTools}>
          <button
            type="button"
            className={editorStyles.iconButton}
            aria-label={t.moveUp}
            title={t.moveUp}
            disabled={unit.index === 0}
            onClick={() => moveNode(unit.repId, -1)}
          >
            <ChevronUpIcon size={13} strokeWidth={2} />
          </button>
          <button
            type="button"
            className={editorStyles.iconButton}
            aria-label={t.moveDown}
            title={t.moveDown}
            disabled={unit.index === count - 1}
            onClick={() => moveNode(unit.repId, 1)}
          >
            <ChevronDownIcon size={13} strokeWidth={2} />
          </button>
          <button
            type="button"
            className={editorStyles.iconButton}
            aria-label={t.removeOp(name)}
            title={t.removeOp(name)}
            onClick={() => removeNode(unit.repId)}
          >
            <CloseIcon size={13} strokeWidth={2} />
          </button>
        </span>
      </div>
      {selected && (
        <OpInlineBody
          unit={unit}
          repNode={repNode}
          node={primaryNode}
          size={size}
          time={time}
          fields={fields}
          colorSpace={colorSpace}
          nodeNote={nodeNote}
          activeTab={activeTab}
          onSelectTab={(tab) => onSelectTab(unit.repId, tab)}
          maskPane={maskPane}
          adjustFooter={adjustFooter}
          hidden={dragging}
        />
      )}
    </li>
  );
}

/**
 * 操作の並び（案 A インライン・アコーディオン。↑↓ で選ぶ・⌫ で消す・⌥⌘↑↓ またはドラッグで並べ替え）。
 * フォーカス移動は `selectedBy === 'key'` のときのみ行い、展開ボディ操作中のフォーカス奪取を防ぐ（M7）。
 */
function OpStack({
  units,
  size,
  time,
  fields,
  colorSpace,
  nodeBadge,
  nodeNote,
  renderMaskThumb,
  renderMaskPane,
  renderAdjustFooter,
}: {
  units: readonly BackboneUnit[];
  size: ParamSize;
  time?: ParamTime;
  fields?: ParamFieldOverrides;
  colorSpace: EditColorSpaceDto;
  nodeBadge?: (nodeId: number) => string | null;
  nodeNote?: (nodeId: number) => ReactNode;
  renderMaskThumb?: (unit: BackboneUnit) => ReactNode;
  renderMaskPane?: (unit: BackboneUnit) => ReactNode;
  renderAdjustFooter?: (unit: BackboneUnit) => ReactNode;
}) {
  const selected = useEditorStore((s) => s.selected);
  const selectedBy = useEditorStore((s) => s.selectedBy);
  const listRef = useRef<HTMLOListElement>(null);
  const [drag, setDrag] = useState<DragState | null>(null);
  const [tabByRep, setTabByRep] = useState<Record<number, 'adjust' | 'mask'>>({});
  const suppressClickId = useRef<number | null>(null);
  const cleanupDrag = useRef<(() => void) | null>(null);

  const selectedRepId = findUnitForNode(units, selected)?.repId ?? null;

  // キー（↑↓）で操作行を移動したときだけ選んだ行へフォーカスを移す（.opBody 内の入力から奪わない。M7）
  useEffect(() => {
    const list = listRef.current;
    if (!list || selectedRepId === null || selectedBy !== 'key') return;
    if (!list.contains(document.activeElement)) return;
    list.querySelector<HTMLElement>(`[data-op-row="${selectedRepId}"]`)?.focus();
  }, [selectedRepId, selectedBy]);

  const orderKey = units.map((u) => u.repId).join(',');
  // M6: 外部要因（Undo/Redo・削除等）で並びが変わったら進行中のドラッグを安全に解除する
  useEffect(() => {
    cleanupDrag.current?.();
  }, [orderKey]);

  useEffect(
    () => () => {
      cleanupDrag.current?.();
    },
    [],
  );

  const onSelectTab = (repId: number, tab: 'adjust' | 'mask') => {
    setTabByRep((prev) => (prev[repId] === tab ? prev : { ...prev, [repId]: tab }));
  };

  const onStartDrag = (id: number, from: number, e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0 || units.length < 2) return;
    if (e.target instanceof Element && e.target.closest('[data-op-nodrag="true"]')) return;
    cleanupDrag.current?.();
    suppressClickId.current = null;
    const pointerId = e.pointerId;
    const startY = e.clientY;
    let active = false;
    let currentSlot = from;
    const prevUserSelect = document.body.style.userSelect;

    const computeSlot = (clientY: number): number => {
      const list = listRef.current;
      if (!list) return from;
      const items = list.querySelectorAll<HTMLElement>('[data-op-item]');
      for (let i = 0; i < items.length; i++) {
        const rect = items[i]?.getBoundingClientRect();
        if (rect && clientY < rect.top + rect.height / 2) return i;
      }
      return items.length;
    };

    const cancelDrag = () => {
      // M6 / R2-M1: Escape 中止のあとにポインタを離して発生するクリックでアコーディオンが開閉しないよう抑止する
      suppressClickId.current = id;
      const clearAfterUp = () => {
        window.setTimeout(() => {
          if (suppressClickId.current === id) suppressClickId.current = null;
        }, 0);
      };
      window.addEventListener('pointerup', clearAfterUp, { once: true });
      window.addEventListener('pointercancel', clearAfterUp, { once: true });
      stop();
    };

    const stop = () => {
      unregisterParamDrag(cancelDrag);
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onCancel);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('blur', onBlur);
      document.body.style.userSelect = prevUserSelect;
      cleanupDrag.current = null;
      setDrag(null);
    };

    const onMove = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      if (!active) {
        if (Math.abs(ev.clientY - startY) < DRAG_THRESHOLD) return;
        active = true;
        document.body.style.userSelect = 'none';
        registerParamDrag(cancelDrag);
      }
      const nextSlot = computeSlot(ev.clientY);
      currentSlot = nextSlot;
      setDrag({ id, from, slot: nextSlot });
    };

    const onUp = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      const wasActive = active;
      const slot = currentSlot;
      stop();
      if (!wasActive) return;
      suppressClickId.current = id;
      window.setTimeout(() => {
        if (suppressClickId.current === id) suppressClickId.current = null;
      }, 0);
      if (slot !== from && slot !== from + 1) {
        const to = slot < from ? slot : slot - 1;
        moveNodeTo(id, to);
      }
    };

    const onCancel = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      stop();
    };

    const onBlur = () => {
      stop();
    };

    const onKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === 'Escape' && active) {
        ev.preventDefault();
        ev.stopPropagation();
        cancelDrag();
      }
    };

    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onCancel);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('blur', onBlur);
    cleanupDrag.current = stop;
  };

  const shouldSuppressClick = (id: number): boolean => {
    if (suppressClickId.current === id) {
      suppressClickId.current = null;
      return true;
    }
    return false;
  };

  if (units.length === 0) return <p className={styles.opsEmpty}>{t.opsEmpty}</p>;

  const dragging = drag !== null;
  const meaningfulDrop = drag !== null && drag.slot !== drag.from && drag.slot !== drag.from + 1;

  return (
    <ol ref={listRef} className={styles.opsList} aria-label={t.stack}>
      {units.map((unit) => {
        const badge =
          nodeBadge?.(unit.repId) ??
          (unit.primaryId !== unit.repId ? (nodeBadge?.(unit.primaryId) ?? null) : null);
        const note =
          nodeNote?.(unit.repId) ??
          (unit.primaryId !== unit.repId ? nodeNote?.(unit.primaryId) : undefined);
        return (
          <OpItem
            key={unit.repId}
            unit={unit}
            count={units.length}
            dragging={dragging}
            isDragged={drag?.id === unit.repId}
            dropBefore={meaningfulDrop && drag.slot === unit.index}
            dropAfter={
              meaningfulDrop && drag.slot === units.length && unit.index === units.length - 1
            }
            badge={badge}
            nodeNote={note}
            size={size}
            time={time}
            fields={fields}
            colorSpace={colorSpace}
            activeTab={tabByRep[unit.repId] ?? 'adjust'}
            onSelectTab={onSelectTab}
            maskThumb={unit.hasMask ? renderMaskThumb?.(unit) : undefined}
            maskPane={unit.hasMask ? renderMaskPane?.(unit) : undefined}
            adjustFooter={renderAdjustFooter?.(unit)}
            onStartDrag={onStartDrag}
            shouldSuppressClick={shouldSuppressClick}
          />
        );
      })}
    </ol>
  );
}

/** 表示の警告（メタデータを落とした、非対応色空間の代替表示、など）。 */
function Warnings({ extraWarnings = [] }: { extraWarnings?: readonly string[] }) {
  const warnings = useEditorStore((s) => s.warnings);
  const nodes = useEditorStore((s) => s.doc.nodes);
  if (warnings.length === 0 && extraWarnings.length === 0) return null;
  return (
    <section className={styles.warnings} aria-label={t.warnings}>
      <h3 className={editorStyles.paramsTitle}>{t.warnings}</h3>
      <ul className={styles.warningList}>
        {extraWarnings.map((text, i) => (
          <li key={`extra-${i}`} className={styles.warning}>
            <WarningIcon size={13} />
            <span>{text}</span>
          </li>
        ))}
        {warnings.map((w, i) => {
          const node = w.node === null ? undefined : nodes[w.node];
          return (
            <li key={i} className={styles.warning}>
              <WarningIcon size={13} />
              <span>{t.warningLine(node ? opName(node.op) : null, issueText(w))}</span>
            </li>
          );
        })}
      </ul>
    </section>
  );
}

/**
 * 出力の形式（アイテムの種類の形式の表から組む。形式が変わると「書き出すときの名前：hero.webp」）。種類ごとに別の行に
 * するときは `OpsPanel` の `output` で差し替える。この環境で書けない形式（開いたときに読む `edit_formats`。ffmpeg の
 * ない MP3 など）は押せず「ffmpeg が要ります」「この環境では書けません」を添え、今の出力の形式が書けなければ形式を選ぶ
 * シートと同じ理由の文を出す。一覧を読めていなければ形式の表だけ（M13 段 7）。
 */
export function FormatOutputRow() {
  const outputs = useEditorStore((s) => s.doc.outputs);
  const item = useEditorStore((s) => s.item);
  const kind = useEditorStore((s) => s.kind);
  const rows = useEditorStore((s) => s.writableFormats);
  // 元のファイルの形式（Rust の originalFormat。今の拡張子ではない。source.format は画素の形式で、ファイルの形式ではない）
  const sourceFormat = useEditorStore(originalFormatOf);
  const open = useEditorStore((s) => s.phase === 'open');
  const id = useId();
  const [originalName, setOriginalName] = useState<{ id: number; name: string } | null>(null);
  const itemId = item?.id ?? null;
  useEffect(() => {
    if (itemId === null) return;
    let alive = true;
    getItemDetail(itemId).then(
      (d) => {
        if (alive) setOriginalName({ id: itemId, name: d.originalName });
      },
      () => undefined,
    );
    return () => {
      alive = false;
    };
  }, [itemId]);
  const formats = formatsFor(item);
  if (!item || !formats) return null;
  const choice = outputChoice(outputs);
  const eff = formats.effectiveFormat(choice, sourceFormat);
  const keepable = formats.canWrite(sourceFormat);
  const keepRow = unavailableRow(rows, sourceFormat);
  const keepName = formatName(sourceFormat);
  const options = [
    ...(keepable
      ? [
          keepRow
            ? {
                value: 'keep',
                label: t.outputKeepUnavailable(keepName, unavailableNote(keepRow)),
                disabled: true,
              }
            : { value: 'keep', label: t.outputKeep(keepName) },
        ]
      : []),
    ...formats.writable.map((f) => {
      const row = unavailableRow(rows, f);
      return row
        ? {
            value: f,
            label: t.outputOptionUnavailable(formatName(f), unavailableNote(row)),
            disabled: true,
          }
        : { value: f, label: formatName(f) };
    }),
  ];
  // 今の出力の形式が書けない（保存すると形式を選ぶシートが出る）
  const effRow = unavailableRow(rows, eff.format);
  const value = choice.type === 'to' ? choice.format : keepable ? 'keep' : formats.fallback;
  const original = originalName?.id === item.id ? originalName.name : null;
  // 保存したあとの拡張子は今の拡張子から（形式が今と同じなら今の拡張子のまま）
  const name = original
    ? formats.exportName(original, formats.savedExt(eff.format, item.ext))
    : null;
  return (
    <section className={styles.output} aria-labelledby={id}>
      <div className={editorStyles.paramRow}>
        <span id={id} className={editorStyles.paramLabel}>
          {t.output}
        </span>
        <Select
          aria-labelledby={id}
          value={value}
          options={options}
          disabled={!open}
          onChange={(v) =>
            setOutputFormat(v === 'keep' ? { type: 'keep' } : { type: 'to', format: v })
          }
        />
      </div>
      {eff.forced && (
        <p className={editorStyles.note}>
          {t.outputUnwritable(formatName(sourceFormat), formatName(eff.format))}
        </p>
      )}
      {effRow && (
        <p className={editorStyles.note}>
          {formatUnavailableText(formatName(eff.format), effRow, kind)}
        </p>
      )}
      {name && original && name !== original && (
        <p className={editorStyles.note}>{t.exportName(name)}</p>
      )}
    </section>
  );
}

/**
 * 右パネルの「操作」（案 A：インライン・アコーディオン型、画像・音声共通。M19 段 7）：
 * - 上部固定（`.opsTop`）：`top`（画像ヒストグラム等）・見出し「操作」＋［すべて畳む］・「操作を追加」＋`headerActions`（プリセット等）
 * - 中央単一スクロール（`.opsScroll`）：操作アコーディオン一覧・未選択ヒント・警告一覧
 * - 下部固定（`.opsBottom`）：出力の形式（音声はラウドネス・出力・失うもの）
 */
export function OpsPanel({
  size = null,
  time,
  output,
  fields,
  colorSpace = 'srgb',
  extraWarnings,
  top,
  headerActions,
  addOpBadge,
  hasActiveSelection,
  onAddWithSelection,
  isFrames,
  nodeBadge,
  nodeNote,
  renderMaskThumb,
  renderMaskPane,
  renderAdjustFooter,
}: {
  size?: ParamSize;
  time?: ParamTime;
  output?: ReactNode;
  fields?: ParamFieldOverrides;
  colorSpace?: EditColorSpaceDto;
  /** 保存を止めない表示上の警告（非対応色空間の代替表示など）。 */
  extraWarnings?: readonly string[];
  /** 上部固定エリアの先頭スロット（画像エディタの出力ヒストグラム）。 */
  top?: ReactNode;
  /** 「操作を追加」の横に並べる操作ボタン（画像エディタの［プリセット］）。 */
  headerActions?: ReactNode;
  /** 「操作を追加」ポップオーバー内の事前形式拡張バッジ。 */
  addOpBadge?: (opId: string) => string | null;
  /** いま画面に空でない選択範囲があるか（「操作を追加」の選択範囲マスク連携バー用）。 */
  hasActiveSelection?: boolean;
  /** 選択範囲をマスクとして操作を追加するハンドラ。 */
  onAddWithSelection?: (opId: string) => void;
  /** アニメーション（複数フレーム）文書を開いているか。 */
  isFrames?: boolean;
  /** スタック行に出すバッジ（最初に形式拡張を起こす 1 ノードの `RGB へ` / `RGBA へ`）。 */
  nodeBadge?: (nodeId: number) => string | null;
  /** 展開ボディ内に添えるノード単位の注記（形式拡張の理由など）。 */
  nodeNote?: (nodeId: number) => ReactNode;
  /** マスク付き操作行に出す小型マスクサムネイル（24×18px）。 */
  renderMaskThumb?: (unit: BackboneUnit) => ReactNode;
  /** マスク付き操作の「マスク」タブ本体（案 3A）。 */
  renderMaskPane?: (unit: BackboneUnit) => ReactNode;
  /** マスク付き調整の「調整」タブ最下部に添える不透明度スライダー等。 */
  renderAdjustFooter?: (unit: BackboneUnit) => ReactNode;
}) {
  const doc = useEditorStore((s) => s.doc);
  const selected = useEditorStore((s) => s.selected);
  const mlBusy = useEditorStore((s) => s.mlBusy);
  const units = useMemo(() => parseBackboneUnits(doc), [doc]);
  const hasSelection = findUnitForNode(units, selected) !== null;
  const hasOps = units.length > 0;

  return (
    <div className={styles.ops}>
      <div className={styles.opsTop}>
        {top}
        <div className={styles.opsHead}>
          <h2 className={styles.panelTitle}>{t.opsTitle}</h2>
          {hasSelection && (
            <button
              type="button"
              className={styles.collapseAll}
              disabled={mlBusy}
              onClick={() => selectNode(null)}
            >
              {t.collapseAll}
            </button>
          )}
        </div>
        <div className={styles.stackActions}>
          <fieldset
            disabled={mlBusy}
            inert={mlBusy || undefined}
            className={styles.stackActionsFieldset}
            aria-disabled={mlBusy || undefined}
          >
            <AddOpPopover
              opBadge={addOpBadge}
              hasActiveSelection={hasActiveSelection}
              onAddWithSelection={onAddWithSelection}
              isFrames={isFrames}
            />
            {headerActions}
          </fieldset>
        </div>
      </div>

      <div className={styles.opsScroll}>
        <fieldset
          disabled={mlBusy}
          inert={mlBusy || undefined}
          className={editorStyles.lockedFieldset}
          aria-disabled={mlBusy || undefined}
        >
          <OpStack
            units={units}
            size={size}
            time={time}
            fields={fields}
            colorSpace={colorSpace}
            nodeBadge={nodeBadge}
            nodeNote={nodeNote}
            renderMaskThumb={renderMaskThumb}
            renderMaskPane={renderMaskPane}
            renderAdjustFooter={renderAdjustFooter}
          />
        </fieldset>
        {hasOps && !hasSelection && <p className={styles.opsHint}>{t.opsHint}</p>}
        <Warnings extraWarnings={extraWarnings} />
      </div>

      <div className={styles.opsBottom}>
        <fieldset
          disabled={mlBusy}
          inert={mlBusy || undefined}
          className={editorStyles.lockedFieldset}
          aria-disabled={mlBusy || undefined}
        >
          {output ?? <FormatOutputRow />}
        </fieldset>
      </div>
    </div>
  );
}
