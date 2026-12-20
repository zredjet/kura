import { Icon, type IconProps } from './Icon';

/** 多角形選択のアイコン。 */
export function PolygonLassoIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M5 7l9-3 6 7-4 9-11-3z" strokeDasharray="3 2.4" />
      <circle cx="5" cy="7" r="1.1" fill="currentColor" />
      <circle cx="14" cy="4" r="1.1" fill="currentColor" />
      <circle cx="20" cy="11" r="1.1" fill="currentColor" />
    </Icon>
  );
}
