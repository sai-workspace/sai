import { useQuery } from "@tanstack/react-query";
import { poll } from "@/app/query-client";
import { getList } from "@/lib/api/http";
import type { SessionOverviewDto } from "./session-types";

/** 【会话】【概览】无参数，返回按网关顺序排列的会话摘要。 */
export function useSessions() {
  return useQuery({
    queryKey: ["sessions"],
    queryFn: ({ signal }) =>
      getList<SessionOverviewDto>("sessions", "sessions", signal),
    refetchInterval: poll.sessions,
  });
}
