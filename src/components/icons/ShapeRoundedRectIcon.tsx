import { Icon, type IconProps } from './Icon';

/** 角丸矩形図形ツール（⇧U）。 */
export function ShapeRoundedRectIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <rect x="4" y="5" width="16" height="14" rx="4" />
    </Icon>
  );
}
