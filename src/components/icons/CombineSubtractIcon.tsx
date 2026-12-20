import { Icon, type IconProps } from './Icon';

/** 選択の組み合わせ：引く（差）。 */
export function CombineSubtractIcon({ size = 14, strokeWidth = 1.8 }: IconProps) {
  return (
    <Icon size={size} strokeWidth={strokeWidth}>
      <rect x="4" y="4" width="10" height="10" rx="1.5" fill="currentColor" fillOpacity="0.24" />
      <rect x="10" y="10" width="10" height="10" rx="1.5" strokeDasharray="2.4 2" />
    </Icon>
  );
}
