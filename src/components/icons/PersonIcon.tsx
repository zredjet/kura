import { Icon, type IconProps } from './Icon';

/** 人物を選択（ImageMlSubject.html 準拠）。 */
export function PersonIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <circle cx="12" cy="7.8" r="3.5" />
      <path d="M5.7 19.5c.9-3.6 3.3-5.2 6.3-5.2s5.4 1.6 6.3 5.2" />
    </Icon>
  );
}
