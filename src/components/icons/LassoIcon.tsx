import { Icon, type IconProps } from './Icon';

/** 投げ縄選択のアイコン。 */
export function LassoIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M6.2 14.2c-2.6-2-2.6-6.2.5-8.4 3.4-2.4 9.5-2.1 12.1.8 2.3 2.6 1.5 6.8-2.2 8.2-2.6 1-5.8.6-8.4-.4" />
      <circle cx="7.5" cy="16.5" r="1.8" />
      <path d="M7.5 18.3c0 1.4.8 2.4 2.2 2.7" />
    </Icon>
  );
}
