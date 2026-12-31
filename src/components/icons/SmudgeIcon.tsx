import { Icon, type IconProps } from './Icon';

/** 指先（画像エディタのツール：M23 修正ブラシグループ）。 */
export function SmudgeIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M12 4.5a1.5 1.5 0 0 1 3 0V12" />
      <path d="M9.5 11V8.5a1.5 1.5 0 0 1 2.5-1" />
      <path d="M15 9.5a1.5 1.5 0 0 1 3 0V14a5.5 5.5 0 0 1-5.5 5.5H11a5 5 0 0 1-4.2-2.3L5 14.3a1.4 1.4 0 0 1 2.2-1.7L9.5 14" />
    </Icon>
  );
}
