export type NeedsYouKind =
  | {
      kind: "approval";
      tool_name: string;
      target_summary: string;
      irreversible?: string;
    }
  | { kind: "egress_approval"; domain: string; url: string }
  | {
      kind: "question";
      options: { id: string; label: string; primary: boolean }[];
    }
  | { kind: "suggestion"; suggested_prompt?: string }
  | { kind: "goal_blocked"; session_id: string; reason: string };

export type Payload<K extends NeedsYouKind["kind"]> = Extract<
  NeedsYouKind,
  { kind: K }
>;

export type ApprovalScope = "approve_once" | "approve_task" | "approve_15min";

export interface NeedsYouItem {
  approval_scopes?: ApprovalScope[];
  id: string;
  bot_id: string;
  bot_name: string;
  title: string;
  detail: string;
  payload: NeedsYouKind;
  created_at: string;
  expires_at?: string;
}
