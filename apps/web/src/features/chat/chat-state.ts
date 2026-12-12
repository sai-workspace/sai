import type { ChatEvent, ChatSnapshot, Message, Tool } from "./chat-types";

/** 【网页对话】【事件合并】根据之前的会话和一帧网关事件返回新快照，完整快照覆盖重连前的旧数据。 */
export function applyEvent(
  previous: ChatSnapshot | null,
  event: ChatEvent,
): ChatSnapshot | null {
  if (event.type === "snapshot") return event.snapshot;
  if (!previous) return null;
  const { timeline, pendingPermissions, pendingElicitations } = previous;
  const active =
    pendingPermissions.length || pendingElicitations.length
      ? "waiting_decision"
      : "running";
  const last = timeline.at(-1);
  // 1. 【网页对话】【更新消息】服务端记录使用正编号，增量消息使用临时负编号
  const id = -timeline.length - 1;
  const append = (entry: Message) => [...timeline, entry];
  switch (event.type) {
    case "user_message":
      return {
        ...previous,
        state: active,
        title: previous.title || event.text.slice(0, 60),
        timeline: append({
          kind: "user",
          id,
          text: event.text,
          image_labels: event.image_labels,
        }),
      };
    case "agent_message_chunk":
    case "agent_thought_chunk": {
      const kind =
        event.type === "agent_message_chunk" ? "assistant" : "thought";
      const lines =
        last?.kind === kind && previous.state !== "idle"
          ? [
              ...timeline.slice(0, -1),
              { ...last, text: last.text + event.text },
            ]
          : append({ id, kind, text: event.text });
      return { ...previous, state: active, timeline: lines };
    }
    case "tool_call":
    case "tool_call_update":
    case "tool_call_output_delta": {
      const index = timeline.findLastIndex(
        (item) => item.kind === "tool" && item.call_id === event.call_id,
      );
      const tool = timeline[index] as Tool | undefined;
      const updated: Tool = tool
        ? { ...tool }
        : {
            kind: "tool",
            id,
            call_id: event.call_id,
            name: "",
            title: "",
            status: "running",
            output: "",
          };
      if (event.type === "tool_call_output_delta")
        updated.output += event.chunk;
      else {
        updated.title = event.title ?? updated.title;
        updated.name = event.name ?? updated.name;
        updated.status = event.status ?? updated.status;
        updated.output = event.output ?? updated.output;
        updated.raw_input = event.raw_input ?? updated.raw_input;
      }
      const lines = timeline.slice();
      lines[index < 0 ? lines.length : index] = updated;
      return { ...previous, state: active, timeline: lines };
    }
    case "plan":
      return {
        ...previous,
        timeline:
          last?.kind === "plan"
            ? [...timeline.slice(0, -1), { ...last, items: event.items }]
            : append({ kind: "plan", id, items: event.items }),
      };
    case "session_title":
      return { ...previous, title: event.title };
    case "config_options":
      return { ...previous, configOptions: event.options };
    // 2. 【网页对话】【人工处理】按请求编号同步其他客户端的处理结果
    case "permission_requested":
      return {
        ...previous,
        state: "waiting_decision",
        pendingPermissions: [
          ...previous.pendingPermissions.filter(
            (p) => p.requestId !== event.request.requestId,
          ),
          event.request,
        ],
      };
    case "elicitation_requested":
      return {
        ...previous,
        state: "waiting_decision",
        pendingElicitations: [
          ...previous.pendingElicitations.filter(
            (p) => p.requestId !== event.request.requestId,
          ),
          event.request,
        ],
      };
    case "permission_resolved":
    case "elicitation_resolved": {
      const key =
        event.type === "permission_resolved"
          ? "pendingPermissions"
          : "pendingElicitations";
      const rest = previous[key].filter(
        (p) => p.requestId !== event.request_id,
      );
      if (rest.length === previous[key].length) return previous;
      const waiting =
        pendingPermissions.length + pendingElicitations.length > 1;
      return {
        ...previous,
        state: waiting ? "waiting_decision" : "running",
        [key]: rest,
      };
    }
    case "prompt_finished":
      return { ...previous, state: "idle" };
    case "prompt_rejected":
    case "error":
      return {
        ...previous,
        state: "error",
        timeline: append({
          kind: "notice",
          id,
          text: event.message,
          is_error: true,
        }),
      };
    default:
      return previous;
  }
}
