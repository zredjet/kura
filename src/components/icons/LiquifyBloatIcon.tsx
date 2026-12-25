import { Icon, type IconProps } from './Icon';

/** ゆがみ：膨張（M24 段 6。承認モック `ImageTransform.html` 準拠）。 */
export function LiquifyBloatIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2v3M12 19v3M2 12h3M19 12h3" />
    </Icon>
  );
}
