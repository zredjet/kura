import { Icon, type IconProps } from './Icon';

/** ロック解除中（レイヤー保護 OFF。M22 段 6）。 */
export function UnlockIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <rect x="5" y="11" width="14" height="10" rx="2" />
      <path d="M8 11V7a4 4 0 0 1 7.6-1.7" />
    </Icon>
  );
}
