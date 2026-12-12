import { useQuery } from "@tanstack/react-query";
import { getList } from "@/lib/api/http";
import { GatewayError } from "@/lib/api/errors";
import type { SessionOverviewDto } from "@/features/sessions/session-types";

export interface Backend {
  id: string;
  badge: string;
  available: boolean;
  isDefault: boolean;
}
export interface Workspace {
  name: string;
  path: string;
  displayPath: string;
}

/** 【网页对话】【创建会话】接收工作目录和后端，返回网关分配的会话。 */
export function createSession(cwd?: string, backend?: string) {
  return post<SessionOverviewDto>("sessions", { cwd, backend });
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
async function post<T>(path: string, body: object): Promise<T> {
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

/** 【网页对话】【选择环境】无参数，返回网关登记的工作区和可用后端。 */
export function useChatOptions() {
  const workspaces = useQuery({
    queryKey: ["workspaces"],
    queryFn: ({ signal }) =>
      getList<Workspace>("workspaces", "workspaces", signal),
  });
  const backends = useQuery({
    queryKey: ["backends"],
    queryFn: ({ signal }) => getList<Backend>("backends", "backends", signal),
  });
  return { workspaces: workspaces.data ?? [], backends: backends.data ?? [] };
}
