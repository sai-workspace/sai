import { useSearchParams } from "react-router";
import { RouteLoadingSurface } from "@/app/route-loading-surface";
import { EmptyState } from "@/components/empty-state";
import { ErrorNotice } from "@/components/error-notice";
import { PageHeader } from "@/components/page-header";
import { Select, SelectItem } from "@/components/ui/select";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { useBots } from "@/features/bots/bot-queries";
import { InboxItem } from "./inbox-item";
import { useInbox } from "./inbox-queries";

/** 无参数，从地址读取机器人筛选条件，返回待处理事项及其只读详情。 */
export function InboxPage() {
  const t = useT();
  const [params, setParams] = useSearchParams();
  const id = params.get("bot_id") ?? "";
  const bots = useBots();
  const inbox = useInbox(id);
  return (
    <>
      <PageHeader title={t(m.inbox)} />
      <div className="min-h-0 flex-1 overflow-y-auto">
        <section className="mx-auto max-w-4xl px-4 py-4 sm:px-8 sm:py-6">
          <div className="flex items-center justify-between gap-3 border-b border-app-border pb-3">
            <h2 className="shrink-0 text-xs text-app-muted">
              {inbox.data && t(m.items, { count: inbox.data.length })}
            </h2>
            <Select
              aria-label={t(m.filterByBot)}
              variant="pill"
              align="right"
              value={id}
              onValueChange={(value) =>
                setParams(value ? { bot_id: value } : {})
              }
            >
              <SelectItem value="">{t(m.allBots)}</SelectItem>
              {id && !bots.data?.some((bot) => bot.id === id) && (
                <SelectItem value={id}>{id}</SelectItem>
              )}
              {bots.data?.map((bot) => (
                <SelectItem key={bot.id} value={bot.id}>
                  {bot.name}
                </SelectItem>
              ))}
            </Select>
          </div>
          {bots.isError && (
            <ErrorNotice
              error={bots.error}
              retry={bots.refetch}
              stale={!!bots.data}
            />
          )}
          {inbox.isError && (
            <ErrorNotice
              error={inbox.error}
              retry={inbox.refetch}
              stale={!!inbox.data}
            />
          )}
          {inbox.isPending && <RouteLoadingSurface />}
          {inbox.data?.map((item) => (
            <InboxItem key={item.id} item={item} />
          ))}
          {inbox.data?.length === 0 && <EmptyState label={t(m.noInbox)} />}
        </section>
      </div>
    </>
  );
}
