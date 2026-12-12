import { QueryCache, QueryClient } from "@tanstack/react-query";
import { GatewayError } from "@/lib/api/errors";

export const poll = {
  connection: 10000,
  bots: 30000,
  runtime: 5000,
  workers: 10000,
  snapshots: 2000,
  inbox: 10000,
  upNext: 30000,
  sessions: 10000,
  history: 10000,
} as const;

export const connectionKey = ["connection"] as const;

/** 【网关】【轮询】无参数，返回共享重试规则和配对失效处理的查询客户端。 */
export function createAppQueryClient() {
  const client = new QueryClient({
    queryCache: new QueryCache({
      onError(error, query) {
        // 1. 配对失效时立即隐藏受保护页面，避免等到下一次探测才更新
        if (
          error instanceof GatewayError &&
          error.status === 401 &&
          query.queryKey[0] !== "connection"
        ) {
          void client.cancelQueries({ queryKey: connectionKey });
          client.setQueryData(connectionKey, { authenticated: false });
        }
      },
    }),
    defaultOptions: {
      queries: {
        networkMode: "always",
        retry: (failures, error) =>
          failures < 1 &&
          (!(error instanceof GatewayError) || error.status >= 500),
        refetchIntervalInBackground: false,
        staleTime: 1000,
        gcTime: 60000,
      },
    },
  });
  return client;
}
