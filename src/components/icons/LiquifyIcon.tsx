import { Icon, type IconProps } from './Icon';

/** ゆがみ（画像エディタのツール：ブラシで画素を押し広げて変形する。M24 段 5）。 */
export function LiquifyIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M12 12c0-2 1.8-3 3-2 1.8 1.5.5 5-2 5.5-3.5.7-6.5-2.2-6-6 .6-4.5 5-7 9.2-5.5" />
    </Icon>
  );
}
