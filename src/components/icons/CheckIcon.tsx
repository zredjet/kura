import { Icon, type IconProps } from './Icon';

/** 選んでいる項目のマーク。 */
export function CheckIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M5 12l5 5 9-10" />
    </Icon>
  );
}
