import { jaApp } from './ja/app';
import { editor } from './ja/editor';
import { jaLibrary } from './ja/library';
import { jaWorkflows } from './ja/workflows';

/** UI の文言（日本語）。画面に出す文字列はすべてここに置く。数値は呼ぶ側で整形して渡す。 */
export const ja = {
  ...jaApp,
  ...jaLibrary,
  ...jaWorkflows,
  /** 種類のラベル（並び・述語は src/ipc/kinds.ts。種類を足したらここにも足す）。 */
  kinds: {
    image: '画像',
    video: '動画',
    audio: '音楽',
    font: 'フォント',
    model: '3D',
  },
  editor,
} as const;
