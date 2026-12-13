import { strict as assert } from "node:assert";
import test from "node:test";
import { filterRows, statuses } from "../src/features/items/item-state.ts";

const rows = statuses.map((status, id) => ({
  bot_id: id === 2 ? "beta" : "alpha",
  item: {
    id,
    status,
    title: "Review",
    note: "",
    version: 1,
    description: "",
    done_means: "",
    comments: [{ text: "确认交付", owner: false, at: "" }],
    updated_at: "",
  },
}));

test("待决定事项同时属于未关闭列表，完成和取消归入已关闭", () => {
  assert.equal(filterRows(rows, "", "open", "").length, 4);
  assert.deepEqual(filterRows(rows, "beta", "needs_you", ""), [rows[2]]);
  assert.deepEqual(filterRows(rows, "", "closed", ""), rows.slice(4));
});

test("按机器人过滤并搜索评论和标题", () => {
  assert.equal(filterRows(rows, "alpha", "all", "确认").length, 5);
  assert.equal(filterRows(rows, "beta", "open", "review").length, 1);
  assert.equal(filterRows(rows, "alpha", "needs_you", "").length, 0);
});
