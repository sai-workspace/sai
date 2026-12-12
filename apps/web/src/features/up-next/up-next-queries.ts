import { useQuery } from "@tanstack/react-query";
import { poll } from "@/app/query-client";
import { getList } from "@/lib/api/http";
import type { UpNextItem } from "./up-next-types";

/** 【计划队列】【查询】无参数，按下一次触发时间返回有序任务列表。 */
export function useUpNext() {
  return useQuery({
    queryKey: ["up-next"],
    queryFn: ({ signal }) => getList<UpNextItem>("up-next", "items", signal),
    select: (items) =>
      [...items].sort(
        (a, b) => Date.parse(a.next_fire_at) - Date.parse(b.next_fire_at),
      ),
    refetchInterval: poll.upNext,
  });
}
