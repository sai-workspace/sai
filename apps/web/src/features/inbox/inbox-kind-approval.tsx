import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import type { Payload } from "./inbox-types";

/** 根据操作或网络访问申请返回目标摘要，网络地址只展示域名。 */
export function InboxKindApproval({
  payload,
}: {
  payload: Payload<"approval" | "egress_approval">;
}) {
  const t = useT();
  if (payload.kind === "egress_approval") return <span>{payload.domain}</span>;
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
      <code>{payload.tool_name}</code>
      <span>{payload.target_summary}</span>
      {payload.irreversible && (
        <span className="text-app-danger">{t(m.irreversible)}</span>
      )}
    </div>
  );
}
