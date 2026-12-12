import { useQuery } from "@tanstack/react-query";
import { poll } from "@/app/query-client";
import { getList } from "@/lib/api/http";
import type { NeedsYouItem } from "./inbox-types";

/** 【收件箱】【待处理事项】根据可选的机器人标识返回独立缓存的待办列表。 */
export function useInbox(botId: string) {
  const search = botId ? "?" + new URLSearchParams({ bot_id: botId }) : "";
  return useQuery({
    queryKey: ["inbox", botId],
    queryFn: ({ signal }) =>
      getList<NeedsYouItem>("inbox" + search, "items", signal),
    refetchInterval: poll.inbox,
  });
}
