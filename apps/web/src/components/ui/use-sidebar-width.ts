import {
  type CSSProperties,
  type HTMLAttributes,
  useEffect,
  useRef,
  useState,
} from "react";

import { commonMessages } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";

const savedWidthListeners = new Map<string, Set<(width: number) => void>>();

/** 根据存储键、默认宽度及可调范围返回侧栏样式、引用和拖动属性。 */
export function useSidebarWidth(
  storageKey: string,
  defaultWidth: number,
  {
    min = 200,
    max = 360,
    edge = "right",
  }: { min?: number; max?: number; edge?: "left" | "right" } = {},
) {
  const t = useT();
  const direction = edge === "right" ? 1 : -1;
  const [preference, setPreference] = useState(() => ({
    storageKey,
    width: readWidth(storageKey, defaultWidth, min, max),
  }));
  const width =
    preference.storageKey === storageKey
      ? preference.width
      : readWidth(storageKey, defaultWidth, min, max);
  useEffect(() => {
    const listeners = savedWidthListeners.get(storageKey) ?? new Set();
    savedWidthListeners.set(storageKey, listeners);
    const listener = (saved: number) =>
      setPreference({ storageKey, width: saved });
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
      if (listeners.size === 0) savedWidthListeners.delete(storageKey);
    };
  }, [storageKey]);
  const drag = useRef<{
    pointerId: number;
    startX: number;
    startWidth: number;
    width: number;
  } | null>(null);

  const styleRef = useRef<HTMLElement | null>(null);

  /** 限制并保存传入的宽度，通知共享侧栏，无返回值。 */
  function updateWidth(next: number) {
    const clamped = clampWidth(next, min, max);
    setPreference({ storageKey, width: clamped });
    try {
      localStorage.setItem(storageKey, String(clamped));
    } catch {}
    savedWidthListeners.get(storageKey)?.forEach((listener) => {
      listener(clamped);
    });
  }

  /** 保存本次拖动的最终宽度，无参数和返回值。 */
  function finishResize() {
    if (!drag.current) return;
    updateWidth(drag.current.width);
    drag.current = null;
  }

  const handleProps: HTMLAttributes<HTMLDivElement> = {
    "aria-orientation": "vertical",
    "aria-valuemin": min,
    "aria-valuemax": max,
    "aria-valuenow": width,
    className: `sidebar-resize-handle sidebar-resize-handle-${edge}`,
    onDoubleClick: () => updateWidth(defaultWidth),
    onKeyDown: (event) => {
      const step = event.shiftKey ? 32 : 8;
      const next =
        event.key === "ArrowLeft"
          ? width - step * direction
          : event.key === "ArrowRight"
            ? width + step * direction
            : event.key === "Home"
              ? min
              : event.key === "End"
                ? max
                : undefined;
      if (next === undefined) return;
      event.preventDefault();
      updateWidth(next);
    },
    onPointerDown: (event) => {
      if (event.button !== 0 || drag.current) return;

      event.preventDefault();
      drag.current = {
        pointerId: event.pointerId,
        startWidth: width,
        startX: event.clientX,
        width,
      };
      event.currentTarget.setPointerCapture?.(event.pointerId);
    },
    onPointerMove: (event) => {
      const active = drag.current;
      if (!active || active.pointerId !== event.pointerId) return;
      active.width = clampWidth(
        active.startWidth + (event.clientX - active.startX) * direction,
        min,
        max,
      );
      styleRef.current?.style.setProperty(
        "--sidebar-width",
        `${active.width}px`,
      );
      event.currentTarget.setAttribute("aria-valuenow", String(active.width));
    },
    onPointerUp: (event) => {
      if (drag.current?.pointerId !== event.pointerId) return;
      finishResize();
      if (event.currentTarget.hasPointerCapture?.(event.pointerId)) {
        event.currentTarget.releasePointerCapture(event.pointerId);
      }
    },
    onLostPointerCapture: finishResize,
    onPointerCancel: finishResize,
    role: "separator",
    tabIndex: 0,
    title: t(commonMessages.resizeHint),
  };

  return {
    handleProps,
    styleRef,
    style: { "--sidebar-width": `${width}px` } as CSSProperties,
  };
}

/** 根据最小值和最大值返回范围内的整数宽度。 */
function clampWidth(width: number, min: number, max: number) {
  return Math.min(max, Math.max(min, Math.round(width)));
}

/** 根据存储键和范围返回有效的侧栏宽度，无法读取时使用默认值。 */
function readWidth(
  key: string,
  defaultWidth: number,
  min: number,
  max: number,
) {
  try {
    const raw = localStorage.getItem(key);
    const value = raw ? Number(raw) : defaultWidth;
    return Number.isFinite(value) && value > 0
      ? clampWidth(value, min, max)
      : defaultWidth;
  } catch {
    return defaultWidth;
  }
}
