import { Icon, type IconProps } from './Icon';

/** 背景を削除（非破壊マスク。ImageMlSubject.html 準拠）。 */
export function RemoveBgIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <rect x="3.8" y="3.8" width="16.4" height="16.4" rx="3" />
      <circle cx="12" cy="9.3" r="2.3" />
      <path d="M8.2 17.3c.9-3 2.3-4.1 3.8-4.1s2.9 1.1 3.8 4.1" />
    </Icon>
  );
}
