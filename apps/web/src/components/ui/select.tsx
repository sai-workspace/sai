import { createPortal } from "react-dom";
import { suppressFollowUpClick } from "./action-menu";
import { ArrowDown01Icon } from "@hugeicons/core-free-icons";
import {
  Children,
  isValidElement,
  useLayoutEffect,
  type ReactElement,
  type ReactNode,
  type RefObject,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";

import { Icon } from "@/components/ui/icon";

export interface SelectItemProps {
  children: ReactNode;
  disabled?: boolean;

  group?: string;

  separated?: boolean;

  triggerLabel?: ReactNode;
  description?: string;
  value: string;
}

/** 根据选项、值和选择回调返回可用键盘操作的选择框。 */
export function Select({
  align,
  "aria-describedby": ariaDescribedBy,
  "aria-invalid": ariaInvalid,
  autoFocus,
  id,
  "aria-label": ariaLabel,
  children,
  className = "",
  disabled = false,
  onValueChange,
  placeholder,
  popupClassName,
  value,
  variant = "field",
}: {
  align?: "auto" | "left" | "right";
  "aria-describedby"?: string;
  "aria-invalid"?: boolean;
  autoFocus?: boolean;
  id?: string;
  "aria-label": string;
  children: ReactNode;
  className?: string;
  disabled?: boolean;
  onValueChange: (value: string) => void;
  placeholder?: string;
  popupClassName?: string;
  value: string;

  variant?: "field" | "pill" | "subtle";
}) {
  const triggerRef = useRef<HTMLButtonElement>(null);
  const listboxId = useId();
  const [open, setOpen] = useState(false);
  const options = useMemo(
    () =>
      Children.toArray(children).flatMap((child) =>
        isValidElement<SelectItemProps>(child) ? [child.props] : [],
      ),
    [children],
  );
  const selectedIndex = options.findIndex((option) => option.value === value);

  /** 根据焦点恢复标记收起下拉列表，无返回值。 */
  function close(focusTrigger = false) {
    setOpen(false);
    if (focusTrigger) requestAnimationFrame(() => triggerRef.current?.focus());
  }

  return (
    <>
      <button
        aria-controls={open ? listboxId : undefined}
        aria-expanded={open}
        aria-describedby={ariaDescribedBy}
        aria-invalid={ariaInvalid || undefined}
        aria-label={ariaLabel}

        autoFocus={autoFocus}
        className={`${
          variant === "pill"
            ? "select-pill min-w-0 text-left disabled:cursor-not-allowed disabled:opacity-50"
            : variant === "subtle"
              ? "inline-flex h-7 max-w-full min-w-0 items-center gap-1.5 rounded-lg bg-muted/65 px-2.5 text-left font-mono text-[0.6875rem] font-medium tracking-[-0.01em] text-foreground/80 transition-[color,background-color,box-shadow] duration-150 hover:bg-muted hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50 motion-reduce:transition-none"
              : "ui-field-control flex min-w-0 items-center justify-between gap-2 px-3 text-left text-sm text-foreground outline-none disabled:cursor-not-allowed disabled:opacity-50"
        } ${className}`}
        disabled={disabled}
        id={id}
        onClick={() => setOpen((current) => !current)}
        onKeyDown={(event) => {
          if (["ArrowDown", "ArrowUp", "Enter", " "].includes(event.key)) {
            event.preventDefault();
            setOpen(true);
          }
        }}
        ref={triggerRef}
        role="combobox"
        type="button"
        value={value}
      >
        <span
          className={`min-w-0 flex-1 truncate ${selectedIndex >= 0 ? "" : "text-app-placeholder"}`}
        >
          {options[selectedIndex]?.triggerLabel ??
            options[selectedIndex]?.children ??
            placeholder}
        </span>
        <Icon
          className={`shrink-0 text-muted-foreground transition-transform ${open ? "rotate-180" : ""}`}
          icon={ArrowDown01Icon}
          size={variant === "subtle" ? 12 : 14}
        />
      </button>
      {open ? (
        <SelectPopup
          align={align}
          className={popupClassName}
          id={listboxId}
          onChoose={(option) => {
            onValueChange(option.value);
            close(true);
          }}
          onClose={close}
          options={options}
          triggerRef={triggerRef}
          value={value}
        />
      ) : null}
    </>
  );
}

/** 接收选择项属性供父组件解析，本身返回空值。 */
export function SelectItem(_props: SelectItemProps): ReactElement | null {
  void _props;
  return null;
}

/** 按触发器位置、当前值和选项渲染列表浮层，通过回调通知选择或关闭。 */
function SelectPopup({
  align,
  id,
  value,
  triggerRef,
  options,
  onClose,
  onChoose,
  className,
}: {
  align?: "auto" | "left" | "right";
  id: string;
  value: string;
  triggerRef: RefObject<HTMLButtonElement | null>;
  options: SelectItemProps[];
  onClose: (restore?: boolean) => void;
  onChoose: (option: SelectItemProps) => void;
  className?: string;
}) {
  const popup = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const root = popup.current;
    const trigger = triggerRef.current;
    if (!root || !trigger) return;
    // 1. 根据触发器与视口边缘的距离选择展开方向
    const rect = trigger.getBoundingClientRect();
    root.style.minWidth = rect.width + "px";
    const { offsetWidth: width, offsetHeight: height } = root;
    const above =
      rect.bottom + 4 + height > innerHeight &&
      rect.top > innerHeight - rect.bottom;
    root.dataset.side = above ? "top" : "bottom";
    const x = align === "right" ? rect.right - width : rect.left;
    root.style.left = Math.max(6, Math.min(x, innerWidth - width - 6)) + "px";
    root.style.top =
      Math.max(6, above ? rect.top - height - 4 : rect.bottom + 4) + "px";
    // 2. 聚焦已选择的选项，并在外部点击或滚动时关闭浮层
    (
      root.querySelector<HTMLButtonElement>('[aria-selected="true"]:enabled') ??
      root.querySelector<HTMLButtonElement>("button:enabled")
    )?.focus({ preventScroll: true });
    /** 接收外部事件，忽略浮层内部的滚动和点击，无返回值。 */
    function dismiss(event: Event) {
      if (
        event.target instanceof Node &&
        (root?.contains(event.target) || trigger?.contains(event.target))
      )
        return;
      if (event instanceof PointerEvent) suppressFollowUpClick(event);
      onClose();
    }
    window.addEventListener("pointerdown", dismiss, true);
    window.addEventListener("resize", dismiss);
    window.addEventListener("scroll", dismiss, true);
    return () => {
      window.removeEventListener("pointerdown", dismiss, true);
      window.removeEventListener("resize", dismiss);
      window.removeEventListener("scroll", dismiss, true);
    };
  }, [align, onClose, triggerRef, value]);

  return createPortal(
    <div
      className={`dropdown-options fixed z-[100] max-w-[90vw] ${className ?? ""}`}
      ref={popup}
      onKeyDown={(event) => {
        if (event.key === "Escape" || event.key === "Tab") {
          event.stopPropagation();
          onClose(true);
          return;
        }
        const buttons = Array.from(
          event.currentTarget.querySelectorAll("button:enabled"),
        );
        const index = buttons.indexOf(event.target as Element);
        const moves: Record<string, number> = {
          ArrowDown: index + 1,
          ArrowUp: index - 1,
          Home: 0,
          End: buttons.length - 1,
        };
        const next = moves[event.key];
        if (next === undefined) return;
        event.preventDefault();
        (
          buttons[(next + buttons.length) % buttons.length] as
            HTMLElement | undefined
        )?.focus();
      }}
    >
      <div
        id={id}
        role="listbox"
        aria-label={triggerRef.current?.getAttribute("aria-label") ?? undefined}
        className="dropdown-options-list"
      >
        {options.map((option, i) => (
          <div key={option.value} role="presentation">
            {option.separated && (
              <div className="my-1 border-t border-border" />
            )}
            {option.group && options[i - 1]?.group !== option.group && (
              <div className="px-2 py-1 text-xs text-app-muted">
                {option.group}
              </div>
            )}
            <button
              className="dropdown-option"
              role="option"
              type="button"
              disabled={option.disabled}
              aria-selected={option.value === value}
              aria-labelledby={option.description ? `${id}-label-${i}` : undefined}
              aria-describedby={option.description ? `${id}-detail-${i}` : undefined}
              onClick={() => onChoose(option)}
            >
              <span className="dropdown-option-label truncate">
                {option.description ? (
                  <>
                    <span id={`${id}-label-${i}`} className="block font-medium">
                      {option.children}
                    </span>
                    <span
                      id={`${id}-detail-${i}`}
                      className="block text-xs whitespace-normal text-app-muted"
                    >
                      {option.description}
                    </span>
                  </>
                ) : (
                  option.children
                )}
              </span>
            </button>
          </div>
        ))}
      </div>
    </div>,
    triggerRef.current?.closest("dialog") ?? document.body,
  );
}
