import { Icon, type IconProps } from './Icon';

/** 焼き込み（画像エディタのツール：M23 修正ブラシグループ）。 */
export function BurnIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M8 14.5c0-3.2 2.2-5 4-7.5 1.8 2.5 4 4.3 4 7.5a4 4 0 0 1-8 0z" />
      <path d="M10.5 15.5a1.5 1.5 0 0 0 3 0" />
    </Icon>
  );
}
