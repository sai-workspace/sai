import type {
  TimelineItemDto,
  PermissionRequestDto,
} from "@/features/workers/worker-types";

export interface Choice {
  value: string;
  name: string;
}
export interface ChatOption {
  id: string;
  currentValue: string;
  options: Choice[];
}
export interface Approval extends PermissionRequestDto {
  rawInput?: unknown;
  options: { optionId: string; name: string; kind: string }[];
}
export interface Question {
  requestId: string;
  message: string;
  fields: {
    key: string;
    title: string;
    description: string;
    required: boolean;
    otherKey?: string;
    otherTitle: string;
    kind:
      | { type: "text"; default: string }
      | { type: "number"; integer: boolean; default: string }
      | { type: "boolean"; default: boolean }
      | { type: "single_select"; options: { value: string; label: string }[] }
      | {
          type: "multi_select";
          options: { value: string; label: string }[];
          min_items?: number;
          max_items?: number;
        };
  }[];
}
export type ChatPhase = "thinking" | "working";
export type Message = Extract<
  TimelineItemDto,
  { kind: "user" | "assistant" | "notice" }
>;
export type IncomingMessage = TimelineItemDto;

export interface ChatSnapshot {
  sessionId: string;
  title: string;
  cwd: string;
  backend: string;
  currentModel?: string;
  state: "waiting_decision" | "running" | "idle" | "error";
  timeline: Message[];
  activity?: ChatPhase | "replying";
  configOptions: ChatOption[];
  pendingPermissions: Approval[];
  pendingElicitations: Question[];
}

export type ChatEvent =
  | {
      type: "snapshot";
      snapshot: Omit<ChatSnapshot, "timeline"> & {
        timeline: IncomingMessage[];
      };
    }
  | { type: "chat_activity"; phase: ChatPhase }
  | { type: "user_message"; text: string; image_labels?: string[] }
  | { type: "agent_message_chunk" | "agent_thought_chunk"; text: string }
  | {
      type: "tool_call" | "tool_call_update";
      call_id: string;
      name?: string;
      title?: string;
      status?: string;
      output?: string;
      raw_input?: unknown;
    }
  | { type: "tool_call_output_delta"; call_id: string; chunk: string }
  | { type: "plan"; items: { content: string; status: string }[] }
  | { type: "session_title"; title: string }
  | { type: "config_options"; options: ChatOption[] }
  | { type: "permission_requested"; request: Approval }
  | { type: "elicitation_requested"; request: Question }
  | { type: "permission_resolved" | "elicitation_resolved"; request_id: string }
  | { type: "prompt_finished"; stop_reason: string }
  | { type: "prompt_rejected" | "error"; message: string };
export interface ImagePayload {
  mimeType: string;
  base64Data: string;
}
export type Command =
  | {
      type: "prompt";
      text: string;
      images: ImagePayload[];
      client_message_id: string;
    }
  | { type: "cancel" }
  | { type: "answer_permission"; request_id: string; option_id: string }
  | {
      type: "answer_elicitation";
      request_id: string;
      action: "accept" | "decline";
      content?: Record<string, unknown>;
    }
  | { type: "set_config_option"; config_id: string; value: string };
export type SendCommand = (command: Command) => Promise<void>;
