import { Icon, type IconProps } from './Icon';

/** 文字揃え：中央。 */
export function AlignCenterIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M4 6h16M6.5 12h11M5 18h14" />
    </Icon>
  );
}
