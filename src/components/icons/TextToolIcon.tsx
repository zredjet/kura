import { Icon, type IconProps } from './Icon';

/** 文字ツール（T）。 */
export function TextToolIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M5 6V4h14v2" />
      <path d="M12 4v16" />
      <path d="M9 20h6" />
    </Icon>
  );
}
