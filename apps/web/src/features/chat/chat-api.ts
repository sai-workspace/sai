import { useQuery } from "@tanstack/react-query";
import { get, getList } from "@/lib/api/http";
import { GatewayError } from "@/lib/api/errors";
import type { BotProfile } from "@/features/bots/bot-types";
import type { IncomingMessage } from "./chat-types";
import { chatMessages } from "./chat-state";
import { poll } from "@/app/query-client";

export interface Contact {
  botId: string;
  preview: string;
  received: number;
  updatedAt: number;
  running: boolean;
  matched?: string;
}

/** 【网页对话】【联系人索引】根据摘要列表构建固定查找表，数据未变化时沿用上次查询结果。 */
function indexContacts(rows: Contact[]) {
  return new Map(rows.map((item) => [item.botId, item]));
}

/** 【网页对话】【联系人】按搜索词返回机器人摘要，消息内容仅保留在查询缓存。 */
export function useContacts(term = "") {
  return useQuery({
    queryKey: ["bot-chats", term],
    queryFn: ({ signal }) =>
      getList<Contact>(
        `bots/chats?q=${encodeURIComponent(term)}`,
        "contacts",
        signal,
      ),
    refetchInterval: poll.contacts,
    select: indexContacts,
  });
}

/** 【网页对话】【消息分页】接收机器人标识、游标和取消信号，返回历史正文。 */
export async function historyPage(
  id: string,
  before: number | undefined,
  signal: AbortSignal,
) {
  const suffix = before === undefined ? "" : `?before=${before}`;
  const result = await get<{ messages: IncomingMessage[] }>(
    `bots/${encodeURIComponent(id)}/messages${suffix}`,
    signal,
  );
  return chatMessages(result.messages);
}

/** 【网页对话】【创建机器人】接收标识、名称和职责，返回按默认权限创建的档案。 */
export function createBot(id: string, name: string, description: string) {
  return post<BotProfile>("bots", { id, name, description, soul: description });
}

/** 【网页对话】【启动机器人】根据 botId 启动或复用常驻会话，返回服务端会话标识。 */
export async function startBot(botId: string) {
  const result = await post<{ session_id: string }>(
    `bots/${encodeURIComponent(botId)}/start`,
    {},
  );
  return result.session_id;
}

/** 【网页对话】【写入网关】接收相对路径和请求体，返回同源网关响应，拒绝重定向。 */
export async function post<T>(path: string, body: object): Promise<T> {
  const response = await fetch(`/api/v1/${path}`, {
    method: "POST",
    credentials: "same-origin",
    mode: "same-origin",
    redirect: "error",
    cache: "no-store",
    signal: AbortSignal.timeout(25000),
    headers: { "Content-Type": "application/json", Accept: "application/json" },
    body: JSON.stringify(body),
  });
  if (!response.ok) {
    const detail = await response.json().catch(() => null);
    if (typeof detail?.error === "string") throw new Error(detail.error);
    throw new GatewayError(response.status);
  }
  return response.json();
}
