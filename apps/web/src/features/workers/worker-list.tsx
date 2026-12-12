import { ComputerTerminal01Icon } from "@hugeicons/core-free-icons";
import { useState } from "react";
import { RouteLoadingSurface } from "@/app/route-loading-surface";
import { EmptyState } from "@/components/empty-state";
import { ErrorNotice } from "@/components/error-notice";
import { Select, SelectItem } from "@/components/ui/select";
import { useSidebarWidth } from "@/components/ui/use-sidebar-width";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { useWorkers, useWorkerSnapshots } from "./worker-queries";
import { WorkerRow, WorkerState } from "./worker-row";
import { WorkerTimeline } from "./worker-timeline";
import { WorkerControls } from "./worker-controls";

/** 【机器人】【进程面板】按机器人标识返回可调整宽度的进程列表和当前进程时间线。 */
export function WorkerList({ botId }: { botId: string }) {
  const t = useT();
  const [selected, setSelected] = useState<string>();
  const list = useWorkers(botId);
  const snapshots = useWorkerSnapshots(botId);
  const width = useSidebarWidth("sai.web.workers.width", 300, {
    min: 256,
    max: 420,
  });
  // 1. 详情响应包含全量摘要，避免较慢的列表请求恢复已移除的进程
  const details = snapshots.data?.workers;
  const workers = details?.map((item) => item.summary) ?? list.data ?? [];
  const active =
    workers.find((item) => item.worker_id === selected) ?? workers[0];
  const worker = details?.find(
    (item) => item.summary.worker_id === active?.worker_id,
  );
  // 2. 窄屏使用选择框，宽屏保留进程侧栏和独立滚动区
  return (
    <>
      {snapshots.isError && (
        <ErrorNotice
          error={snapshots.error}
          retry={snapshots.refetch}
          stale={!!details}
        />
      )}
      {list.isError && !details && (
        <ErrorNotice
          error={list.error}
          retry={list.refetch}
          stale={!!list.data}
        />
      )}
      {!active ? (
        snapshots.isPending || (!details && list.isPending) ? (
          <RouteLoadingSurface />
        ) : (
          (details || list.data) && (
            <EmptyState
              label={t(m.workerEmpty)}
              icon={ComputerTerminal01Icon}
            />
          )
        )
      ) : (
        <div className="flex min-h-0 flex-1">
          <aside
            ref={width.styleRef}
            style={width.style}
            className="relative hidden w-(--sidebar-width) max-w-[42%] shrink-0 flex-col border-r border-app-border/70 md:flex"
          >
            <h2 className="px-5 py-4 text-xs font-medium text-app-muted">
              {t(m.workers)} {workers.length}
            </h2>
            <div className="min-h-0 flex-1 overflow-y-auto px-2">
              {workers.map((item) => (
                <WorkerRow
                  key={item.worker_id}
                  worker={item}
                  active={item.worker_id === active.worker_id}
                  onSelect={() => setSelected(item.worker_id)}
                />
              ))}
            </div>
            <div {...width.handleProps} aria-label={t(m.resizeHint)} />
          </aside>
          <section
            className="flex min-h-0 min-w-0 flex-1 flex-col"
            aria-label={t(m.activity)}
          >
            <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 px-4 py-3 sm:px-6">
              <h2 className="hidden max-w-[50%] truncate font-semibold md:block">
                {active.name || active.worker_id}
              </h2>
              <Select
                aria-label={t(m.workers)}
                className="max-w-[55%] md:hidden"
                value={active.worker_id}
                onValueChange={setSelected}
              >
                {workers.map((item) => (
                  <SelectItem key={item.worker_id} value={item.worker_id}>
                    {item.name || item.worker_id}
                  </SelectItem>
                ))}
              </Select>
              <WorkerState
                status={
                  worker?.pendingPermission
                    ? "waiting_permission"
                    : worker?.busy
                      ? "running"
                      : active.status
                }
              />
              <span className="ml-auto text-xs text-app-muted">
                {t(m.turns)} {active.turns_completed} · {t(m.tools)}{" "}
                {active.tool_calls_count}
              </span>
            </div>
            {worker && (
              <WorkerControls
                key={
                  active.worker_id + ":" + worker.pendingPermission?.requestId
                }
                botId={botId}
                worker={worker}
              />
            )}
            {worker ? (
              <WorkerTimeline
                key={active.worker_id}
                timeline={worker.timeline}
              />
            ) : snapshots.isPending ? (
              <RouteLoadingSurface />
            ) : (
              <p className="px-6 text-app-muted">
                {active.last_error || active.last_reply}
              </p>
            )}
          </section>
        </div>
      )}
    </>
  );
}
