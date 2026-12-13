import {
  BubbleChatIcon,
  CheckListIcon,
  MessageMultiple01Icon,
  Calendar03Icon,
  Cancel01Icon,
  InboxIcon,
  LanguageSkillIcon,
  SidebarLeftIcon,
  Tick02Icon,
} from "@hugeicons/core-free-icons";
import { useState, type Ref } from "react";
import { NavLink } from "react-router";
import { LANGUAGES, setLanguage } from "@/i18n/language";
import { commonMessages as m } from "@/i18n/messages";
import { useTranslation } from "@/i18n/use-translation";
import { cn } from "@/lib/cn";
import { ActionMenu } from "./ui/action-menu";
import { BrandMark } from "./ui/brand-mark";
import { Button } from "./ui/button";
import { Icon } from "./ui/icon";

const links = [
  { to: "/chat", label: m.chat, icon: BubbleChatIcon },
  { to: "/items", label: m.workItems, icon: CheckListIcon },
  { to: "/inbox", label: m.inbox, icon: InboxIcon },
  { to: "/up-next", label: m.upNext, icon: Calendar03Icon },
  { to: "/wechat", label: m.wechat, icon: MessageMultiple01Icon },
];

/** 接收抽屉状态、关闭回调和节点引用，返回一级入口和语言菜单。 */
export function AppRail({
  mobileOpen,
  onClose,
  drawer,
}: {
  mobileOpen: boolean;
  onClose: () => void;
  drawer: Ref<HTMLElement>;
}) {
  const { language, t } = useTranslation();
  const [wide, setWide] = useState(false);
  const expanded = mobileOpen || wide;
  return (
    <aside
      aria-label={t(m.nav)}
      ref={drawer}
      data-expanded={expanded}
      className={cn(
        "app-navigation fixed inset-y-0 left-0 z-40 flex max-w-[86vw] shrink-0 bg-card transition-[transform,visibility] motion-reduce:transition-none md:relative md:visible md:max-w-none md:translate-x-0",
        expanded ? "w-[220px]" : "w-(--app-rail-width)",
        mobileOpen ? "visible translate-x-0" : "invisible -translate-x-full",
      )}
    >
      <nav
        className="app-primary-navigation flex min-h-0 shrink-0 flex-col bg-card"
        aria-label={t(m.nav)}
      >
        <div className="primary-navigation-topbar">
          {expanded && (
            <>
              <BrandMark className="room-brand-mark shrink-0" decorative />
              <span className="flex-1 text-center text-sm font-medium">
                SAI
              </span>
            </>
          )}
          <Button
            className="primary-navigation-toggle !m-0 !size-8 !rounded-full !border-0 !p-0"
            size="icon"
            tone="ghost"
            aria-label={t(expanded ? m.closeNav : m.openNav)}
            aria-expanded={expanded}
            onClick={() => (mobileOpen ? onClose() : setWide(!wide))}
          >
            {expanded ? (
              <Icon
                icon={mobileOpen ? Cancel01Icon : SidebarLeftIcon}
                size={20}
              />
            ) : (
              <>
                <BrandMark
                  className="room-brand-mark primary-navigation-toggle-logo"
                  decorative
                />
                <span className="primary-navigation-toggle-glyph">
                  <Icon icon={SidebarLeftIcon} size={20} />
                </span>
              </>
            )}
          </Button>
        </div>
        <div className="primary-navigation-items min-h-0 flex-1">
          {links.map(({ to, label, icon }) => (
            <NavLink
              key={to}
              to={to}
              aria-label={t(label)}
              onClick={onClose}
              className={({ isActive }) =>
                cn(
                  "room-rail-link flex select-none items-center",
                  isActive ? "text-app-ink" : "text-app-muted",
                )
              }
            >
              <Icon
                icon={icon}
                className="pointer-events-none size-5 shrink-0"
                size={20}
              />
              <span className="primary-navigation-label truncate">
                {t(label)}
              </span>
            </NavLink>
          ))}
        </div>
        <div className="primary-navigation-footer flex shrink-0 flex-col gap-2.5">
          <ActionMenu
            label={t(m.language)}
            placement="top-start"
            buttonClassName="flex min-h-8 min-w-8 items-center justify-center gap-2 rounded-full px-1.5 text-app-muted hover:bg-app-hover hover:text-app-ink"
            menuClassName="app-popover-card fixed z-[100] w-40 p-1"
            trigger={
              <>
                <Icon icon={LanguageSkillIcon} size={20} />
                {expanded && <span>{t(m.language)}</span>}
              </>
            }
            items={LANGUAGES.map(({ tag, name }) => ({
              label: name,
              icon: language === tag ? <Icon icon={Tick02Icon} /> : <span />,
              onSelect: () => void setLanguage(tag),
            }))}
          />
        </div>
      </nav>
    </aside>
  );
}
