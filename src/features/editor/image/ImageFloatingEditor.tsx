import { type KeyboardEvent as ReactKeyboardEvent, useId, useMemo, useRef } from 'react';

import glass from '../../../components/glass/glass.module.css';
import { CloseIcon } from '../../../components/icons/CloseIcon';
import { ja } from '../../../i18n/ja';
import styles from '../Editor.module.css';
import { useEditorStore } from '../editorStore';
import { OpParamBody } from '../OpsPanel';
import { ImageMaskPane } from './ImageMaskPane';
import {
  closeFloatingEditor,
  isMultiFrameImage,
  setFloatingEditorTab,
  useImageStore,
} from './imageStore';
import { findLayer } from './layerTransform';
import { isGroupLayer, isLayerEffectivelyLocked, layerDisplayName } from './layerTree';
import { IMAGE_PARAM_FIELDS } from './widgets/ImageOpBody';

const t = ja.editor;

/**
 * 案 L4 フローティング・ガラス編集面（M22 段 6 正式採用。ADR-264・`docs/design/mockups/ImageLayers.html`）：
 * - 右パネル（340px）はレイヤー一覧専用に保ち、調整レイヤーまたはレイヤーマスク編集時だけ
 *   右パネルの左隣へ幅 `--w-inspector`（300px）のガラス編集面をドッキング表示する。
 * - 調整レイヤー＋マスクあり時は M21 共有の WAI-ARIA `［調整｜マスク］` タブを切り替える。
 * - 調整本体には M19 の 6 種専用部品（トーンカーブ・レベル補正・カラーバランス・チャンネルミキサー・
 *   ホワイトバランス・回転）および汎用 `ParamField` をそのまま再利用する。
 */
export function ImageFloatingEditor() {
  const panel = useEditorStore((s) => s.panel);
  const doc = useEditorStore((s) => s.doc);
  const source = useEditorStore((s) => s.source);
  const view = useImageStore((s) => s.view);
  const rightTab = useImageStore((s) => s.rightTab);
  const floating = useImageStore((s) => s.floatingEditor);
  const tabsId = useId();
  const adjustTabRef = useRef<HTMLButtonElement>(null);
  const maskTabRef = useRef<HTMLButtonElement>(null);

  const w = view?.fullWidth ?? null;
  const h = view?.fullHeight ?? null;
  const size = useMemo(() => (w !== null && h !== null ? { w, h } : null), [w, h]);
  const colorSpace = view?.colorSpace ?? 'srgb';

  if (!floating || panel !== 'ops' || rightTab !== 'layers' || isMultiFrameImage(view, source)) {
    return null;
  }

  const layer = findLayer(view?.layers, floating.layerId);
  if (!layer) return null;

  const opNode = layer.opNode !== null ? (doc.nodes[layer.opNode] ?? null) : null;
  const hasAdjust = opNode !== null;
  const hasMask = layer.hasMask;
  if (!hasAdjust && !hasMask) return null;

  const showTabs = hasAdjust && hasMask;
  const activeTab: 'adjust' | 'mask' = showTabs ? floating.tab : hasAdjust ? 'adjust' : 'mask';

  const title = layerDisplayName(layer, doc);
  const eyebrow =
    activeTab === 'mask'
      ? t.layers.eyebrows.mask
      : layer.kind === 'adjustment'
        ? t.layers.eyebrows.adjustment
        : isGroupLayer(layer)
          ? t.layers.eyebrows.group
          : layer.kind === 'image'
            ? t.layers.eyebrows.image
            : t.layers.eyebrows.pixel;

  const adjustTabId = `${tabsId}-adjust`;
  const maskTabId = `${tabsId}-mask`;
  const panelId = `${tabsId}-panel`;

  const onTabKeyDown = (e: ReactKeyboardEvent<HTMLButtonElement>) => {
    let next: 'adjust' | 'mask' | null = null;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
      next = activeTab === 'adjust' ? 'mask' : 'adjust';
    } else if (e.key === 'Home') {
      next = 'adjust';
    } else if (e.key === 'End') {
      next = 'mask';
    }
    if (!next) return;
    e.preventDefault();
    e.stopPropagation();
    setFloatingEditorTab(next);
    (next === 'adjust' ? adjustTabRef : maskTabRef).current?.focus();
  };

  const locked = isLayerEffectivelyLocked(view?.layers, layer);
  const bodyContent =
    activeTab === 'mask' ? (
      <ImageMaskPane key={`layer-mask:${layer.id}`} layer={layer} />
    ) : opNode ? (
      <OpParamBody
        key={`layer-op:${opNode.id}`}
        node={opNode}
        repId={layer.id}
        disabled={!layer.visible || !opNode.enabled}
        locked={locked}
        size={size}
        fields={IMAGE_PARAM_FIELDS}
        colorSpace={colorSpace}
      />
    ) : null;

  return (
    <aside
      className={`${glass.panel} ${styles.floatingEditor}`}
      data-editor-floating=""
      aria-label={t.layers.floatingEditorLabel}
    >
      <header className={styles.floatHead}>
        <div className={styles.floatTitleWrap}>
          <span className={styles.floatEyebrow}>{eyebrow}</span>
          <h3 className={styles.floatTitle} title={title}>
            {title}
          </h3>
        </div>
        <button
          type="button"
          className={styles.iconBtnSm}
          aria-label={t.layers.closeFloatingEditor}
          title={t.withKey(t.layers.closeFloatingEditor, 'esc')}
          onClick={() => closeFloatingEditor()}
        >
          <CloseIcon size={14} strokeWidth={2} />
        </button>
      </header>
      <div className={styles.floatBody}>
        {showTabs && (
          <div
            className={styles.segFull}
            role="tablist"
            aria-label={t.selection.tabsLabel}
            data-key-owner="true"
          >
            <button
              ref={adjustTabRef}
              id={adjustTabId}
              type="button"
              role="tab"
              aria-selected={activeTab === 'adjust'}
              aria-controls={panelId}
              tabIndex={activeTab === 'adjust' ? 0 : -1}
              data-key-owner="true"
              onClick={() => setFloatingEditorTab('adjust')}
              onKeyDown={onTabKeyDown}
            >
              {t.selection.tabAdjust}
            </button>
            <button
              ref={maskTabRef}
              id={maskTabId}
              type="button"
              role="tab"
              aria-selected={activeTab === 'mask'}
              aria-controls={panelId}
              tabIndex={activeTab === 'mask' ? 0 : -1}
              data-key-owner="true"
              onClick={() => setFloatingEditorTab('mask')}
              onKeyDown={onTabKeyDown}
            >
              {t.selection.tabMask}
            </button>
          </div>
        )}
        {showTabs ? (
          <div
            id={panelId}
            role="tabpanel"
            aria-labelledby={activeTab === 'mask' ? maskTabId : adjustTabId}
            className={styles.opTabPanel}
          >
            {bodyContent}
          </div>
        ) : (
          bodyContent
        )}
      </div>
    </aside>
  );
}
