import { strict as assert } from "node:assert";
import test from "node:test";
import { sortedContacts, unread } from "../src/features/chat/contact-state.ts";

const bots = ["alpha", "beta", "gamma"].map((id) => ({
  id,
  name: id,
  description: "",
  backend: "builtin",
  role_mode: "coordinator" as const,
  max_concurrent_workers: 2,
  updated_at: "",
}));
const rows = new Map(
  bots.map(({ id }, index) => [
    id,
    {
      botId: id,
      preview: "",
      updatedAt: index,
      received: 4,
      running: false,
      matched: index === 1 ? "代码检查" : undefined,
    },
  ]),
);
test("置顶优先，其余联系人按最新消息时间排序", () => {
  assert.deepEqual(
    sortedContacts(bots, rows, ["alpha"]).map((b) => b.id),
    ["alpha", "gamma", "beta"],
  );
  assert.deepEqual(
    bots.map((b) => b.id),
    ["alpha", "beta", "gamma"],
  );
});
test("同时检索联系人和历史消息", () => {
  assert.deepEqual(
    sortedContacts(bots, rows, [], "代码").map((b) => b.id),
    ["beta"],
  );
  assert.deepEqual(
    sortedContacts(bots, new Map(), [], "ALPHA").map((b) => b.id),
    ["alpha"],
  );
});
test("首次使用不把全部历史标记成未读，读取后只统计新增回复", () => {
  assert.equal(unread(12), 0);
  assert.equal(unread(14, 12), 2);
  assert.equal(unread(13, 14), 0);
});
