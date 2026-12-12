import type { KeyboardEvent, ReactElement, ReactNode } from "react";

import { cn } from "@/lib/cn";

export interface SegmentedTab<K extends string> {
  id: K;
  label: ReactNode;

  wrap?: (tab: ReactElement) => ReactNode;
}

export const segmentedTrackClassName =
  "inline-flex w-fit max-w-full items-center gap-0.5 self-start rounded-lg bg-muted p-0.5";

/** 根据选中状态返回分段按钮样式。 */
export function segmentedItemClassName(selected: boolean) {
  return cn(
    "inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md px-3 text-xs font-medium transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed motion-reduce:transition-none",
    selected
      ? "bg-card text-foreground shadow-sm"
      : "text-muted-foreground hover:text-foreground",
  );
}

/** 接收选项、当前值和切换回调，返回可用方向键切换的标签组。 */
export function SegmentedTabs<K extends string>({
  className,
  disabled = false,
  items,
  label,
  onChange,
  value,
}: {
  className?: string;
  disabled?: boolean;
  items: readonly SegmentedTab<K>[];
  label: string;
  onChange: (id: K) => void;
  value: K;
}) {
  /** 根据键盘事件及当前焦点处理选项切换，无返回值。 */
  function handleKeyDown(
    event: KeyboardEvent<HTMLButtonElement>,
    index: number,
  ) {
    if (disabled) return;
    if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
    event.preventDefault();
    const step = event.key === "ArrowRight" ? 1 : -1;
    const nextIndex = (index + step + items.length) % items.length;
    const next = items[nextIndex];
    if (!next) return;
    onChange(next.id);
    const tabs = event.currentTarget
      .closest('[role="tablist"]')
      ?.querySelectorAll<HTMLButtonElement>('[role="tab"]');
    tabs?.[nextIndex]?.focus();
  }

  return (
    <div
      aria-label={label}
      className={cn(segmentedTrackClassName, className)}
      role="tablist"
    >
      {items.map((item, index) => {
        const selected = item.id === value;
        const tab = (
          <button
            aria-selected={selected}
            className={segmentedItemClassName(selected)}
            disabled={disabled}
            onClick={() => {
              if (disabled) return;
              onChange(item.id);
            }}
            onKeyDown={(event) => handleKeyDown(event, index)}
            role="tab"
            tabIndex={selected ? 0 : -1}
            type="button"
          >
            {item.label}
          </button>
        );
        return (
          <span className="inline-flex shrink-0" key={item.id}>
            {item.wrap ? item.wrap(tab) : tab}
          </span>
        );
      })}
    </div>
  );
}
