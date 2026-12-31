import { Icon, type IconProps } from './Icon';

/** 移動・変形（画像エディタのツール：レイヤーを移動・拡大縮小する。M22 段 5）。 */
export function MoveIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M12 2v20M2 12h20" />
      <path d="m9 5 3-3 3 3M9 19l3 3 3-3M5 9l-3 3 3 3M19 9l3 3-3 3" />
    </Icon>
  );
}
