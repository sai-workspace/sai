import { HugeiconsIcon, type IconSvgElement } from "@hugeicons/react";

export type { IconSvgElement };

/** 根据图标、尺寸和样式返回匹配笔画粗细的矢量图标。 */
export function Icon({
  className,
  icon,
  size = 16,
}: {
  className?: string;
  icon: IconSvgElement;
  size?: number;
}) {
  return (
    <HugeiconsIcon
      aria-hidden="true"
      className={className}
      icon={icon}
      size={size}
      strokeWidth={size >= 20 ? 1.5 : 2}
    />
  );
}
