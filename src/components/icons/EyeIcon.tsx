import { Icon, type IconProps } from './Icon';

/** 表示中（レイヤー可視スイッチ ON。M22 段 6）。 */
export function EyeIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M2 12s3.5-6 10-6 10 6 10 6-3.5 6-10 6-10-6-10-6Z" />
      <circle cx="12" cy="12" r="3" />
    </Icon>
  );
}
