import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { post } from "@/features/chat/chat-api";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import type { WorkerDetailDto } from "./worker-types";

/** 【网页对话】【后台任务】按所属机器人、任务及当前审批编号，提供单次授权、拒绝和停止操作。 */
export function WorkerControls({
  botId,
  worker,
}: {
  botId: string;
  worker: WorkerDetailDto;
}) {
  const t = useT();
  const client = useQueryClient();
  const request = worker.pendingPermission;
  const prefix = `bots/${encodeURIComponent(botId)}/workers/${encodeURIComponent(worker.summary.worker_id)}`;
  const action = useMutation({
    mutationFn: async (kind: "allow" | "deny" | "cancel") => {
      const result =
        kind === "cancel"
          ? await post<{ ok: boolean; message?: string }>(prefix + "/action", {
              action: "cancel",
            })
          : await post<{ ok: boolean; message?: string }>(
              prefix + "/permission",
              { request_id: request?.requestId, allow: kind === "allow" },
            );
      if (!result.ok) throw new Error(result.message || t(m.failed));
    },
    onSettled: async () => {
      await Promise.all([
        client.invalidateQueries({ queryKey: ["workers", botId] }),
        client.invalidateQueries({ queryKey: ["bots", "runtime"] }),
      ]);
    },
  });
  if (!worker.busy && !request && worker.summary.status !== "running")
    return null;
  return (
    <div className="mx-4 mb-2 space-y-2 rounded-xl border border-app-border p-2 text-xs">
      {request && (
        <>
          <h3 className="font-medium text-app-warning">{t(m.permission)}</h3>
          <p className="wrap-anywhere">{request.title || request.kind}</p>
          {request.rawInput != null && (
            <pre className="max-h-32 overflow-auto rounded-lg bg-app-surface-soft p-2 whitespace-pre-wrap wrap-anywhere">
              {JSON.stringify(request.rawInput, null, 2)}
            </pre>
          )}
        </>
      )}
      <div className="flex flex-wrap justify-end gap-2">
        {request ? (
          <>
            <Button
              disabled={action.isPending || action.isSuccess}
              onClick={() => action.mutate("deny")}
            >
              {t(m.decline)}
            </Button>
            {request.options?.some((o) => o.kind === "allow_once") && (
              <Button
                tone="primary"
                disabled={action.isPending || action.isSuccess}
                onClick={() => action.mutate("allow")}
              >
                {t(m.allowOnce)}
              </Button>
            )}
          </>
        ) : (
          <Button
            tone="danger"
            disabled={action.isPending || action.isSuccess}
            onClick={() => action.mutate("cancel")}
          >
            {t(m.stopWorker)}
          </Button>
        )}
      </div>
      {action.isError && (
        <p role="alert" className="text-app-danger">
          {action.error.message}
        </p>
      )}
    </div>
  );
}
