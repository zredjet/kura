import { Icon, type IconProps } from './Icon';

/** ゆがみ：復元（M24 段 6。承認モック `ImageTransform.html` 準拠）。 */
export function LiquifyReconstructIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M3 12a9 9 0 1 0 3-6.7L3 8" />
      <path d="M3 3v5h5" />
    </Icon>
  );
}
