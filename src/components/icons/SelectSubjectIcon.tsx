import { Icon, type IconProps } from './Icon';

/** 被写体・人物選択（左レール枠 5・ポップオーバー。ImageMlSubject.html 準拠）。 */
export function SelectSubjectIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M12 3.3v3M12 17.7v3M3.3 12h3M17.7 12h3" />
      <circle cx="12" cy="9.6" r="3.2" />
      <path d="M7.2 18.9c.9-2.8 2.7-4.2 4.8-4.2s3.9 1.4 4.8 4.2" />
    </Icon>
  );
}
