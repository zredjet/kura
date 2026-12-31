import { Icon, type IconProps } from './Icon';

/** 柔らかいブラシ（画像エディタのツール：M23 ブラシグループ）。 */
export function SoftBrushIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M18.4 3.6a2.1 2.1 0 0 1 2.8 2.8L12.5 15l-3.5-3.5z" />
      <path d="M9 11.5C6.5 12 5 14 5 16.2c0 1.4-1 2.3-2 2.8 1.5 1 4.2 1.2 6.2-.2 1.7-1.1 2.4-2.8 2.3-4.3" />
    </Icon>
  );
}
