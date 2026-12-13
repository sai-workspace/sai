import { Navigate, type RouteObject } from "react-router";
import { AppShell } from "@/components/app-shell";
import { BotDetailPage } from "@/features/bots/bot-detail-page";
import { InboxPage } from "@/features/inbox/inbox-page";
import { UpNextPage } from "@/features/up-next/up-next-page";
import {
  FullPageRouteErrorSurface,
  PanelRouteErrorSurface,
} from "./route-error-surfaces";
import { InitialAppLoading } from "./route-loading-surface";

/** 无参数，返回以网关配对为入口、共享导航和面板错误边界的业务路由。 */
export function createAppRoutes(): RouteObject[] {
  return [
    {
      path: "/",
      Component: AppShell,
      HydrateFallback: InitialAppLoading,
      ErrorBoundary: FullPageRouteErrorSurface,
      children: [
        {
          ErrorBoundary: PanelRouteErrorSurface,
          children: [
            { index: true, element: <Navigate replace to="/chat" /> },
            {
              path: "chat/:botId?",
              lazy: async () => ({
                Component: (await import("@/features/chat/chat-page")).ChatPage,
              }),
            },
            { path: "bots", element: <Navigate replace to="/chat" /> },
            { path: "bots/:botId", Component: BotDetailPage },
            {
              path: "items",
              lazy: async () => ({
                Component: (await import("@/features/items/items-page"))
                  .ItemsPage,
              }),
            },
            {
              path: "wechat",
              lazy: async () => ({
                Component: (await import("@/features/wechat/wechat-page"))
                  .WechatPage,
              }),
            },
            { path: "inbox", Component: InboxPage },
            { path: "up-next", Component: UpNextPage },
            { path: "sessions", element: <Navigate replace to="/chat" /> },
            {
              path: "*",
              loader: () => {
                throw new Response(null, { status: 404 });
              },
            },
          ],
        },
      ],
    },
  ];
}
