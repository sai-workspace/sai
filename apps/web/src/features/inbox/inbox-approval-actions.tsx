import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { post } from "@/lib/api/http";
import type { ApprovalScope } from "./inbox-types";

const labels = {
  approve_once: m.allowOnce,
  approve_task: m.allowTask,
  approve_15min: m.allowShort,
};

/** 【收件箱】【审批操作】按编号和服务端允许的范围生成按钮，提交后同步所有筛选列表。 */
export function InboxApprovalActions({
  id,
  scopes,
}: {
  id: string;
  scopes: ApprovalScope[];
}) {
  const t = useT();
  const cache = useQueryClient();
  const review = useMutation({
    mutationFn: (action: ApprovalScope | "deny") =>
      post(`inbox/${encodeURIComponent(id)}/resolve`, { action }),
    retry: false,
    onSettled: () => cache.invalidateQueries({ queryKey: ["inbox"] }),
  });
  const busy = review.isPending || review.isSuccess;
  return (
    <div className="space-y-2">
      {scopes.length > 1 && <p>{t(m.scopeNote)}</p>}
      <div className="flex flex-wrap items-center gap-2">
        {scopes.map((action) => (
          <Button
            key={action}
            size="compact"
            disabled={busy}
            tone={action === "approve_once" ? "primary" : "secondary"}
            onClick={() => review.mutate(action)}
          >
            {t(labels[action])}
          </Button>
        ))}
        <Button
          size="compact"
          tone="danger"
          disabled={busy}
          onClick={() => review.mutate("deny")}
        >
          {t(m.decline)}
        </Button>
      </div>
      {review.error && (
        <p role="alert" className="text-app-danger">
          {review.error.message || t(m.failed)}
        </p>
      )}
    </div>
  );
}
