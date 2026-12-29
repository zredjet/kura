import { Icon, type IconProps } from './Icon';

/** ベクターペンツール（P・3 次ベジェパス、ドットペンと明確区別する万年筆ペン先）。 */
export function VectorPenIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M12 19l7-7 3 3-7 7-3-3z" />
      <path d="M18 13l-1.5-7.5L2 2l3.5 14.5L13 18l5-5z" />
      <path d="M2 2l7.586 7.586" />
      <circle cx="11" cy="11" r="1.5" />
    </Icon>
  );
}
