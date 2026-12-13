import { Outlet, useLocation } from "react-router";
import { RouteLoadingSurface } from "@/app/route-loading-surface";
import { useGateway } from "@/app/runtime";
import { ConnectionBanner } from "@/features/connection/connection-banner";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { MobileNavigation } from "./mobile-navigation";
import { PageHeader } from "./page-header";

/** 【网关】【页面访问】无参数，按配对状态返回业务页面或连接提示，未配对时不发起业务查询。 */
export function AppShell() {
  const gateway = useGateway();
  const { pathname } = useLocation();
  const t = useT();
  const title =
    pathname === "/items"
      ? m.workItems
      : pathname === "/wechat"
        ? m.wxTitle
        : pathname === "/inbox"
          ? m.inbox
          : pathname === "/up-next"
            ? m.upNext
            : pathname.startsWith("/bots")
              ? m.bots
              : m.chat;
  return (
    <MobileNavigation>
      {gateway.isSuccess && gateway.data.authenticated ? (
        <Outlet key={gateway.data.deviceId} />
      ) : (
        <>
          <PageHeader title={t(title)} />
          {gateway.isPending ? <RouteLoadingSurface /> : <ConnectionBanner />}
        </>
      )}
    </MobileNavigation>
  );
}
