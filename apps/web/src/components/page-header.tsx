import type { ReactNode } from "react";
import { ArrowLeft01Icon } from "@hugeicons/core-free-icons";
import { Link } from "react-router";
import { useGateway } from "@/app/runtime";
import { ConnectionBanner } from "@/features/connection/connection-banner";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { MobileNavigationButton } from "./mobile-navigation";
import { buttonClassName } from "./ui/button";
import { Icon } from "./ui/icon";

/** 根据页面标题和返回标记渲染固定高度页头，附带窄屏菜单与网关状态。 */
export function PageHeader({
  title,
  back = false,
  showGateway = true,
  children,
}: {
  title: string;
  back?: boolean | string;
  showGateway?: boolean;
  children?: ReactNode;
}) {
  const gateway = useGateway();
  const t = useT();
  return (
    <header className="flex h-(--app-header-height) shrink-0 items-center gap-3 border-b border-app-border/70 px-4 md:px-6">
      <MobileNavigationButton />
      {back && (
        <Link
          className={buttonClassName({ size: "icon", tone: "ghost" })}
          aria-label={t(m.previous)}
          to={typeof back === "string" ? back : "/chat"}
        >
          <Icon icon={ArrowLeft01Icon} size={18} />
        </Link>
      )}
      <h1 className="min-w-0 flex-1 truncate text-sm font-semibold md:text-base">
        {title}
      </h1>
      {children}
      {showGateway && gateway.isSuccess && gateway.data.authenticated && (
        <ConnectionBanner />
      )}
    </header>
  );
}
