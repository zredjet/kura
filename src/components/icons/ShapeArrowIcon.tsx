import { Icon, type IconProps } from './Icon';

/** 矢印図形ツール（⇧U）。 */
export function ShapeArrowIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <line x1="5" y1="19" x2="19" y2="5" />
      <polyline points="11,5 19,5 19,13" />
    </Icon>
  );
}
