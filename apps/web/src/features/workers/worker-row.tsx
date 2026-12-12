import { ComputerTerminal01Icon } from "@hugeicons/core-free-icons";
import { Button } from "@/components/ui/button";
import { Icon } from "@/components/ui/icon";
import { StatusPill } from "@/components/ui/status-pill";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { cn } from "@/lib/cn";
import type { WorkerSummary } from "./worker-types";

const states = {
  starting: m.starting,
  running: m.running,
  idle: m.idle,
  waiting_permission: m.permission,
  completed: m.completed,
  cancelled: m.cancelled,
  disconnected: m.offline,
  stopped: m.stopped,
  error: m.errorState,
  failed: m.failedState,
};

/** 根据进程状态返回本地化徽标，保留未知状态的原始名称。 */
export function WorkerState({ status }: { status: string }) {
  const t = useT();
  const label = states[status as keyof typeof states];
  const tone =
    status === "running"
      ? "success"
      : status === "waiting_permission"
        ? "warning"
        : ["failed", "error", "disconnected"].includes(status)
          ? "danger"
          : "neutral";
  return <StatusPill tone={tone}>{label ? t(label) : status}</StatusPill>;
}

/** 根据进程摘要、选中状态和点击回调返回进程选择行。 */
export function WorkerRow({
  worker,
  active,
  onSelect,
}: {
  worker: WorkerSummary;
  active: boolean;
  onSelect: () => void;
}) {
  return (
    <Button
      tone="ghost"
      onClick={onSelect}
      aria-pressed={active}
      className={cn(
        "!h-auto w-full !justify-start gap-3 !rounded-lg !border-0 !p-3 text-left hover:!bg-app-hover",
        active ? "!bg-app-selected !text-app-ink" : "text-app-body",
      )}
    >
      <Icon icon={ComputerTerminal01Icon} size={18} className="shrink-0" />
      <span className="min-w-0 flex-1">
        <span className="block truncate text-sm font-medium text-app-ink">
          {worker.name || worker.worker_id}
        </span>
        <span className="block truncate text-xs text-app-muted">
          {worker.acp} {worker.role}
        </span>
      </span>
      <WorkerState status={worker.status} />
    </Button>
  );
}
