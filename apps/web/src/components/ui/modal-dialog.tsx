import { Cancel01Icon } from "@hugeicons/core-free-icons";
import {
  type ReactNode,
  type Ref,
  useEffect,
  useEffectEvent,
  useId,
  useRef,
} from "react";

import { Icon } from "@/components/ui/icon";
import { commonMessages } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";

export type DialogSize = "sm" | "md" | "lg" | "xl";

interface DialogCloseButtonProps {
  onClick: () => void;
  ref?: Ref<HTMLButtonElement>;
}

/** 根据点击回调和引用返回对话框关闭按钮。 */
export function DialogCloseButton({ onClick, ref }: DialogCloseButtonProps) {
  const t = useT();
  return (
    <button
      aria-label={t(commonMessages.close)}
      className="app-dialog-close"

      onClick={onClick}
      ref={ref}
      type="button"
    >
      <Icon icon={Cancel01Icon} size={16} />
    </button>
  );
}

const focusableSelector = [
  "button:not([disabled])",
  "[href]",
  'input:not([disabled]):not([type="hidden"])',
  "select:not([disabled])",
  "textarea:not([disabled])",
  '[tabindex]:not([tabindex="-1"])',
].join(", ");

/** 在给定容器中查找首个可聚焦元素，未找到时返回空值。 */
function firstFocusable(root: Element | null): HTMLElement | null {
  if (!root) {
    return null;
  }

  for (const element of root.querySelectorAll<HTMLElement>(focusableSelector)) {
    if (!element.closest("[inert]")) {
      return element;
    }
  }

  return null;
}

/** 接收标题、内容、页脚和关闭回调，返回管理焦点的模态对话框。 */
export function ModalDialog({
  ariaLabel,
  children,
  className = "",
  closeOnBackdrop = false,
  description,
  footer,
  headerActions,
  onClose,
  size,
  title,
}: {
  ariaLabel?: string;
  children: ReactNode;
  className?: string;
  closeOnBackdrop?: boolean;

  description?: ReactNode;

  footer?: ReactNode;

  headerActions?: ReactNode;
  onClose: () => void;

  size?: DialogSize;

  title?: ReactNode;
}) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const closeFromBackdrop = useEffectEvent(() => onClose());
  const headingId = useId();
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  const standard = title !== undefined;

  useEffect(() => {
    const dialog = dialogRef.current;

    if (!dialog) {
      return;
    }

    if (typeof dialog.showModal === "function") {
      if (!dialog.open) {
        dialog.showModal();

        const close = closeButtonRef.current;
        const focused = document.activeElement;
        const header = dialog.querySelector(".app-dialog-header");
        if (
          close &&
          focused instanceof HTMLElement &&
          header?.contains(focused)
        ) {
          const target =
            dialog.querySelector<HTMLElement>("[data-autofocus]") ??
            firstFocusable(dialog.querySelector(".app-dialog-body")) ??
            firstFocusable(dialog.querySelector(".app-dialog-footer")) ??
            close;

          focused.blur();
          target.focus({ focusVisible: false });
        }
      }
    } else {
      dialog.setAttribute("open", "");
    }

    return () => {
      if (dialog.open && typeof dialog.close === "function") {
        dialog.close();
      } else {
        dialog.removeAttribute("open");
      }
    };
  }, []);

  useEffect(() => {
    const dialog = dialogRef.current;

    if (!dialog || !closeOnBackdrop) {
      return;
    }

    const handleBackdropClick = (event: MouseEvent) => {
      if (event.target === dialog) closeFromBackdrop();
    };
    dialog.addEventListener("click", handleBackdropClick);
    return () => dialog.removeEventListener("click", handleBackdropClick);
  }, [closeOnBackdrop]);

  return (
    <dialog
      aria-label={standard ? undefined : ariaLabel}
      aria-labelledby={standard ? headingId : undefined}
      className={`app-dialog ${standard ? "app-dialog-standard" : ""} ${className}`}
      data-size={size}
      onCancel={(event) => {
        event.preventDefault();
        onClose();
      }}
      ref={dialogRef}
    >
      {standard ? (
        <>
          <header className="app-dialog-header">
            <div className="app-dialog-title-row">
              <h2 className="app-dialog-title min-w-0 flex-1" id={headingId}>
                {title}
              </h2>
              {headerActions !== undefined ? (
                <div className="flex shrink-0 items-center gap-1">
                  {headerActions}
                  <DialogCloseButton onClick={onClose} ref={closeButtonRef} />
                </div>
              ) : (
                <DialogCloseButton onClick={onClose} ref={closeButtonRef} />
              )}
            </div>
            {description !== undefined ? (
              <p className="app-dialog-description">{description}</p>
            ) : null}
          </header>
          <div className="app-dialog-body">{children}</div>
          {footer !== undefined ? (
            <footer className="app-dialog-footer">{footer}</footer>
          ) : null}
        </>
      ) : (
        children
      )}
    </dialog>
  );
}
