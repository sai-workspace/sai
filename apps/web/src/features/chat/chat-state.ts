import type {
  ChatEvent,
  ChatSnapshot,
  IncomingMessage,
  Message,
} from "./chat-types";

/** 【网页对话】【异步审批】接收请求编号，返回该申请能否在继续对话时保留。 */
export function isBotReview(id: string) {
  return id.startsWith("rpc_bot_review_");
}

/** 【网页对话】【筛选消息】接收网关快照或分页记录，返回用户正文、助手回复和错误，兼容旧网关。 */
export function chatMessages(rows: IncomingMessage[]): Message[] {
  return rows.filter(
    (item): item is Message =>
      item.kind === "user" ||
      item.kind === "assistant" ||
      (item.kind === "notice" && item.is_error),
  );
}

/** 【网页对话】【事件合并】根据之前的会话和一帧网关事件返回新快照，完整快照覆盖重连前的旧数据。 */
export function applyEvent(
  previous: ChatSnapshot | null,
  event: ChatEvent,
): ChatSnapshot | null {
  if (event.type === "snapshot") {
    const { snapshot } = event;
    const timeline = chatMessages(snapshot.timeline);
    const last = snapshot.timeline.at(-1);
    const activity =
      last?.kind === "assistant"
        ? "replying"
        : last?.kind === "thought"
          ? "thinking"
          : "working";
    return {
      ...snapshot,
      timeline,
      activity: snapshot.state === "running" ? activity : undefined,
    };
  }
  if (!previous) return null;
  const { timeline, pendingPermissions, pendingElicitations } = previous;
  const blocking =
    pendingPermissions.length +
    pendingElicitations.filter((p) => !isBotReview(p.requestId)).length;
  const active = blocking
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
        activity: "working",
        title: previous.title || event.text.slice(0, 60),
        timeline: append({
          kind: "user",
          id,
          text: event.text,
          image_labels: event.image_labels,
        }),
      };
    case "agent_message_chunk": {
      if (!event.text) return previous;
      const lines =
        last?.kind === "assistant" && previous.activity === "replying"
          ? [
              ...timeline.slice(0, -1),
              { ...last, text: last.text + event.text },
            ]
          : append({ id, kind: "assistant", text: event.text });
      return {
        ...previous,
        state: active,
        activity: "replying",
        timeline: lines,
      };
    }
    // 2. 【网页对话】【显示状态】兼容旧网关的原始事件，状态只占一行，分隔正文但不写入聊天历史
    case "chat_activity":
    case "agent_thought_chunk":
    case "tool_call":
    case "plan": {
      const activity =
        event.type === "chat_activity"
          ? event.phase
          : event.type === "agent_thought_chunk"
            ? "thinking"
            : "working";
      if (activity === previous.activity && previous.state === active)
        return previous;
      return { ...previous, state: active, activity };
    }
    case "tool_call_update":
    case "tool_call_output_delta":
      return previous;
    case "session_title":
      return { ...previous, title: event.title };
    case "config_options":
      return { ...previous, configOptions: event.options };
    // 3. 【网页对话】【人工处理】按请求编号同步其他客户端的处理结果
    case "permission_requested":
      return {
        ...previous,
        state: "waiting_decision",
        activity: undefined,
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
        ...(isBotReview(event.request.requestId)
          ? {}
          : { state: "waiting_decision" as const, activity: undefined }),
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
      if (isBotReview(event.request_id)) return { ...previous, [key]: rest };
      const waiting = blocking > 1;
      return {
        ...previous,
        state: waiting ? "waiting_decision" : "running",
        activity: waiting ? undefined : "working",
        [key]: rest,
      };
    }
    case "prompt_finished":
      return { ...previous, state: "idle", activity: undefined };
    case "prompt_rejected":
    case "error":
      return {
        ...previous,
        state: "error",
        activity: undefined,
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
