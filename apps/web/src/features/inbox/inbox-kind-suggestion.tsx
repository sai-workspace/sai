import type { Payload } from "./inbox-types";

/** 根据巡检建议返回保留换行的任务说明。 */
export function InboxKindSuggestion({
  payload,
}: {
  payload: Payload<"suggestion">;
}) {
  return payload.suggested_prompt ? (
    <p className="whitespace-pre-wrap">{payload.suggested_prompt}</p>
  ) : null;
}
