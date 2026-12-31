import { Icon, type IconProps } from './Icon';

/** ブラシで選ぶ（選択ブラシ）のアイコン。 */
export function SelectBrushIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <circle cx="10.5" cy="13.5" r="6" strokeDasharray="2.8 2.4" />
      <path d="M15 9l4.5-4.5a1.6 1.6 0 0 1 2.2 2.2L17.2 11.2" />
    </Icon>
  );
}
