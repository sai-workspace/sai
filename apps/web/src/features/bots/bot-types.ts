export type RoleMode = "coordinator" | "direct";

// 1. 仅声明页面展示的配置，不在查询缓存中保留记忆、提示词等档案正文
export interface BotConfig {
  id: string;
  name: string;
  description: string;
  backend: string;
  model?: string;
  role_mode: RoleMode;
  max_concurrent_workers: number;
  enabled?: boolean;
  auto_connect_im?: boolean;
  updated_at: string;
}

export interface BotProfile {
  config: BotConfig;
}

export interface BotRuntimeStatus {
  bot_id: string;
  session_id: string;
  online: boolean;
  paused: boolean;
  active_workers: number;
  pending_approvals: number;
  started_at: string;
}
