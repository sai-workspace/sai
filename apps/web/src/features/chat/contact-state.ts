import type { BotConfig } from "../bots/bot-types";
import type { Contact } from "./chat-api";

export interface Preferences {
  current?: string;
  pinned: string[];
  read: Record<string, number>;
}

/** 【网页对话】【联系人排序】根据档案、消息、置顶和搜索词返回匹配的联系人，始终以 Bot 标识去重。 */
export function sortedContacts(
  bots: BotConfig[],
  summaries: Map<string, Contact>,
  pinned: string[],
  query = "",
) {
  const term = query.trim().toLowerCase();
  return bots
    .filter(
      (bot) =>
        !term ||
        [bot.id, bot.name, bot.description].some((value) =>
          value?.toLowerCase().includes(term),
        ) ||
        !!summaries.get(bot.id)?.matched,
    )
    .sort(
      (a, b) =>
        Number(pinned.includes(b.id)) - Number(pinned.includes(a.id)) ||
        (summaries.get(b.id)?.updatedAt ?? 0) -
          (summaries.get(a.id)?.updatedAt ?? 0) ||
        a.name.localeCompare(b.name),
    );
}

/** 【网页对话】【恢复联系人】按设备存储键读取上次聊天、置顶及已读位置，异常时返回空配置。 */
export function preferences(key: string): Preferences {
  try {
    const data = JSON.parse(localStorage.getItem(key) ?? "null");
    if (
      data &&
      Array.isArray(data.pinned) &&
      data.read &&
      typeof data.read === "object"
    )
      return data;
  } catch {}
  return { pinned: [], read: {} };
}

/** 【网页对话】【未读】由累计回复数和本机已读位置计算剩余条数，首次打开忽略旧记录。 */
export function unread(received: number, read?: number) {
  return Math.max(0, received - (read ?? received));
}

/** 【网页对话】【预览文本】接收消息正文，返回移除常见 Markdown 标记后的单行摘要。 */
export function previewText(body: string) {
  return body
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/^`{3}[^\n]*|^#{1,6}\s+/gm, "")
    .replace(/\*\*|__|`/g, "")
    .replace(/\s+/g, " ")
    .trim();
}
