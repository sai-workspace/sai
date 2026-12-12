import { useQuery } from "@tanstack/react-query";
import { poll } from "@/app/query-client";
import { get, getList } from "@/lib/api/http";
import type { SessionOverviewDto, SessionSnapshotDto } from "./session-types";

/** 【会话】【概览】无参数，返回按网关顺序排列的会话摘要。 */
export function useSessions() {
  return useQuery({
    queryKey: ["sessions"],
    queryFn: ({ signal }) =>
      getList<SessionOverviewDto>("sessions", "sessions", signal),
    refetchInterval: poll.sessions,
  });
}

/** 【会话】【历史】接收会话标识和实时标记，仅在打开实时会话时轮询历史快照。 */
export function useSessionHistory(id: string, live: boolean) {
  return useQuery({
    queryKey: ["sessions", id, "history"],
    queryFn: ({ signal }) =>
      get<SessionSnapshotDto>(
        `sessions/${encodeURIComponent(id)}/history`,
        signal,
      ),
    refetchInterval: live ? poll.history : false,
    gcTime: 0,
  });
}
