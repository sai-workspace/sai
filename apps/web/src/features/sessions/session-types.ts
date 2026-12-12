import type {
  PermissionRequestDto,
  TimelineItemDto,
} from "@/features/workers/worker-types";

export interface SessionOverviewDto {
  sessionId: string;
  title: string;
  cwd: string;
  backend: string;
  backendBadge: string;
  updatedAt: string;
  state: "waiting_decision" | "running" | "idle" | "error";
  live: boolean;
  pendingDecisions: number;
  currentModel?: string;
  parentSessionId?: string;
}

export interface SessionSnapshotDto {
  sessionId: string;
  title: string;
  timeline: TimelineItemDto[];
  pendingPermissions: PermissionRequestDto[];
}
