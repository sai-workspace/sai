import { useParams } from "react-router";
import { RouteLoadingSurface } from "@/app/route-loading-surface";
import { PageHeader } from "@/components/page-header";
import { EmptyState } from "@/components/empty-state";
import { ErrorNotice } from "@/components/error-notice";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { BotChatButton } from "@/features/chat/bot-chat-button";
import { WorkerList } from "@/features/workers/worker-list";
import { BotMetaPanel } from "./bot-meta-panel";
import { useBots, useBotRuntimes } from "./bot-queries";

/** 无参数，从路由读取机器人标识，返回运行概览和独立的进程面板。 */
export function BotDetailPage() {
  const { botId } = useParams();
  const bots = useBots();
  const statuses = useBotRuntimes();
  const t = useT();
  const bot = bots.data?.find((item) => item.id === botId);
  return (
    <>
      <PageHeader title={bot?.name || botId || t(m.bots)} back>
        {bot && <BotChatButton bot={bot} runtime={statuses.data?.get(bot.id)} />}
      </PageHeader>
      {bots.isError && (
        <ErrorNotice
          error={bots.error}
          retry={bots.refetch}
          stale={!!bots.data}
        />
      )}
      {statuses.isError && (
        <ErrorNotice
          error={statuses.error}
          retry={statuses.refetch}
          stale={!!statuses.data}
        />
      )}
      {bots.isPending ? (
        <RouteLoadingSurface />
      ) : bot ? (
        <>
          <BotMetaPanel
            bot={bot}
            runtime={statuses.data?.get(bot.id)}
            known={!!statuses.data}
          />
          <WorkerList key={bot.id} botId={bot.id} />
        </>
      ) : (
        !bots.isError && <EmptyState label={t(m.notFound)} />
      )}
    </>
  );
}
