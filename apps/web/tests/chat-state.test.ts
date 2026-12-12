import { strict as assert } from "node:assert";
import test from "node:test";
import { applyEvent } from "../src/features/chat/chat-state.ts";
import type {
  ChatEvent,
  ChatSnapshot,
} from "../src/features/chat/chat-types.ts";

const initial: ChatSnapshot = {
  sessionId: "s1",
  title: "",
  backend: "builtin",
  cwd: "/work",
  state: "idle",
  timeline: [],
  configOptions: [],
  pendingPermissions: [],
  pendingElicitations: [],
};

/** 【网页对话】【事件回放】接收连续的网关事件，返回从空白会话开始合并后的快照。 */
function replay(...events: ChatEvent[]) {
  return events.reduce<ChatSnapshot>(
    (state, event) => applyEvent(state, event)!,
    initial,
  );
}

test("思考和执行共用临时状态，收到回复和结束时不保留状态行", () => {
  const thinking = replay(
    { type: "user_message", text: "第一轮", image_labels: ["图片"] },
    { type: "chat_activity", phase: "thinking" },
  );
  assert.equal(thinking.state, "running");
  assert.equal(thinking.activity, "thinking");
  assert.equal(thinking.timeline.length, 1);
  const working = applyEvent(thinking, {
    type: "chat_activity",
    phase: "working",
  })!;
  assert.equal(working.activity, "working");
  assert.equal(working.timeline, thinking.timeline);
  const reply = applyEvent(working, {
    type: "agent_message_chunk",
    text: "第一",
  })!;
  assert.equal(reply.activity, "replying");
  const complete = applyEvent(reply, {
    type: "agent_message_chunk",
    text: "条回复",
  })!;
  const first = applyEvent(complete, {
    type: "prompt_finished",
    stop_reason: "end_turn",
  })!;
  assert.equal(first.state, "idle");
  assert.equal(first.activity, undefined);
  assert.deepEqual(
    first.timeline.map((t) => t.kind),
    ["user", "assistant"],
  );
  assert.equal(first.timeline[1].text, "第一条回复");
  const second = applyEvent(first, {
    type: "agent_message_chunk",
    text: "第二条回复",
  })!;
  assert.equal(second.timeline.length, 3);
  assert.equal(new Set(second.timeline.map((t) => t.id)).size, 3);
});

test("旧版事件不保留思考原文、工具输入、执行输出或计划，也不合并被工具隔开的正文", () => {
  const state = replay(
    { type: "agent_thought_chunk", text: "原文" },
    { type: "agent_message_chunk", text: "第一条" },
    {
      type: "tool_call",
      call_id: "a",
      title: "首次调用",
      raw_input: { command: "输入" },
    },
    { type: "tool_call_output_delta", call_id: "a", chunk: "执行输出" },
    { type: "tool_call_update", call_id: "a", status: "completed" },
    { type: "plan", items: [{ content: "调试", status: "completed" }] },
    { type: "agent_message_chunk", text: "第二条" },
    { type: "prompt_finished", stop_reason: "cancelled" },
  );
  assert.deepEqual(
    state.timeline.map((t) => t.text),
    ["第一条", "第二条"],
  );
  assert.doesNotMatch(
    JSON.stringify(state),
    /原文|首次调用|输入|执行输出|调试/,
  );
  const late = applyEvent(state, {
    type: "tool_call_output_delta",
    call_id: "a",
    chunk: "迟到的输出",
  });
  assert.equal(late, state);
});

test("重连快照过滤执行详情，保留错误和正文", () => {
  const state = replay({
    type: "snapshot",
    snapshot: {
      ...initial,
      timeline: [
        { id: 1, kind: "user", text: "请求" },
        { id: 2, kind: "thought", text: "原文" },
        {
          id: 3,
          kind: "tool",
          name: "bash",
          title: "工具",
          output: "输出",
          status: "done",
        },
        { id: 4, kind: "plan", items: [] },
        { id: 5, kind: "notice", text: "进度", is_error: false },
        { id: 6, kind: "notice", text: "需要重试", is_error: true },
        { id: 7, kind: "assistant", text: "回复" },
      ],
    },
  });
  assert.deepEqual(
    state.timeline.map((t) => t.text),
    ["请求", "需要重试", "回复"],
  );
  assert.equal(state.activity, undefined);
});

test("多个终端处理授权和提问时，去重并保留未解决的请求", () => {
  const request = { requestId: "1", title: "写入", kind: "write", options: [] };
  const state = replay(
    { type: "permission_requested", request },
    { type: "permission_requested", request },
    {
      type: "elicitation_requested",
      request: { requestId: "2", message: "提问", fields: [] },
    },
    { type: "permission_resolved", request_id: "1" },
    { type: "permission_resolved", request_id: "1" },
  );
  assert.equal(state.state, "waiting_decision");
  assert.equal(state.activity, undefined);
  assert.equal(state.pendingPermissions.length, 0);
  assert.equal(state.pendingElicitations.length, 1);
  assert.equal(
    applyEvent(state, { type: "elicitation_resolved", request_id: "2" })?.state,
    "running",
  );
});

test("重连仅使用新快照，忽略首个快照前的增量", () => {
  assert.equal(
    applyEvent(null, { type: "agent_message_chunk", text: "过期消息" }),
    null,
  );
  const failed = replay({ type: "prompt_rejected", message: "失败" });
  assert.equal(failed.state, "error");
  assert.equal(failed.timeline[0].kind, "notice");
  const restored = applyEvent(failed, { type: "snapshot", snapshot: initial })!;
  assert.equal(restored.state, "idle");
  assert.deepEqual(restored.timeline, []);
});

test("模型和思考等级只使用网关确认后的选项", () => {
  const options = [
    {
      id: "thought_level",
      currentValue: "high",
      options: [{ name: "High", value: "high" }],
    },
  ];
  const state = replay({ type: "config_options", options });
  assert.deepEqual(state.configOptions, options);
  assert.equal(state.state, "idle");
});

test("异步审批不抢占新回复，其他终端裁决后保持真实的运行状态", () => {
  const request = { requestId: "rpc_bot_review_ny-1", message: "审批", fields: [] };
  const pending = replay({ type: "elicitation_requested", request });
  assert.equal(pending.state, "idle");
  const chat = applyEvent(pending, {
    type: "user_message", text: "新消息", image_labels: [],
  })!;
  assert.equal(chat.state, "running");
  assert.equal(chat.pendingElicitations.length, 1);
  const resolved = {
    type: "elicitation_resolved" as const,
    request_id: request.requestId,
  };
  assert.deepEqual(applyEvent(pending, resolved), initial);
  assert.equal(applyEvent(chat, resolved)?.activity, "working");
  const question = applyEvent(chat, {
    type: "elicitation_requested",
    request: { ...request, requestId: "regular" },
  })!;
  assert.equal(applyEvent(question, resolved)?.state, "waiting_decision");
});
