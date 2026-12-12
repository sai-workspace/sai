import react from "@vitejs/plugin-react";
import { defineConfig, loadEnv } from "vite";

/** 【网页】【开发代理】按构建模式读取网关地址，返回与静态托管路径一致的配置。 */
export default defineConfig(({ mode }) => {
  const target =
    loadEnv(mode, ".", "SAI_").SAI_GATEWAY_URL || "http://127.0.0.1:4789";
  return {
    base: "/web/",
    plugins: [react()],
    resolve: { tsconfigPaths: true },
    build: { outDir: "dist/web" },
    server: {
      proxy: {
        // 1. 保留浏览器的 Host 和 Origin，交由网关校验同源请求
        "/api": { target, changeOrigin: false },
        "/ws": { target, changeOrigin: false, ws: true },
      },
    },
  };
});
