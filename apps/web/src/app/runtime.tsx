import { createContext, useContext, useEffect, type ReactNode } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { useConnection } from "@/features/connection/connection-queries";

const RuntimeContext = createContext<ReturnType<typeof useConnection> | null>(
  null,
);

/** 【网关】【会话管理】接收应用子树，返回共享配对状态的运行环境。 */
export function RuntimeProvider({ children }: { children: ReactNode }) {
  const connection = useConnection();
  const client = useQueryClient();
  const paired = connection.data?.authenticated;
  useEffect(() => {
    // 1. 配对撤销后释放缓存，下一台设备重新获取各页面的数据
    if (paired === false) {
      client.removeQueries({
        predicate: (query) => query.queryKey[0] !== "connection",
      });
    }
  }, [client, paired]);
  return (
    <RuntimeContext.Provider value={connection}>
      {children}
    </RuntimeContext.Provider>
  );
}

/** 无参数，返回当前网关的配对结果和重新检查方法。 */
export function useGateway() {
  const gateway = useContext(RuntimeContext);
  if (!gateway) throw new Error("Missing gateway provider");
  return gateway;
}
