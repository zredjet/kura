import { Icon, type IconProps } from './Icon';

/** 文字揃え：始端（左／上）。 */
export function AlignStartIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M4 6h16M4 12h11M4 18h14" />
    </Icon>
  );
}
