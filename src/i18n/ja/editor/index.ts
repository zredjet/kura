import { editorAudio } from './audio';
import { editorCore } from './core';
import { editorImage } from './image';
import { editorOps } from './ops';

/** エディタ（画像・音声・操作パネル・保存）の文言。 */
export const editor = {
  ...editorCore,
  ...editorImage,
  ...editorOps,
  audio: editorAudio,
} as const;
