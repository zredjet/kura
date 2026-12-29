import { Icon, type IconProps } from './Icon';

/** 線図形ツール（⇧U）。 */
export function ShapeLineIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <line x1="5" y1="19" x2="19" y2="5" />
    </Icon>
  );
}
