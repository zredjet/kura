import { Icon, type IconProps } from './Icon';

/** コピースタンプ（画像エディタのツール：M23 修復・スタンプグループ）。 */
export function CloneStampIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M5 19h14" />
      <path d="M6.5 16h11a1.5 1.5 0 0 0-1.5-1.5h-2.2V11a3 3 0 1 0-3.6 0v3.5H8A1.5 1.5 0 0 0 6.5 16z" />
    </Icon>
  );
}
