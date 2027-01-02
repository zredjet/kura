import { type KeyboardEvent as ReactKeyboardEvent, useId, useMemo, useRef } from 'react';

import { CloseIcon } from '../../../components/icons/CloseIcon';
import { editor } from '../../../i18n/ja/editor';
import type { EditLayerSummaryDto } from '../../../ipc/edit';
import { isImeKey } from '../../../lib/ime';
import editorStyles from '../Editor.module.css';
import styles from './VectorTextPanes.module.css';
import { useEditorStore } from '../editorStore';
import { OpParamBody } from '../OpsPanel';
import { ImageEffectsPane } from './ImageEffectsPane';
import { ImageMaskPane } from './ImageMaskPane';
import { ImageShapePane } from './ImageShapePane';
import {
  addLayerMask,
  availableFloatingTabs,
  type FloatingEditorTab,
  useImageStore,
} from './imageStore';
import { ImageTextPane } from './ImageTextPane';
import { isGroupLayer, isLayerEffectivelyLocked, layerDisplayName } from './layerTree';
import { IMAGE_PARAM_FIELDS } from './widgets/ImageOpBody';

const t = editor;

export interface LayerEditorBodyProps {
  layer: EditLayerSummaryDto;
  tab: FloatingEditorTab;
  onSelectTab: (tab: FloatingEditorTab) => void;
  /** 閉じるボタン表示用（将来右ドッキング埋め込み時は省略可）。 */
  onClose?: () => void;
}

/**
 * レイヤー詳細・多タブ編集ペイン本体（M25 段 5）。
 *
 * - 外側のフローティング配置シェル（`ImageFloatingEditor` の `.floatingEditor` 絶対配置・ガラス枠）とは完全に分離しており、
 *   将来右パネルドッキングレイアウトへ切り替える際も本コンポーネントをそのまま別コンテナへマウントできる。
 * - 種別ごとのタブ構成（`docs/design.md` §3.1・`docs/editing.md` §25.5）：
 *   - 文字レイヤー：`［文字｜効果｜マスク］`
 *   - 図形レイヤー：`［図形｜効果｜マスク］`
 *   - 調整レイヤー：**`［調整｜マスク］` 厳守**（効果タブなし）
 *   - 画素／画像／分離グループ：`［効果｜マスク］`
 */
export function LayerEditorBody({ layer, tab, onSelectTab, onClose }: LayerEditorBodyProps) {
  const doc = useEditorStore((s) => s.doc);
  const view = useImageStore((s) => s.view);
  const selection = useImageStore((s) => s.selection);
  const compare = useImageStore((s) => s.compare);
  const mlBusy = useImageStore((s) => s.mlBusy !== null);
  const tabsId = useId();
  const tabRefs = useRef<Partial<Record<FloatingEditorTab, HTMLButtonElement | null>>>({});

  const w = view?.fullWidth ?? null;
  const h = view?.fullHeight ?? null;
  const size = useMemo(() => (w !== null && h !== null ? { w, h } : null), [w, h]);
  const colorSpace = view?.colorSpace ?? 'srgb';
  const compareBlocked = compare !== null && compare.source !== 'wbPick';
  const interactionsBlocked = compareBlocked || mlBusy;

  const tabs = availableFloatingTabs(layer);
  if (tabs.length === 0) return null;

  const activeTab: FloatingEditorTab = tabs.includes(tab) ? tab : tabs[0]!;
  const showTabs = tabs.length > 1;
  const opNode = layer.opNode !== null ? (doc.nodes[layer.opNode] ?? null) : null;
  const locked = isLayerEffectivelyLocked(view?.layers, layer);
  const hasActiveSelection = Boolean(selection?.active && !selection.empty);

  const title = layerDisplayName(layer, doc);
  const eyebrow =
    activeTab === 'mask'
      ? t.layers.eyebrows.mask
      : layer.kind === 'text'
        ? t.layers.eyebrows.text
        : layer.kind === 'shape'
          ? t.layers.eyebrows.shape
          : layer.kind === 'adjustment'
            ? t.layers.eyebrows.adjustment
            : isGroupLayer(layer)
              ? t.layers.eyebrows.group
              : layer.kind === 'image'
                ? t.layers.eyebrows.image
                : t.layers.eyebrows.pixel;

  const tabIdOf = (k: FloatingEditorTab) => `${tabsId}-${k}`;
  const panelId = `${tabsId}-panel`;

  const onTabKeyDown = (e: ReactKeyboardEvent<HTMLButtonElement>) => {
    if (interactionsBlocked || isImeKey(e)) return;
    const idx = tabs.indexOf(activeTab);
    let nextIdx: number | null = null;
    if (e.key === 'ArrowRight') nextIdx = (idx + 1) % tabs.length;
    else if (e.key === 'ArrowLeft') nextIdx = (idx - 1 + tabs.length) % tabs.length;
    else if (e.key === 'Home') nextIdx = 0;
    else if (e.key === 'End') nextIdx = tabs.length - 1;
    if (nextIdx === null) return;
    const next = tabs[nextIdx];
    if (!next) return;
    e.preventDefault();
    e.stopPropagation();
    onSelectTab(next);
    tabRefs.current[next]?.focus();
  };

  let bodyContent = null;
  if (activeTab === 'text') {
    bodyContent = (
      <ImageTextPane key={`layer-text:${layer.id}`} layer={layer} disabled={interactionsBlocked} />
    );
  } else if (activeTab === 'mask') {
    bodyContent = layer.hasMask ? (
      <ImageMaskPane key={`layer-mask:${layer.id}`} layer={layer} />
    ) : (
      <div className={styles.textStubPane} data-mask-empty-pane="true">
        <p className={styles.textStubHint}>{t.text.maskEmptyHint}</p>
        <button
          type="button"
          className={editorStyles.capBtn}
          disabled={locked || interactionsBlocked}
          onClick={() => addLayerMask(layer.id, hasActiveSelection ? 'fromSelection' : 'revealAll')}
        >
          {t.text.maskAddReveal}
        </button>
      </div>
    );
  } else if (activeTab === 'adjust' && opNode) {
    bodyContent = (
      <OpParamBody
        key={`layer-op:${opNode.id}`}
        node={opNode}
        repId={layer.id}
        disabled={!layer.visible || !opNode.enabled || interactionsBlocked}
        locked={locked || interactionsBlocked}
        size={size}
        fields={IMAGE_PARAM_FIELDS}
        colorSpace={colorSpace}
      />
    );
  } else if (activeTab === 'effects') {
    bodyContent = (
      <ImageEffectsPane
        key={`layer-effects:${layer.id}`}
        layer={layer}
        disabled={interactionsBlocked}
      />
    );
  } else if (activeTab === 'shape') {
    bodyContent = (
      <ImageShapePane
        key={`layer-shape:${layer.id}`}
        layer={layer}
        disabled={interactionsBlocked}
      />
    );
  }

  return (
    <div className={styles.layerEditorInner} data-layer-editor-body="">
      <header className={editorStyles.floatHead}>
        <div className={editorStyles.floatTitleWrap}>
          <span className={editorStyles.floatEyebrow}>{eyebrow}</span>
          <h3 className={editorStyles.floatTitle} title={title}>
            {title}
          </h3>
        </div>
        {onClose && (
          <button
            type="button"
            className={editorStyles.iconBtnSm}
            aria-label={t.layers.closeFloatingEditor}
            title={t.withKey(t.layers.closeFloatingEditor, 'esc')}
            disabled={mlBusy}
            onClick={onClose}
          >
            <CloseIcon size={14} strokeWidth={2} />
          </button>
        )}
      </header>
      <div className={editorStyles.floatBody}>
        {showTabs && (
          <div
            className={editorStyles.segFull}
            role="tablist"
            aria-label={layer.kind === 'adjustment' ? t.selection.tabsLabel : t.text.tabsAriaLabel}
            data-key-owner="true"
          >
            {tabs.map((k) => {
              const selected = activeTab === k;
              const label =
                k === 'adjust'
                  ? t.selection.tabAdjust
                  : k === 'mask'
                    ? t.selection.tabMask
                    : t.text.tabs[k];
              return (
                <button
                  key={k}
                  ref={(el) => {
                    tabRefs.current[k] = el;
                  }}
                  id={tabIdOf(k)}
                  type="button"
                  role="tab"
                  aria-selected={selected}
                  aria-controls={panelId}
                  tabIndex={selected ? 0 : -1}
                  disabled={interactionsBlocked}
                  data-key-owner="true"
                  onClick={() => !interactionsBlocked && onSelectTab(k)}
                  onKeyDown={onTabKeyDown}
                >
                  {label}
                </button>
              );
            })}
          </div>
        )}
        {showTabs ? (
          <div
            id={panelId}
            role="tabpanel"
            aria-labelledby={tabIdOf(activeTab)}
            className={editorStyles.opTabPanel}
          >
            {bodyContent}
          </div>
        ) : (
          bodyContent
        )}
      </div>
    </div>
  );
}
