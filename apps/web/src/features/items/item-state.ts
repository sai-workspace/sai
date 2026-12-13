export const statuses = [
  "todo",
  "in_progress",
  "needs_you",
  "waiting",
  "done",
  "cancelled",
] as const;
export type Status = (typeof statuses)[number];
export type Filter = "open" | "needs_you" | "closed" | "all";
export interface Item {
  id: number;
  version: number;
  title: string;
  description: string;
  done_means: string;
  status: Status;
  note: string;
  updated_at: string;
  comments: { owner: boolean; text: string; at: string }[];
}
export interface Row {
  bot_id: string;
  item: Item;
}

/** 【个人助手】【筛选事项】传入列表、机器人、分类与关键词，返回匹配标题、正文、问题或评论的事项。 */
export function filterRows(
  rows: Row[],
  bot: string,
  filter: Filter,
  term: string,
) {
  const query = term.trim().toLowerCase();
  return rows.filter(({ bot_id, item }) => {
    if (bot && bot_id !== bot) return false;
    const closed = item.status === "done" || item.status === "cancelled";
    if (filter === "needs_you" && item.status !== "needs_you") return false;
    if ((filter === "closed" && !closed) || (filter === "open" && closed))
      return false;
    return (
      !query ||
      [
        item.title,
        item.description,
        item.done_means,
        item.note,
        ...item.comments.map((c) => c.text),
      ].some((text) => text.toLowerCase().includes(query))
    );
  });
}
