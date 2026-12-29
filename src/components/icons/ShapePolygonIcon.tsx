import { Icon, type IconProps } from './Icon';

/** 多角形図形ツール（⇧U）。 */
export function ShapePolygonIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <polygon points="12,3.5 19.5,7.8 19.5,16.2 12,20.5 4.5,16.2 4.5,7.8" />
    </Icon>
  );
}
