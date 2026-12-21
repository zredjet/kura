import { Icon, type IconProps } from './Icon';

/** シャープ（画像エディタの道具：M23 修正ブラシ組）。 */
export function SharpenIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M12 3.5L4.5 19.5h15z" />
    </Icon>
  );
}
