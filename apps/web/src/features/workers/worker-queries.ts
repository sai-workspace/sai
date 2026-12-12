import { useQuery } from "@tanstack/react-query";
import { poll } from "@/app/query-client";
import { get, getList } from "@/lib/api/http";
import { GatewayError } from "@/lib/api/errors";
import type { BotWorkerSnapshotsResponse, WorkerSummary } from "./worker-types";

/** 【机器人】【进程列表】根据机器人标识返回轻量摘要，详情加载前也可显示。 */
export function useWorkers(botId: string) {
  return useQuery({
    queryKey: ["workers", botId, "summary"],
    queryFn: ({ signal }) =>
      getList<WorkerSummary>(
        `bots/${encodeURIComponent(botId)}/workers`,
        "workers",
        signal,
      ),
    refetchInterval: poll.workers,
  });
}

/** 【机器人】【进程快照】接收机器人标识，返回按版本轮询的完整进程快照。 */
export function useWorkerSnapshots(botId: string) {
  const queryKey = ["workers", botId, "snapshots"] as const;
  return useQuery({
    queryKey,
    queryFn: async ({
      client,
      signal,
    }): Promise<BotWorkerSnapshotsResponse> => {
      // 1. 从本机器人当前的查询缓存取版本，首次请求不能省略版本为零的快照
      const cached = client.getQueryData<BotWorkerSnapshotsResponse>(queryKey);
      const suffix = cached ? `?since_version=${cached.version}` : "";
      const next = await get<BotWorkerSnapshotsResponse>(
        `bots/${encodeURIComponent(botId)}/workers/snapshots${suffix}`,
        signal,
      );
      // 2. 仅在明确无变化时复用时间线，新版本即使为空也要替换旧列表
      if (next.botId !== botId || !Array.isArray(next.workers))
        throw new GatewayError(502);
      if (!next.unchanged) return next;
      if (!cached || cached.version !== next.version)
        throw new GatewayError(502);
      return cached;
    },
    refetchInterval: poll.snapshots,
    gcTime: 0,
  });
}
