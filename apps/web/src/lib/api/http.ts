import { GatewayError } from "./errors";

/** 【网关】【只读查询】接收版本内路径及取消信号，返回同源网关的 JSON 数据。 */
export async function get<T>(path: string, signal: AbortSignal): Promise<T> {
  // 1. 限制请求方法和来源，由浏览器自动管理配对 Cookie
  const response = await fetch(`/api/v1/${path}`, {
    method: "GET",
    credentials: "same-origin",
    mode: "same-origin",
    redirect: "error",
    cache: "no-store",
    headers: { Accept: "application/json" },
    signal: AbortSignal.any([signal, AbortSignal.timeout(15000)]),
  });
  // 2. 避免把网关错误页或前端回退页面当作业务数据
  if (!response.ok) throw new GatewayError(response.status);
  if (!response.headers.get("content-type")?.includes("application/json")) {
    throw new GatewayError(502);
  }
  return response.json();
}

/** 接收接口路径、列表字段和取消信号，校验并返回网关信封中的数组。 */
export async function getList<T>(
  path: string,
  field: string,
  signal: AbortSignal,
): Promise<T[]> {
  const response = await get<Record<string, T[]>>(path, signal);
  const items = response?.[field];
  if (!Array.isArray(items)) throw new GatewayError(502);
  return items;
}

/** 【网关】【写入网关】接收相对路径和请求体，返回同源网关响应，拒绝重定向。 */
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
