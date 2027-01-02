/**
 * 画像エディタのモジュール（コアのアダプタの作り方・画面の部品・キー。`../editorKinds.ts` の表に載せる）。
 */

import { type EditorKindModule, registerEditorKind } from '../editorKinds';
import { useEditorStore } from '../editorStore';
import { EditorCanvas } from './EditorCanvas';
import { ImageFloatingEditor } from './ImageFloatingEditor';
import { ImageMeta, ImageOps, ImageStatus, ImageTools } from './ImageParts';
import { IMAGE_KEYS } from './imageKeys';
import { IMAGE_ADAPTER, isMultiFrameImage, useImageStore } from './imageStore';
import { ImageToolRail } from './ImageToolRail';
import { LAYER_DIM_MAX } from './layerTransform';
import { ToolSettings } from './ToolSettings';

function imagePsdExportState(): { tooLarge: boolean; exporting: boolean } | null {
  const es = useEditorStore.getState();
  const is = useImageStore.getState();
  if (es.recipe !== null || isMultiFrameImage(is.view, es.source)) return null;
  const w = is.view?.fullWidth ?? es.source?.width ?? 0;
  const h = is.view?.fullHeight ?? es.source?.height ?? 0;
  return {
    tooLarge: w > LAYER_DIM_MAX || h > LAYER_DIM_MAX,
    exporting: Boolean(es.psdExport?.running),
  };
}

function imageLutExportState(): { exporting: boolean } | null {
  const es = useEditorStore.getState();
  if (es.recipe !== null) return null;
  return { exporting: es.lutBusy };
}

export const IMAGE_EDITOR: EditorKindModule = {
  adapter: IMAGE_ADAPTER,
  ui: {
    Stage: EditorCanvas,
    Rail: ImageToolRail,
    Floating: ImageFloatingEditor,
    Tools: ImageTools,
    Meta: ImageMeta,
    Capsule: ToolSettings,
    Status: ImageStatus,
    Ops: ImageOps,
    psdExportState: imagePsdExportState,
    lutExportState: imageLutExportState,
  },
  keys: IMAGE_KEYS,
};

registerEditorKind('image', IMAGE_EDITOR);
