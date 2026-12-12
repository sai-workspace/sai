import type { Payload } from "./inbox-types";

/** 根据受阻目标返回原因与所属会话标识。 */
export function InboxKindGoalBlocked({
  payload,
}: {
  payload: Payload<"goal_blocked">;
}) {
  return (
    <div className="space-y-1">
      <p>{payload.reason}</p>
      <code>{payload.session_id}</code>
    </div>
  );
}
