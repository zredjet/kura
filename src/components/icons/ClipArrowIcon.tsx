import { Icon, type IconProps } from './Icon';

/** クリッピングマスク矢印（↳。M22 段 6）。 */
export function ClipArrowIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M7 4v8a3 3 0 0 0 3 3h7" />
      <path d="m13 11 4 4-4 4" />
    </Icon>
  );
}
