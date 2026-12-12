import { Navigate, type RouteObject } from "react-router";
import { AppShell } from "@/components/app-shell";
import { BotsPage } from "@/features/bots/bots-page";
import { BotDetailPage } from "@/features/bots/bot-detail-page";
import { InboxPage } from "@/features/inbox/inbox-page";
import { UpNextPage } from "@/features/up-next/up-next-page";
import { SessionsPage } from "@/features/sessions/sessions-page";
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
              path: "chat/:sessionId?",
              lazy: async () => ({ Component: (await import("@/features/chat/chat-page")).ChatPage }),
            },
            { path: "bots", Component: BotsPage },
            { path: "bots/:botId", Component: BotDetailPage },
            { path: "inbox", Component: InboxPage },
            { path: "up-next", Component: UpNextPage },
            { path: "sessions", Component: SessionsPage },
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
