import { Icon, type IconProps } from './Icon';

/** 遠近の補正（画像エディタのツール：台形 4 隅を指定して正面へ起こす。M24 段 5）。 */
export function PerspectiveIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <polygon points="6,4 18,4 21,20 3,20" />
      <path d="M12 4v16M4.5 12h15" />
    </Icon>
  );
}
