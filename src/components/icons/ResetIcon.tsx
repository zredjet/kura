import { Icon, type IconProps } from './Icon';

/** リセット（反時計回りの矢印。操作の引数を既定に戻す。M19 段 7）。 */
export function ResetIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M4 12a8 8 0 1 0 2.3-5.6L4 8.7" />
      <path d="M4 4v4.7h4.7" />
    </Icon>
  );
}
