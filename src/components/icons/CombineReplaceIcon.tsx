import { Icon, type IconProps } from './Icon';

/** 選択の組み合わせ：新規選択。 */
export function CombineReplaceIcon({ size = 14, strokeWidth = 1.8 }: IconProps) {
  return (
    <Icon size={size} strokeWidth={strokeWidth}>
      <rect x="5" y="5" width="14" height="14" rx="2" fill="currentColor" fillOpacity="0.22" />
    </Icon>
  );
}
