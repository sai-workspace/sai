import { Menu01Icon } from "@hugeicons/core-free-icons";
import {
  createContext,
  useContext,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { useLocation } from "react-router";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { AppRail } from "./app-rail";
import { Button } from "./ui/button";
import { Icon } from "./ui/icon";

const OpenMobileNavigationContext = createContext<() => void>(() => {});

/** 无参数，返回窄屏下打开导航抽屉的图标按钮。 */
export function MobileNavigationButton() {
  const open = useContext(OpenMobileNavigationContext);
  const t = useT();
  return (
    <Button
      aria-label={t(m.openNav)}
      className="md:hidden"
      onClick={open}
      size="icon"
      tone="ghost"
    >
      <Icon icon={Menu01Icon} size={16} />
    </Button>
  );
}

/** 接收页面内容，返回支持键盘关闭、焦点恢复和断点切换的响应式外壳。 */
export function MobileNavigation({ children }: { children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const { pathname } = useLocation();
  const t = useT();
  const drawer = useRef<HTMLElement>(null);

  useEffect(() => {
    setOpen(false);
  }, [pathname]);

  useEffect(() => {
    if (!open) return;
    // 1. 抽屉打开时将焦点限制在导航区域
    const previous = document.activeElement;
    const desktop = matchMedia("(min-width: 48rem)");
    drawer.current
      ?.querySelector<HTMLElement>("[aria-current=page],button")
      ?.focus();
    /** 进入宽屏时关闭抽屉，无参数和返回值。 */
    function close() {
      setOpen(false);
    }
    /** 接收键盘事件，按 Escape 退出抽屉，无返回值。 */
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") close();
    }
    desktop.addEventListener("change", close);
    window.addEventListener("keydown", onKey);
    // 2. 关闭时撤销监听并恢复菜单按钮的焦点
    return () => {
      desktop.removeEventListener("change", close);
      window.removeEventListener("keydown", onKey);
      if (previous instanceof HTMLElement) previous.focus();
    };
  }, [open]);

  return (
    <OpenMobileNavigationContext.Provider value={() => setOpen(true)}>
      <div className="flex h-dvh min-h-0 overflow-hidden bg-app-surface">
        {open && (
          <Button
            className="!fixed inset-0 z-30 !m-0 !h-auto !rounded-none !border-none !bg-(--app-overlay) backdrop-blur-sm md:hidden"
            aria-label={t(m.closeNav)}
            tabIndex={-1}
            onClick={() => setOpen(false)}
          />
        )}
        <AppRail
          mobileOpen={open}
          onClose={() => setOpen(false)}
          drawer={drawer}
        />
        <main
          inert={open}
          className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden [overflow-wrap:anywhere]"
        >
          {children}
        </main>
      </div>
    </OpenMobileNavigationContext.Provider>
  );
}
