import { Icon, type IconProps } from './Icon';

/** スポット修復（画像エディタのツール：M23 修復・スタンプグループ）。 */
export function SpotHealIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <rect x="4" y="9" width="16" height="6" rx="3" transform="rotate(-45 12 12)" />
      <circle cx="10.5" cy="10.5" r="0.8" fill="currentColor" />
      <circle cx="13.5" cy="13.5" r="0.8" fill="currentColor" />
      <circle cx="13.5" cy="10.5" r="0.8" fill="currentColor" />
      <circle cx="10.5" cy="13.5" r="0.8" fill="currentColor" />
    </Icon>
  );
}
