import { Icon, type IconProps } from './Icon';

/** 楕円選択のアイコン（破線の楕円）。 */
export function SelectEllipseIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <ellipse cx="12" cy="12" rx="8.5" ry="6.5" strokeDasharray="3.2 2.6" />
    </Icon>
  );
}
