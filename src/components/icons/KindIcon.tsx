import type { ComponentType } from 'react';

import { isItemKind, type ItemKind } from '../../ipc/kinds';
import { CubeIcon } from './CubeIcon';
import { FontIcon } from './FontIcon';
import type { IconProps } from './Icon';
import { ImageIcon } from './ImageIcon';
import { MusicIcon } from './MusicIcon';
import { VideoIcon } from './VideoIcon';

/** 種類ごとのアイコン（種類を足して書き忘れると型で落ちる。kinds.dom.test.ts でも確認する）。 */
export const KIND_ICONS: Readonly<Record<ItemKind, ComponentType<IconProps>>> = {
  image: ImageIcon,
  video: VideoIcon,
  audio: MusicIcon,
  font: FontIcon,
  model: CubeIcon,
};

/**
 * 種類のアイコン（サムネイルがないときの画像・フィルタバー・バッジ）。
 * 未知の種類（新しいバージョンの Kura のライブラリなど）は画像にする。
 */
export function KindIcon({ kind, ...props }: IconProps & { kind: string | null | undefined }) {
  const Glyph = isItemKind(kind) ? KIND_ICONS[kind] : ImageIcon;
  return <Glyph {...props} />;
}
