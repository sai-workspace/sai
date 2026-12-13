import { useQuery } from "@tanstack/react-query";
import { poll } from "@/app/query-client";
import { getList } from "@/lib/api/http";
import type { BotProfile, BotRuntimeStatus } from "./bot-types";

/** 【机器人】【档案】无参数，返回仅包含页面所需配置的轮询结果。 */
export function useBots() {
  return useQuery({
    queryKey: ["bots", "profiles"],
    queryFn: async ({ signal }) => {
      const profiles = await getList<BotProfile>("bots", "bots", signal);
      return profiles.map(({ config }) => {
        const {
          id,
          name,
          description,
          backend,
          model,
          role_mode,
          max_concurrent_workers,
          enabled,
          auto_connect_im,
          updated_at,
        } = config;
        return {
          id,
          name,
          description,
          backend,
          model,
          role_mode,
          max_concurrent_workers,
          enabled,
          auto_connect_im,
          updated_at,
        };
      });
    },
    refetchInterval: poll.bots,
  });
}

/** 【机器人】【运行状态】无参数，返回按机器人标识索引的运行状态，查询失败时保留未知状态。 */
export function useBotRuntimes() {
  return useQuery({
    queryKey: ["bots", "runtime"],
    queryFn: ({ signal }) =>
      getList<BotRuntimeStatus>("bots/runtime", "bots", signal),
    select: (rows) => new Map(rows.map((row) => [row.bot_id, row])),
    refetchInterval: poll.runtime,
  });
}
