import { Icon, type IconProps } from './Icon';

/** 矩形選択のアイコン（破線の矩形）。 */
export function SelectRectIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <rect x="4" y="5" width="16" height="14" rx="1.5" strokeDasharray="3.2 2.6" />
    </Icon>
  );
}
