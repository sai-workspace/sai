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

test("同一回合合并流式正文，思考和下个回合单列", () => {
  const first = replay(
    { type: "user_message", text: "第一轮", image_labels: ["图片"] },
    { type: "agent_thought_chunk", text: "思考中" },
    { type: "agent_message_chunk", text: "第一" },
    { type: "agent_message_chunk", text: "条回复" },
    { type: "prompt_finished", stop_reason: "cancelled" },
  );
  assert.equal(first.state, "idle");
  assert.deepEqual(
    first.timeline.map((t) => t.kind),
    ["user", "thought", "assistant"],
  );
  assert.equal(
    first.timeline[2].kind === "assistant" && first.timeline[2].text,
    "第一条回复",
  );
  const second = applyEvent(first, {
    type: "agent_message_chunk",
    text: "第二条回复",
  })!;
  assert.equal(second.timeline.length, 4);
  assert.equal(first.timeline.length, 3);
  assert.equal(new Set(second.timeline.map((t) => t.id)).size, 4);
});

test("不同工具的交错输出按调用编号更新，重复计划只展示最新内容", () => {
  const state = replay(
    { type: "tool_call", call_id: "a", title: "首次调用" },
    { type: "tool_call", call_id: "b" },
    { type: "tool_call_output_delta", call_id: "a", chunk: "abc" },
    { type: "tool_call_output_delta", call_id: "a", chunk: "def" },
    { type: "tool_call_update", call_id: "a", status: "completed" },
    { type: "plan", items: [{ content: "调试", status: "running" }] },
    { type: "plan", items: [{ content: "调试", status: "completed" }] },
  );
  const [a, b, plan] = state.timeline;
  assert.equal(state.timeline.length, 3);
  assert.equal(a.kind === "tool" && a.output, "abcdef");
  assert.equal(b.kind === "tool" && b.output, "");
  assert.equal(plan.kind === "plan" && plan.items[0].status, "completed");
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
  assert.equal(
    applyEvent(failed, { type: "snapshot", snapshot: initial }),
    initial,
  );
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
