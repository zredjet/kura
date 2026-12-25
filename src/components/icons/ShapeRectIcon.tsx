import { Icon, type IconProps } from './Icon';

/** 矩形図形ツール（U）。 */
export function ShapeRectIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <rect x="4" y="5" width="16" height="14" rx="1" />
    </Icon>
  );
}
