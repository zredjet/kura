import { Icon, type IconProps } from './Icon';

/** ワープ（画像エディタのツール：制御格子で曲線的に変形する。M24 段 5）。 */
export function WarpIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M3 6c6-2 12 2 18 0M3 12c6-2 12 2 18 0M3 18c6-2 12 2 18 0M6 3v18M12 3v18M18 3v18" />
    </Icon>
  );
}
