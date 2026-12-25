import { Icon, type IconProps } from './Icon';

/** 楕円図形ツール（⇧U）。 */
export function ShapeEllipseIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <ellipse cx="12" cy="12" rx="8.5" ry="6.5" />
    </Icon>
  );
}
