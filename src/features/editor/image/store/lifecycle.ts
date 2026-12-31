/**
 * 画像エディタ store ドメイン間のライフサイクル／モード解除コールバックレジストリ。
 * `adapter.ts` のロード時に 1 度だけ全実装が登録され、下位ドメイン間の循環 import を完全に排除する。
 */

import type { EditorTool } from '../toolStore';

export interface ImageLifecycle {
  cancelCrop: () => void;
  cancelFreeTransform: () => boolean;
  cancelGradientDrag: () => boolean;
  cancelLayerEffectsPreview: () => boolean;
  cancelLayerShapePreview: () => boolean;
  cancelLayerTextPreview: () => boolean;
  cancelLayerTransformDrag: () => boolean;
  cancelPenHandleDrag: () => boolean;
  cancelPerspective: () => boolean;
  cancelRetouchStream: () => boolean;
  cancelShapeHandleDrag: () => boolean;
  cancelWhiteBalancePick: () => boolean;
  clearNodeMaskOverlay: () => void;
  commitPenCreateDraft: () => boolean;
  commitTextEdit: () => boolean;
  resetSamState: (notifyBackend?: boolean) => void;
  sealLayerBlend: () => void;
  sealLayerEffects: () => void;
  sealLayerShape: () => void;
  sealLayerText: () => void;
  sealLayerTransform: () => void;
  selectTool: (tool: EditorTool) => void;
  stopCompare: () => void;
  stopMaskPaintMode: () => boolean;
  strokeCancel: () => boolean;
}

let hooks: ImageLifecycle | null = null;

export function registerImageLifecycle(next: ImageLifecycle): void {
  hooks = next;
}

export function imageLifecycle(): ImageLifecycle {
  if (!hooks) {
    throw new Error('Image store lifecycle is not initialized; import imageStore.ts.');
  }
  return hooks;
}
