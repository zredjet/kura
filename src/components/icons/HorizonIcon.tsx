import { Icon, type IconProps } from './Icon';

/** 水平（水準器の水平線。傾き・回転の水平を提案。M19 段 7）。 */
export function HorizonIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M3 12h18" />
      <path d="M7.5 16.5L12 12l4.5 4.5" />
      <path d="M9 8h6" />
    </Icon>
  );
}
