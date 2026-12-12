import {
  Add01Icon,
  BubbleChatIcon,
  Search01Icon,
} from "@hugeicons/core-free-icons";
import { useState } from "react";
import { NavLink } from "react-router";
import { ErrorNotice } from "@/components/error-notice";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Icon } from "@/components/ui/icon";
import { Spinner } from "@/components/ui/spinner";
import { useBots, useBotRuntimes } from "@/features/bots/bot-queries";
import { useSessions } from "@/features/sessions/session-queries";
import type { SessionOverviewDto } from "@/features/sessions/session-types";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { useTimeSince } from "@/lib/time-since";
import { cn } from "@/lib/cn";
import { BotChatButton } from "./bot-chat-button";

/** 【网页对话】【最近会话】接收会话概览和切换回调，返回当前会话链接及状态。 */
function ChatLink({
  session,
  onOpen,
}: {
  session: SessionOverviewDto;
  onOpen: () => void;
}) {
  const t = useT();
  const time = useTimeSince(session.updatedAt);
  const label = session.title || t(m.newChat);
  return (
    <NavLink
      to={`/chat/${encodeURIComponent(session.sessionId)}`}
      onClick={onOpen}
      title={label}
      className={({ isActive }) =>
        cn(
          "flex min-h-10 items-center gap-2 rounded-lg px-2 text-sm hover:bg-app-hover",
          isActive && "bg-card font-medium shadow-sm",
        )
      }
    >
      {session.state === "running" ? (
        <Spinner size={15} />
      ) : (
        <Icon icon={BubbleChatIcon} className="shrink-0 text-app-muted" />
      )}
      <span className="min-w-0 flex-1 truncate">{label}</span>
      {session.pendingDecisions ? (
        <span className="text-xs text-app-warning">{t(m.waiting)}</span>
      ) : (
        <time
          className="shrink-0 text-[0.6875rem] font-normal text-app-muted"
          title={time.full}
        >
          {time.label}
        </time>
      )}
    </NavLink>
  );
}

/** 【网页对话】【会话导航】接收当前会话标识和切换回调，返回可搜索的机器人及会话列表。 */
export function ChatSidebar({
  sessionId,
  onOpen,
}: {
  sessionId?: string;
  onOpen: () => void;
}) {
  const sessions = useSessions();
  const bots = useBots();
  const runtime = useBotRuntimes();
  const [query, setQuery] = useState("");
  const [limit, setLimit] = useState(40);
  const t = useT();
  const search = query.trim().toLowerCase();
  const people = bots.data?.filter((bot) =>
    [bot.name, bot.id].some((s) => s.toLowerCase().includes(search)),
  );
  const botIds = new Set(
    bots.data?.map(
      (bot) => runtime.data?.get(bot.id)?.session_id || `bot_${bot.id}`,
    ),
  );
  const chats = sessions.data?.filter(
    (session) =>
      !botIds.has(session.sessionId) &&
      [
        session.title,
        session.cwd,
        session.sessionId,
        session.currentModel,
      ].some((s) => s?.toLowerCase().includes(search)),
  );
  return (
    <div className="flex h-full min-h-0 flex-col gap-3 px-3 pb-4">
      <div className="flex h-(--app-header-height) shrink-0 items-center gap-2 px-1">
        <h2 className="flex-1 text-base font-semibold">{t(m.chat)}</h2>
        <NavLink
          className="flex h-8 items-center gap-1 rounded-full bg-card px-3 text-xs font-medium shadow-sm hover:bg-app-hover"
          onClick={onOpen}
          to="/chat"
          end
        >
          <Icon icon={Add01Icon} size={15} />
          {t(m.newChat)}
        </NavLink>
      </div>
      <Field
        label={t(m.searchSessions)}
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        placeholder={t(m.searchSessions)}
        suffix={<Icon icon={Search01Icon} className="text-app-muted" />}
        className="-mt-2 [&>label]:sr-only [&_span]:pointer-events-none"
        inputClassName="!min-h-8 !rounded-lg !border-transparent !bg-card/80 !text-xs"
      />
      <nav
        aria-label={t(m.openHistory)}
        className="min-h-0 flex-1 overflow-y-auto px-0.5"
      >
        {!!people?.length && (
          <section className="mb-5">
            <h3 className="px-2 py-2 text-xs font-medium text-app-muted">
              {t(m.bots)}
            </h3>
            {people.map((bot) => (
              <BotChatButton
                key={bot.id}
                bot={bot}
                runtime={runtime.data?.get(bot.id)}
                active={
                  sessionId ===
                  (runtime.data?.get(bot.id)?.session_id || `bot_${bot.id}`)
                }
                row
                onOpen={onOpen}
              />
            ))}
          </section>
        )}
        {bots.isError && (
          <ErrorNotice error={bots.error} retry={bots.refetch} />
        )}
        <h3 className="px-2 py-2 text-xs font-medium text-app-muted">
          {t(m.recent)}
        </h3>
        {sessions.isPending && <Spinner className="m-2" />}
        {sessions.isError && (
          <ErrorNotice error={sessions.error} retry={sessions.refetch} />
        )}
        {chats?.slice(0, limit).map((session) => (
          <ChatLink key={session.sessionId} session={session} onOpen={onOpen} />
        ))}
        {chats && chats.length > limit && (
          <Button
            tone="ghost"
            className="w-full"
            onClick={() => setLimit((n) => n + 40)}
          >
            {t(m.more)}
          </Button>
        )}
        {chats?.length === 0 && (
          <p className="px-2 py-1 text-xs leading-5 text-app-muted">
            {t(search ? m.noResults : m.newSessionHint)}
          </p>
        )}
      </nav>
    </div>
  );
}
