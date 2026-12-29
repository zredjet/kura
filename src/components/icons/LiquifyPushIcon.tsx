import { Icon, type IconProps } from './Icon';

/** ゆがみ：押し出し（M24 段 6。承認モック `ImageTransform.html` 準拠）。 */
export function LiquifyPushIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M4 12h14" />
      <path d="M13 7l5 5-5 5" />
    </Icon>
  );
}
