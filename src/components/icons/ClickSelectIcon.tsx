import { Icon, type IconProps } from './Icon';

/** AI クリック選択（左レール枠 5・ポップオーバー。M32b-3）。 */
export function ClickSelectIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <circle cx="11" cy="11" r="6.5" strokeDasharray="2.6 2.2" />
      <path d="M11 8.2v5.6M8.2 11h5.6" />
      <path d="M16.2 16.2l4.3 4.3" />
    </Icon>
  );
}
