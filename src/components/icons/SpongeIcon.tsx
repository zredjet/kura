import { Icon, type IconProps } from './Icon';

/** スポンジ（画像エディタのツール：M23 修正ブラシグループ）。 */
export function SpongeIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <rect x="4" y="6.5" width="16" height="11" rx="3" />
      <circle cx="9" cy="11" r="0.9" fill="currentColor" />
      <circle cx="14.5" cy="10" r="0.9" fill="currentColor" />
      <circle cx="12" cy="14" r="0.9" fill="currentColor" />
      <circle cx="16.5" cy="13.5" r="0.9" fill="currentColor" />
    </Icon>
  );
}
