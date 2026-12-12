import { Skeleton } from "@/components/ui/skeleton";
import { Spinner } from "@/components/ui/spinner";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";

/** 无参数，返回路由初始化时的居中连接指示器。 */
export function InitialAppLoading() {
  const t = useT();
  return (
    <div
      role="status"
      className="route-loading-surface grid min-h-dvh place-items-center bg-app-surface text-app-muted"
    >
      <Spinner size={20} />
      <span className="sr-only">{t(m.booting)}</span>
    </div>
  );
}

/** 无参数，返回延迟显示的列表加载骨架，短请求不闪烁。 */
export function RouteLoadingSurface() {
  const t = useT();
  return (
    <div
      role="status"
      aria-busy="true"
      aria-label={t(m.loading)}
      className="route-loading-surface mx-auto w-full max-w-4xl p-5"
    >
      {[1, 2, 3].map((i) => (
        <div className="flex items-center gap-3 py-4" key={i}>
          <Skeleton className="size-9 shrink-0" />
          <div className="flex flex-1 flex-col gap-2">
            <Skeleton className="h-3 w-1/4" />
            <Skeleton className="h-2 w-1/2" />
          </div>
        </div>
      ))}
    </div>
  );
}
