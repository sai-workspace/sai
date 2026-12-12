import type { Payload } from "./inbox-types";

/** 根据问题载荷返回纯文本选项列表。 */
export function InboxKindQuestion({
  payload,
}: {
  payload: Payload<"question">;
}) {
  return (
    <ol className="list-inside list-decimal space-y-1">
      {payload.options.map((option) => (
        <li key={option.id}>{option.label}</li>
      ))}
    </ol>
  );
}
