import glass from '../../../components/glass/glass.module.css';
import { editor } from '../../../i18n/ja/editor';
import styles from '../Editor.module.css';
import { useEditorStore } from '../editorStore';
import {
  availableFloatingTabs,
  closeFloatingEditor,
  isMultiFrameImage,
  setFloatingEditorTab,
  useImageStore,
} from './imageStore';
import { LayerEditorBody } from './LayerEditorBody';
import { findLayer } from './layerTransform';

const t = editor;

/**
 * 案 L4 フローティング・ガラス編集パネルの外側配置シェル（M22 段 6・M25 段 5 で内側本体を `LayerEditorBody` へ分離）。
 *
 * - 本コンポーネントは `.floatingEditor` の絶対配置・ガラス枠のみを担当し、タブバーと各種編集フォームは
 *   疎結合な `LayerEditorBody` に委譲する（将来の右ドッキング配置切替時に内側ペインを無改修で再利用可能）。
 */
export function ImageFloatingEditor() {
  const panel = useEditorStore((s) => s.panel);
  const source = useEditorStore((s) => s.source);
  const view = useImageStore((s) => s.view);
  const rightTab = useImageStore((s) => s.rightTab);
  const floating = useImageStore((s) => s.floatingEditor);

  if (!floating || panel !== 'ops' || rightTab !== 'layers' || isMultiFrameImage(view, source)) {
    return null;
  }

  const layer = findLayer(view?.layers, floating.layerId);
  if (!layer) return null;

  const tabs = availableFloatingTabs(layer);
  if (tabs.length === 0) return null;

  return (
    <aside
      className={`${glass.panel} ${styles.floatingEditor}`}
      data-editor-floating=""
      aria-label={t.layers.floatingEditorLabel}
    >
      <LayerEditorBody
        layer={layer}
        tab={floating.tab}
        onSelectTab={setFloatingEditorTab}
        onClose={() => closeFloatingEditor()}
      />
    </aside>
  );
}
