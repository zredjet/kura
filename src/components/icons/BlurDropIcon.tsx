import { Icon, type IconProps } from './Icon';

/** ぼかし（画像エディタのツール：M23 修正ブラシグループ）。 */
export function BlurDropIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M12 3.5C9.2 7.5 6 10.7 6 14a6 6 0 0 0 12 0c0-3.3-3.2-6.5-6-10.5z" />
    </Icon>
  );
}
