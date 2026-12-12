import { BubbleChatIcon, Search01Icon } from "@hugeicons/core-free-icons";
import { useState } from "react";
import { RouteLoadingSurface } from "@/app/route-loading-surface";
import { EmptyState } from "@/components/empty-state";
import { ErrorNotice } from "@/components/error-notice";
import { PageHeader } from "@/components/page-header";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Icon } from "@/components/ui/icon";
import { ModalDialog } from "@/components/ui/modal-dialog";
import { WorkerPermissionCard } from "@/features/workers/worker-permission-card";
import { WorkerTimeline } from "@/features/workers/worker-timeline";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { useTimeSince } from "@/lib/time-since";
import { SessionStatePill } from "./session-state-pill";
import { useSessions, useSessionHistory } from "./session-queries";
import type { SessionOverviewDto } from "./session-types";

/** 根据会话摘要和关闭回调返回只读历史弹窗，关闭后停止获取历史。 */
function SessionHistory({
  session,
  onClose,
}: {
  session: SessionOverviewDto;
  onClose: () => void;
}) {
  const history = useSessionHistory(session.sessionId, session.live);
  const t = useT();
  return (
    <ModalDialog
      size="lg"
      title={
        <span className="block truncate">
          {session.title || session.sessionId}
        </span>
      }
      description={
        <span className="block truncate">
          {session.backend} · {session.cwd}
        </span>
      }
      onClose={onClose}
      closeOnBackdrop
    >
      <section
        className="flex h-[min(65dvh,38rem)] flex-col [overflow-wrap:anywhere]"
        aria-label={t(m.history)}
      >
        {history.isPending && <RouteLoadingSurface />}
        {history.isError && (
          <ErrorNotice
            error={history.error}
            retry={history.refetch}
            stale={!!history.data}
          />
        )}
        {history.data && (
          <>
            <div className="max-h-32 shrink-0 overflow-y-auto">
              {history.data.pendingPermissions?.map((request) => (
                <WorkerPermissionCard
                  key={request.requestId}
                  request={request}
                />
              ))}
            </div>
            <WorkerTimeline timeline={history.data.timeline} />
          </>
        )}
      </section>
    </ModalDialog>
  );
}

/** 根据会话摘要和打开回调返回含状态、后端与更新时间的列表行。 */
function SessionRow({
  session,
  onOpen,
}: {
  session: SessionOverviewDto;
  onOpen: () => void;
}) {
  const updated = useTimeSince(session.updatedAt);
  const t = useT();
  return (
    <Button
      tone="ghost"
      onClick={onOpen}
      className="!h-auto w-full !justify-start gap-3 !rounded-xl !border-0 !px-3 !py-3 text-left hover:!bg-app-hover"
    >
      <span className="hidden size-8 shrink-0 place-items-center rounded-lg bg-muted sm:grid">
        <Icon icon={BubbleChatIcon} size={18} />
      </span>
      <span className="min-w-0 flex-1">
        <span className="block truncate text-sm font-medium text-app-ink">
          {session.title || session.sessionId}
        </span>
        <span className="mt-1 block truncate text-xs text-app-muted">
          {session.currentModel || session.backendBadge || session.backend} ·{" "}
          {session.cwd}
        </span>
        {session.pendingDecisions > 0 && (
          <span className="text-xs text-app-warning">
            {t(m.pendingCount, { count: session.pendingDecisions })}
          </span>
        )}
      </span>
      <span className="flex shrink-0 flex-col items-end gap-1 sm:flex-row sm:items-center sm:gap-4">
        <SessionStatePill state={session.state} />
        <time
          className="max-w-28 truncate text-right text-xs text-app-muted sm:w-28"
          title={updated.full}
        >
          {updated.label}
        </time>
      </span>
    </Button>
  );
}

/** 无参数，返回支持本地搜索和按需查看历史的会话列表。 */
export function SessionsPage() {
  const t = useT();
  const sessions = useSessions();
  const [term, setTerm] = useState("");
  const [selected, setSelected] = useState<SessionOverviewDto>();
  const needle = term.trim().toLowerCase();
  const visible = sessions.data?.filter((session) =>
    [
      session.title,
      session.sessionId,
      session.backend,
      session.cwd,
      session.currentModel,
    ].some((field) => field?.toLowerCase().includes(needle)),
  );
  return (
    <>
      <PageHeader title={t(m.sessions)} />
      <div className="min-h-0 flex-1 overflow-y-auto">
        <section className="mx-auto max-w-5xl px-2 py-4 sm:px-6 sm:py-6 lg:px-10">
          <div className="mx-3 mb-1 flex items-center justify-between gap-4 border-b border-app-border pb-3">
            <span className="shrink-0 text-xs text-app-muted">
              {visible && t(m.sessionCount, { count: visible.length })}
            </span>
            <Field
              label={t(m.searchSessions)}
              placeholder={t(m.searchSessions)}
              value={term}
              onChange={(event) => setTerm(event.target.value)}
              suffix={<Icon icon={Search01Icon} className="text-app-muted" />}
              className="min-w-0 max-w-60 [&>label]:sr-only [&_span]:pointer-events-none"
            />
          </div>
          {sessions.isPending && <RouteLoadingSurface />}
          {sessions.isError && (
            <ErrorNotice
              error={sessions.error}
              retry={sessions.refetch}
              stale={!!sessions.data}
            />
          )}
          {visible?.map((session) => (
            <SessionRow
              session={session}
              key={session.sessionId}
              onOpen={() => setSelected(session)}
            />
          ))}
          {visible?.length === 0 && (
            <EmptyState
              label={t(needle ? m.noResults : m.noSessions)}
              icon={BubbleChatIcon}
            />
          )}
        </section>
      </div>
      {selected && (
        <SessionHistory
          session={
            sessions.data?.find(
              (row) => row.sessionId === selected.sessionId,
            ) ?? selected
          }
          onClose={() => setSelected(undefined)}
        />
      )}
    </>
  );
}
