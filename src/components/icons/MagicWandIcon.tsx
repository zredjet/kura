import { Icon, type IconProps } from './Icon';

/** 自動選択（魔法の杖）のアイコン。 */
export function MagicWandIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M4 20l11-11" />
      <path d="M15 4v2.5M15 11.5V14M10 9h2.5M17.5 9H20M11.6 5.6l1.7 1.7M16.7 10.7l1.7 1.7" />
    </Icon>
  );
}
