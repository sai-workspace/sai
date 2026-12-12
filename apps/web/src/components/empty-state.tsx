import { InboxIcon } from "@hugeicons/core-free-icons";
import { Icon, type IconSvgElement } from "./ui/icon";

/** 根据提示内容和可选图标返回列表空状态。 */
export function EmptyState({
  label,
  icon = InboxIcon,
}: {
  label: string;
  icon?: IconSvgElement;
}) {
  return (
    <div
      className="flex flex-col items-center gap-3 px-5 py-16 text-center text-sm text-app-muted"
      role="status"
    >
      <Icon icon={icon} size={24} />
      {label}
    </div>
  );
}
