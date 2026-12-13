// 1. 核心进程摘要使用下划线命名，外层快照和权限对象使用驼峰命名
export interface WorkerSummary {
  worker_id: string;
  name: string;
  status: string;
  acp: string;
  model: string;
  turns_completed: number;
  tool_calls_count: number;
  last_reply?: string;
  last_error?: string;
  role?: string;
  scope?: string;
}

export interface PermissionRequestDto {
  requestId: string;
  rawInput?: unknown;
  options?: { kind: string }[];
  title: string;
  kind: string;
}

export type TimelineItemDto =
  | { kind: "user"; id: number; text: string; image_labels?: string[] }
  | { kind: "thought"; id: number; text: string; elapsed_ms?: number }
  | {
      kind: "tool";
      id: number;
      name: string;
      title: string;
      status: string;
      raw_input?: { command?: unknown };
      output: string;
    }
  | { kind: "assistant"; id: number; text: string; done_line?: string }
  | { kind: "plan"; id: number; items: { content: string; status: string }[] }
  | { kind: "notice"; id: number; text: string; is_error: boolean };

export interface WorkerDetailDto {
  summary: WorkerSummary;
  busy: boolean;
  pendingPermission?: PermissionRequestDto;
  timeline: TimelineItemDto[];
}

export interface BotWorkerSnapshotsResponse {
  botId: string;
  sessionId: string;
  version: number;
  unchanged: boolean;
  workers: WorkerDetailDto[];
}
