import { useQuery } from "@tanstack/react-query";
import { connectionKey, poll } from "@/app/query-client";
import { get } from "@/lib/api/http";

export interface SessionAuthStatus {
  authenticated: boolean;
  deviceId?: string;
  deviceName?: string;
  expiresAt?: number;
}

/** 【网关】【配对检查】无参数，返回业务端口的浏览器配对状态，不访问本机控制面。 */
export function useConnection() {
  return useQuery({
    queryKey: connectionKey,
    queryFn: ({ signal }) =>
      get<SessionAuthStatus>("public-access/session", signal),
    refetchInterval: poll.connection,
  });
}
