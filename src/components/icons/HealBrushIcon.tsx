import { Icon, type IconProps } from './Icon';

/** 修復ブラシ（画像エディタの道具：M23 修復・スタンプ組）。 */
export function HealBrushIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <rect x="4" y="9" width="16" height="6" rx="3" transform="rotate(-45 12 12)" />
      <path d="M17.5 3.5v4M15.5 5.5h4" />
    </Icon>
  );
}
