import { Icon, type IconProps } from './Icon';

/** 覆い焼き（画像エディタのツール：M23 修正ブラシグループ）。 */
export function DodgeIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <circle cx="13.5" cy="9.5" r="5" />
      <path d="M9.8 13.2L4.5 18.5" />
    </Icon>
  );
}
