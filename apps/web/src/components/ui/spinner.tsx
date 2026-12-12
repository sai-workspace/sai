import type { ComponentPropsWithoutRef } from "react";

const SPINNER_BARS = Array.from({ length: 12 }, (_, index) => index);

/** 接收尺寸和容器属性，返回十二条辐线组成的加载指示器。 */
export function Spinner({
  className = "",
  size = 16,
  style,
  ...props
}: Omit<ComponentPropsWithoutRef<"span">, "children"> & {
  size?: number;
}) {
  return (
    <span
      aria-hidden="true"
      className={`town-spinner shrink-0 text-current ${className}`}
      style={{ width: size, height: size, ...style }}
      {...props}
    >
      {SPINNER_BARS.map((bar) => (
        <span
          key={bar}
          style={{
            transform: `rotate(${bar * 30}deg)`,
            animationDelay: `${(bar - 12) / 10}s`,
          }}
        />
      ))}
    </span>
  );
}
