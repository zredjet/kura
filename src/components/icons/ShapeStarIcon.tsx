import { Icon, type IconProps } from './Icon';

/** 星図形ツール（⇧U）。 */
export function ShapeStarIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <polygon points="12,3.5 14.6,9 20.5,9.8 16.2,14 17.3,19.8 12,17 6.7,19.8 7.8,14 3.5,9.8 9.4,9" />
    </Icon>
  );
}
