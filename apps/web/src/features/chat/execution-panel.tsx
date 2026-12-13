import { useQuery } from "@tanstack/react-query";
import { useEffect } from "react";
import { Button } from "@/components/ui/button";
import { ErrorNotice } from "@/components/error-notice";
import { WorkerTimeline } from "@/features/workers/worker-timeline";
import type { TimelineItemDto } from "@/features/workers/worker-types";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { getList } from "@/lib/api/http";

/** 【网页对话】【执行侧栏】按会话 session 读取工具与计划，running 控制更新间隔，close 关闭面板，返回侧栏。 */
export function ExecutionPanel({
  session, running, close,
}: {
  session: string;
  running: boolean;
  close: () => void;
}) {
  const t = useT();
  const log = useQuery({
    queryKey: ["bot-execution", session],
    gcTime: 0,
    refetchInterval: running ? 2000 : 8000,
    queryFn: async ({ signal }) => {
      const rows = await getList<TimelineItemDto>(
        "sessions/" + encodeURIComponent(session) + "/history", "timeline", signal,
      );
      return rows.filter((row) => row.kind === "tool" || row.kind === "plan");
    },
  });
  const { refetch } = log;
  useEffect(() => {
    if (!running) void refetch({ cancelRefetch: false });
  }, [running, refetch]);

  return (
    <aside
      aria-label={t(m.executionLog)}
      className="absolute inset-y-0 right-0 z-10 flex w-full max-w-full flex-col border-l border-app-border bg-app-surface text-sm sm:w-96 xl:static xl:w-[min(30vw,28rem)] xl:shrink-0"
    >
      <header className="flex h-(--app-header-height) shrink-0 items-center justify-between border-b border-app-border px-4">
        <h2 className="font-semibold">{t(m.executionLog)}</h2>
        <Button tone="ghost" size="compact" onClick={close}>{t(m.close)}</Button>
      </header>
      {log.isError ? (
        <ErrorNotice error={log.error} retry={refetch} />
      ) : log.data ? (
        <WorkerTimeline timeline={log.data} />
      ) : (
        <p className="p-4 text-app-muted">{t(m.loading)}</p>
      )}
    </aside>
  );
}
