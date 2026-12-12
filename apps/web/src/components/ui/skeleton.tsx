import type { ComponentPropsWithoutRef } from "react";

/** 根据占位元素属性返回加载骨架。 */
export function Skeleton({
  className = "",
  ...props
}: ComponentPropsWithoutRef<"span">) {
  return (
    <span
      aria-hidden="true"
      className={`town-skeleton block rounded-lg bg-muted ${className}`}
      {...props}
    />
  );
}
