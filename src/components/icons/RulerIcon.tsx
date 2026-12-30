import { Icon, type IconProps } from './Icon';

/** 定規・ガイド・スナップ設定のアイコン（M27-1）。 */
export function RulerIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M4 16.5L16.5 4l3.5 3.5L7.5 20L4 16.5z" />
      <path d="M13 7.5l2 2" />
      <path d="M10.5 10l1.5 1.5" />
      <path d="M8 12.5l2 2" />
    </Icon>
  );
}
