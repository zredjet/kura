import { Icon, type IconProps } from './Icon';

/** グラデーション（画像エディタのツール：M23 塗り・グラデグループ）。 */
export function GradientIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <rect x="3.5" y="4.5" width="17" height="15" rx="2" />
      <path d="M7 15.5l10-7" />
      <circle cx="7" cy="15.5" r="1.5" fill="currentColor" />
      <circle cx="17" cy="8.5" r="1.5" />
    </Icon>
  );
}
