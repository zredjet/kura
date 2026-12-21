import { Icon, type IconProps } from './Icon';

/** 非表示（レイヤー可視スイッチ OFF。M22 段 6）。 */
export function EyeOffIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M10.6 6.2A10.7 10.7 0 0 1 12 6c6.5 0 10 6 10 6a17.6 17.6 0 0 1-3.1 3.9" />
      <path d="M6.6 6.6A17.6 17.6 0 0 0 2 12s3.5 6 10 6a10.4 10.4 0 0 0 5.4-1.6" />
      <path d="M3 3l18 18" />
    </Icon>
  );
}
