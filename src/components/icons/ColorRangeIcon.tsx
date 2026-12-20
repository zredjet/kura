import { Icon, type IconProps } from './Icon';

/** 色域選択のアイコン。 */
export function ColorRangeIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <circle cx="10" cy="10" r="4.5" />
      <circle cx="15" cy="14" r="4.5" strokeDasharray="2.6 2.2" />
      <path d="M17.5 6.5l2-2" />
    </Icon>
  );
}
