import { Icon, type IconProps } from './Icon';

/** 文字揃え：終端（右／下）。 */
export function AlignEndIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M4 6h16M9 12h11M6 18h14" />
    </Icon>
  );
}
