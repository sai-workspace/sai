import { isRouteErrorResponse, Link, useRouteError } from "react-router";
import { Button, buttonClassName } from "@/components/ui/button";
import { BrandMark } from "@/components/ui/brand-mark";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";

/** 无参数，返回初始化失败时仍可独立渲染的整页重试入口。 */
export function FullPageRouteErrorSurface() {
  const t = useT();
  return (
    <main
      role="alert"
      className="flex min-h-dvh flex-col items-center justify-center gap-4 bg-app-canvas px-6 text-center"
    >
      <BrandMark className="size-9" />
      <h1 className="text-lg">{t(m.error)}</h1>
      <Button tone="primary" size="large" onClick={() => location.reload()}>
        {t(m.retry)}
      </Button>
    </main>
  );
}

/** 无参数，返回保留导航的路由错误提示及恢复入口。 */
export function PanelRouteErrorSurface() {
  const t = useT();
  const error = useRouteError();
  const missing = isRouteErrorResponse(error) && error.status === 404;
  return (
    <div
      role="alert"
      className="flex flex-1 flex-col items-center justify-center gap-4"
    >
      <h2 className="text-base font-medium">
        {t(missing ? m.missing : m.error)}
      </h2>
      {missing ? (
        <Link to="/bots" className={buttonClassName()}>
          {t(m.previous)}
        </Link>
      ) : (
        <Button onClick={() => location.reload()}>{t(m.retry)}</Button>
      )}
    </div>
  );
}
