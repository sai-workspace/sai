import { Robot01Icon } from "@hugeicons/core-free-icons";
import { useState } from "react";
import { RouteLoadingSurface } from "@/app/route-loading-surface";
import { EmptyState } from "@/components/empty-state";
import { ErrorNotice } from "@/components/error-notice";
import { PageHeader } from "@/components/page-header";
import { SegmentedTabs } from "@/components/ui/segmented-tabs";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { BotCard } from "./bot-card";
import { useBots, useBotRuntimes } from "./bot-queries";

/** 无参数，按本地筛选条件合并档案和运行数据，返回机器人列表。 */
export function BotsPage() {
  const t = useT();
  const bots = useBots();
  const runtimes = useBotRuntimes();
  const [filter, setFilter] = useState<"all" | "online">("all");
  const visible = bots.data?.filter(
    (bot) => filter === "all" || runtimes.data?.get(bot.id)?.online,
  );
  return (
    <>
      <PageHeader title={t(m.bots)} />
      <div className="min-h-0 flex-1 overflow-y-auto">
        <section className="mx-auto max-w-5xl px-2 py-4 sm:px-6 sm:py-6 lg:px-10">
          <div className="mb-4 flex items-center justify-between px-3">
            <h2 className="flex items-baseline gap-2 font-medium">
              {t(filter === "all" ? m.allBots : m.online)}
              <span className="text-xs text-app-muted">{visible?.length}</span>
            </h2>
            <SegmentedTabs
              label={t(m.filterByStatus)}
              value={filter}
              onChange={setFilter}
              items={[
                { id: "all", label: t(m.all) },
                { id: "online", label: t(m.online) },
              ]}
            />
          </div>
          {bots.isError && (
            <ErrorNotice
              error={bots.error}
              retry={bots.refetch}
              stale={!!bots.data}
            />
          )}
          {runtimes.isError && (
            <ErrorNotice
              error={runtimes.error}
              retry={runtimes.refetch}
              stale={!!runtimes.data}
            />
          )}
          {bots.isPending || (filter === "online" && runtimes.isPending) ? (
            <RouteLoadingSurface />
          ) : visible?.length ? (
            <>
              <div className="mb-1 hidden items-center gap-4 border-b border-app-border px-3 pb-2 text-xs text-app-muted md:flex">
                <span className="flex-1">{t(m.bots)}</span>
                <span className="w-32">{t(m.model)}</span>
                <span className="w-28 text-right">{t(m.activeWorkers)}</span>
                <span className="w-28 text-right">{t(m.pending)}</span>
                <span className="w-4" />
              </div>
              {visible.map((bot) => (
                <BotCard
                  key={bot.id}
                  bot={bot}
                  runtime={runtimes.data?.get(bot.id)}
                  known={!!runtimes.data}
                />
              ))}
            </>
          ) : (
            visible &&
            !(filter === "online" && runtimes.isError) && (
              <EmptyState
                icon={Robot01Icon}
                label={t(filter === "all" ? m.noBots : m.noOnline)}
              />
            )
          )}
        </section>
      </div>
    </>
  );
}
