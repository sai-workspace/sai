import type { ReactNode } from "react";

type StatusPillTone = "danger" | "info" | "neutral" | "success" | "warning";

/** 根据内容和状态色调返回带圆点的徽标。 */
export function StatusPill({
  children,
  tone = "neutral",
}: {
  children: ReactNode;
  tone?: StatusPillTone;
}) {
  return <span className={`town-badge town-badge-${tone}`}>{children}</span>;
}
