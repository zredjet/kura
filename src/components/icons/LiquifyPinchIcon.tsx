import { Icon, type IconProps } from './Icon';

/** ゆがみ：収縮（M24 段 6。承認モック `ImageTransform.html` 準拠）。 */
export function LiquifyPinchIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <circle cx="12" cy="12" r="2.2" />
      <path d="M4 4l4 4M20 4l-4 4M4 20l4-4M20 20l-4-4" />
    </Icon>
  );
}
