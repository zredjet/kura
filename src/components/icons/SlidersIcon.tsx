import { Icon, type IconProps } from './Icon';

/** 調整・編集スライダー（調整レイヤーサムネイル・L4 編集パネルトグル。M22 段 6）。 */
export function SlidersIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M4 7h16M4 12h16M4 17h16" />
      <circle cx="9" cy="7" r="2" fill="currentColor" stroke="none" />
      <circle cx="15" cy="12" r="2" fill="currentColor" stroke="none" />
      <circle cx="10" cy="17" r="2" fill="currentColor" stroke="none" />
    </Icon>
  );
}
