import { Icon, type IconProps } from './Icon';

/** オーバーレイ表示（マスクオーバーレイ）のアイコン。 */
export function MaskOverlayIcon({ size = 14, strokeWidth = 1.8 }: IconProps) {
  return (
    <Icon size={size} strokeWidth={strokeWidth}>
      <rect x="4" y="4" width="16" height="16" rx="2.5" />
      <circle cx="12" cy="12" r="4" fill="currentColor" fillOpacity="0.28" />
    </Icon>
  );
}
