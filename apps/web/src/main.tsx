import { QueryClientProvider } from "@tanstack/react-query";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { createBrowserRouter } from "react-router";
import { RouterProvider } from "react-router/dom";
import "@fontsource-variable/geist";
import "@fontsource-variable/roboto-slab";
import "@/app/globals.css";
import { createAppQueryClient } from "@/app/query-client";
import { FullPageRouteErrorSurface } from "@/app/route-error-surfaces";
import { InitialAppLoading } from "@/app/route-loading-surface";
import { createAppRoutes } from "@/app/router";
import { RuntimeProvider } from "@/app/runtime";
import { loadHanFont, restoreLanguage } from "@/i18n/language";

loadHanFont(navigator.languages);
const root = createRoot(document.getElementById("root")!);

/** 【网页】【启动】无参数，依次恢复语言、创建查询客户端并挂载路由，返回启动完成的异步结果。 */
async function startBrowserApp() {
  // 1. 在首次渲染前恢复语言，避免切换时出现英文闪烁
  await restoreLanguage();
  root.render(
    <StrictMode>
      <InitialAppLoading />
    </StrictMode>,
  );
  // 2. 将网关配对状态和查询缓存共享给所有页面
  const client = createAppQueryClient();
  const router = createBrowserRouter(createAppRoutes(), {
    basename: import.meta.env.BASE_URL,
  });
  root.render(
    <StrictMode>
      <QueryClientProvider client={client}>
        <RuntimeProvider>
          <RouterProvider router={router} />
        </RuntimeProvider>
      </QueryClientProvider>
    </StrictMode>,
  );
}

void startBrowserApp().catch(() => root.render(<FullPageRouteErrorSurface />));
