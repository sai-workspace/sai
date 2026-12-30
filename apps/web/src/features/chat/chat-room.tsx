import { useQuery } from "@tanstack/react-query";
import { useState, useRef, useEffect, type ReactNode } from "react";
import { Link } from "react-router";
import { ErrorNotice } from "@/components/error-notice";
import { Button, buttonClassName } from "@/components/ui/button";
import { ModalDialog } from "@/components/ui/modal-dialog";
import { WorkerList } from "@/features/workers/worker-list";
import type { BotConfig, BotRuntimeStatus } from "@/features/bots/bot-types";
import { BotStatusPill } from "@/features/bots/bot-status-pill";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { useGateway } from "@/app/runtime";
import { outbox } from "./chat-outbox";
import { historyPage } from "./chat-api";
import { BotChatButton } from "./bot-chat-button";
import { ExecutionPanel } from "./execution-panel";
import { ChatComposer, type Draft } from "./chat-composer";
import { ChatDecisions } from "./chat-decisions";
import { ChatTimeline } from "./chat-timeline";
import { useChatStream } from "./use-chat-stream";
import type { SharedSession } from "./shared-sessions";

/** 【网页对话】【会话视图】按联系人类型订阅普通会话或 Bot，隔离草稿、历史和审批。 */
export function ChatRoom({
  bot,
  runtime,
  nav,
  initial,
  save,
  onVisible,
}: {
  bot: BotConfig | SharedSession;
  runtime?: BotRuntimeStatus;
  nav: ReactNode;
  initial?: Draft;
  save: (id: string, draft: Draft) => void;
  onVisible: (id?: string) => void;
}) {
  const t = useT();
  const [draft, setDraft] = useState<Draft>(
    initial ?? { text: "", images: [] },
  );
  const outboxKey = JSON.stringify([useGateway().data?.deviceId, bot.id]);
  const changed = useRef(false);
  useEffect(() => {
    if (initial) return;
    let active = true;
    void outbox(outboxKey).then((pending) => {
      if (active && !changed.current && pending) setDraft(pending);
    });
    return () => {
      active = false;
    };
  }, [outboxKey, initial]);
  const [logOpen, setLogOpen] = useState(false);
  const [tasks, setTasks] = useState(false);
  const shared = "sessionId" in bot;
  const sessionId = shared ? bot.sessionId : runtime?.online ? runtime.session_id : undefined;
  const online = !!sessionId;
  const { snapshot, phase, send, reconnect } = useChatStream(sessionId, !shared);
  const past = useQuery({
    queryKey: ["bot-history", bot.id],
    enabled: !online,
    gcTime: 0,
    queryFn: ({ signal }) => historyPage(bot.id, undefined, signal),
  });
  /** 【网页对话】【编辑消息】接收编辑结果，在联系人之间隔离尚未发送的内容。 */
  function update(next: Draft) {
    changed.current = true;
    if (draft.retryId && !next.retryId)
      void outbox(outboxKey, undefined, draft.retryId);
    setDraft(next);
    save(bot.id, next);
  }
  const timeline = snapshot?.timeline ?? past.data;
  return (
    <div className="relative flex min-w-0 flex-1">
      <section className="flex min-h-0 min-w-0 flex-1 flex-col bg-app-surface">
        <header className="flex h-(--app-header-height) shrink-0 items-center gap-1 border-b border-app-border px-2 sm:gap-2 sm:px-4">
          {nav}
          <h1 title={bot.name} className="min-w-0 truncate text-sm font-semibold">
            {bot.name}
          </h1>
          <div className="hidden sm:block">
            {shared ? (
              <span className="text-xs text-app-muted">{bot.backend}</span>
            ) : <BotStatusPill runtime={runtime} known={!!runtime} />}
          </div>
          <span className="flex-1" />
          {online && (
            <Button
              tone={logOpen ? "secondary" : "ghost"}
              size="compact"
              aria-expanded={logOpen}
              onClick={() => setLogOpen(!logOpen)}
            >
              {t(m.executionLog)}
            </Button>
          )}
          {!shared && <>
          <Button tone="ghost" size="compact" onClick={() => setTasks(true)}>
            {t(m.tasks)}
            {!!runtime?.active_workers && (
              <span className="text-app-info">{runtime.active_workers}</span>
            )}
            {!!runtime?.pending_approvals && (
              <span className="size-1.5 rounded-full bg-app-warning" />
            )}
          </Button>
          <Link
            to={`/bots/${encodeURIComponent(bot.id)}`}
            className={buttonClassName({ tone: "ghost", size: "compact" })}
          >
            {t(m.profile)}
          </Link>
          </>}
        </header>
        {!shared && tasks && (
          <ModalDialog
            size="xl"
            title={bot.name + " · " + t(m.botTasks)}
            onClose={() => setTasks(false)}
            closeOnBackdrop
          >
            <div className="flex h-[min(70dvh,42rem)] min-w-0 flex-col">
              <WorkerList botId={bot.id} />
            </div>
          </ModalDialog>
        )}
        {online && phase === "offline" && !snapshot ? (
          <div className="flex-1" />
        ) : !online && past.isError ? (
          <ErrorNotice error={past.error} retry={past.refetch} />
        ) : (
          <ChatTimeline
            bot={bot}
            items={timeline}
            activity={
              online &&
              phase === "ready" &&
              snapshot?.state === "running" &&
              snapshot.activity !== "replying" &&
              !snapshot.pendingPermissions.length &&
              !snapshot.pendingElicitations.length
                ? snapshot.activity
                : undefined
            }
            onVisible={onVisible}
          />
        )}
        <div className="chat-width shrink-0 pb-[max(1rem,env(safe-area-inset-bottom))] pt-1">
          {online && phase !== "ready" && (
            <div
              role="status"
              className="mb-2 flex items-center gap-2 text-xs text-app-muted"
            >
              {t(
                phase === "offline"
                  ? m.disconnected
                  : phase === "retrying"
                    ? m.reconnecting
                    : m.loading,
              )}
              {phase === "offline" && (
                <Button size="compact" onClick={reconnect}>
                  {t(m.retryConnection)}
                </Button>
              )}
            </div>
          )}
          {!shared && runtime && !online && (
            <div className="mb-2 flex items-center justify-between gap-2 text-sm">
              <span>{t(m.botOffline)}</span>
              <BotChatButton bot={bot} runtime={runtime} />
            </div>
          )}
          {snapshot && (
            <ChatDecisions
              snapshot={snapshot}
              send={send}
              disabled={!online || phase !== "ready"}
            />
          )}
          {!shared && !runtime && (
            <div className="mb-1 text-xs text-app-muted">{t(m.loading)}</div>
          )}
          <ChatComposer
            outboxKey={outboxKey}
            draft={draft}
            update={update}
            send={send}
            snapshot={snapshot}
            disabled={!online || phase !== "ready"}
          />
        </div>
      </section>
      {logOpen && sessionId && (
        <ExecutionPanel
          key={sessionId}
          session={sessionId}
          running={snapshot?.state === "running"}
          close={() => setLogOpen(false)}
        />
      )}
    </div>
  );
}
