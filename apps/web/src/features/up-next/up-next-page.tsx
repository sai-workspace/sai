import { Calendar03Icon } from "@hugeicons/core-free-icons";
import { RouteLoadingSurface } from "@/app/route-loading-surface";
import { EmptyState } from "@/components/empty-state";
import { ErrorNotice } from "@/components/error-notice";
import { PageHeader } from "@/components/page-header";
import { commonMessages as m } from "@/i18n/messages";
import { formatLocale } from "@/i18n/language";
import { useTranslation } from "@/i18n/use-translation";
import { dayKey, formatDateTime } from "@/lib/date-format";
import { useUpNext } from "./up-next-queries";
import { UpNextRow } from "./up-next-row";

/** 无参数，按浏览器当地日期分组，返回即将执行的计划队列。 */
export function UpNextPage() {
  const { t, language } = useTranslation();
  const queue = useUpNext();
  const today = new Date();
  const tomorrow = new Date(today);
  tomorrow.setDate(today.getDate() + 1);
  const groups = new Map<string, NonNullable<typeof queue.data>>();
  for (const item of queue.data ?? []) {
    const key = dayKey(new Date(item.next_fire_at));
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key)?.push(item);
  }
  return (
    <>
      <PageHeader title={t(m.upNext)} />
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto max-w-4xl space-y-6 px-4 py-5 sm:px-8 sm:py-6">
          {queue.isError && (
            <ErrorNotice
              error={queue.error}
              retry={queue.refetch}
              stale={!!queue.data}
            />
          )}
          {queue.isPending && <RouteLoadingSurface />}
          {Array.from(groups, ([day, items]) => (
            <section key={day}>
              <h2 className="flex items-center gap-3 border-b border-app-border pb-2 text-xs font-medium text-app-muted">
                {day === dayKey(today)
                  ? t(m.today)
                  : day === dayKey(tomorrow)
                    ? t(m.tomorrow)
                    : null}
                <time dateTime={day}>
                  {formatDateTime(
                    items[0]!.next_fire_at,
                    { dateStyle: "full" },
                    formatLocale(language),
                  )}
                </time>
              </h2>
              <ul>
                {items.map((item) => (
                  <UpNextRow
                    item={item}
                    key={item.bot_id + "/" + item.automation_id}
                  />
                ))}
              </ul>
            </section>
          ))}
          {queue.data?.length === 0 && (
            <EmptyState label={t(m.noPlans)} icon={Calendar03Icon} />
          )}
        </div>
      </div>
    </>
  );
}
