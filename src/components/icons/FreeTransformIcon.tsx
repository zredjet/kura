import { Icon, type IconProps } from './Icon';

/** 自由変形（画像エディタのツール：4 隅・4 辺・回転・遠近で変形する。M24 段 5）。 */
export function FreeTransformIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <rect x="4" y="4" width="16" height="16" rx="1.5" strokeDasharray="3 2" />
      <circle cx="4" cy="4" r="1.5" fill="currentColor" />
      <circle cx="20" cy="4" r="1.5" fill="currentColor" />
      <circle cx="4" cy="20" r="1.5" fill="currentColor" />
      <circle cx="20" cy="20" r="1.5" fill="currentColor" />
    </Icon>
  );
}
