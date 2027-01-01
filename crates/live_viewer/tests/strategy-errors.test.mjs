import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../src/ui/viewer.js", import.meta.url), "utf8");
function page() {
  const context = vm.createContext({
    strategyErrorCounts: new Map(), logStrategyId: "", logLines: [],
    logRequestToken: 0, LOG_LINE_LIMIT: 2000,
    els: { strategiesPanel: { open: true } },
    renderStrategyPanel() {}, renderLog() {}, syncUrlParams() {},
    loadLogHistory: async () => {}, logLineVisible: () => false,
  });
  for (const [start, end] of [
    ["function isExpectedReject(", "const strategyControlDrafts ="],
    ["async function selectLogStrategy(", "async function loadLogHistory("],
    ["function applyStrategyLog(", "function renderLog("],
  ]) {
    vm.runInContext(source.slice(source.indexOf(start), source.indexOf(end)), context);
  }
  return context;
}
const send = (context, strategy_id, levels) => context.applyStrategyLog({
  strategy_id, lines: levels.map(level => ({ level })),
});
const count = (context, id) => context.strategyErrorCounts.get(id) || 0;

test("errors accumulate per strategy and only count error lines", () => {
  const context = page();
  send(context, "a", ["error", "warn", "info", "error"]);
  send(context, "b", ["error"]);
  send(context, "a", ["error"]);
  context.applyStrategyLog({ strategy_id: "a" });
  assert.equal(count(context, "a"), 3);
  assert.equal(count(context, "b"), 1);
  assert.equal(count(page(), "a"), 0, "another page has independent counts");
});

test("opening clears only that strategy; closing resumes counting", async () => {
  const context = page();
  send(context, "a", ["error"]);
  send(context, "b", ["error"]);
  await context.selectLogStrategy("a");
  assert.equal(count(context, "a"), 0);
  assert.equal(count(context, "b"), 1);
  send(context, "a", ["error", "error"]);
  assert.equal(count(context, "a"), 0);
  assert.equal(context.logLines.length, 2, "open log still receives lines");
  await context.selectLogStrategy("b");
  assert.equal(count(context, "b"), 0);
  send(context, "a", ["error"]);
  assert.equal(count(context, "a"), 1);
  await context.selectLogStrategy("b");
  send(context, "b", ["error"]);
  assert.equal(count(context, "b"), 1);
});

test("collapsed strategy panel still counts errors", () => {
  const context = page();
  context.els.strategiesPanel.open = false;
  send(context, "a", ["error"]);
  assert.equal(count(context, "a"), 1);
});

test("routine and watch rejects are not counted, other errors are", () => {
  const counted = line => {
    const context = page();
    context.applyStrategyLog({ strategy_id: "a", lines: [{ level: "error", ...line }] });
    return count(context, "a");
  };
  assert.equal(counted({ kind: "cancel_reject", tier: "routine" }), 0);
  assert.equal(counted({ kind: "reject", tier: "watch" }), 0);
  assert.equal(counted({ kind: "reject", tier: "error" }), 1);
  assert.equal(counted({ kind: "cancel_reject", tier: "cause" }), 1);
  assert.equal(counted({ kind: "error" }), 1);
});

test("a refused modify's rolled-back cancel counts only if the modify does", () => {
  const counted = (...lines) => {
    const context = page();
    context.applyStrategyLog({
      strategy_id: "a", lines: lines.map(line => ({ level: "error", ...line })),
    });
    return count(context, "a");
  };
  const rollback = internal_order_id => ({
    kind: "cancel_reject", reject_reason: "batch_rolled_back", tier: "cause", internal_order_id,
  });
  const modify = (reject_reason, replaces_order_id) => ({
    kind: "modify_reject", reject_reason, tier: reject_reason === "post_only_would_cross" ? "watch" : "error", internal_order_id: "new", replaces_order_id,
  });
  const cross = modify("post_only_would_cross", "old");
  assert.equal(counted(rollback("old"), cross), 0);
  assert.equal(counted(cross, rollback("old")), 0, "either order");
  assert.equal(counted(rollback("old"), modify("venue_error", "old")), 2);
  assert.equal(counted(rollback("other"), cross), 1, "another order's rollback");
  assert.equal(counted(rollback("old")), 1, "no modify to explain it");
  assert.equal(counted({ ...rollback("old"), reject_reason: "venue_error", tier: "error" }, cross), 1);
  assert.equal(counted(rollback(undefined), modify("post_only_would_cross", undefined)), 1,
    "missing IDs do not match");
});

const rollbackLine = {
  level: "error", kind: "cancel_reject", reject_reason: "batch_rolled_back", tier: "cause",
  internal_order_id: "old", timestamp_ns: 100,
};
const crossLine = {
  level: "error", kind: "modify_reject", reject_reason: "post_only_would_cross", tier: "watch",
  replaces_order_id: "old", timestamp_ns: 100,
};

test("split modify rejects correct only the matching strategy's rollback, in either order", () => {
  for (const [first, second] of [[rollbackLine, crossLine], [crossLine, rollbackLine]]) {
    const context = page();
    const update = (strategy_id, ...lines) => context.applyStrategyLog({ strategy_id, lines });
    update("a", first);
    update("b", second);
    send(context, "a", ["error"]);
    assert.equal(count(context, "a"), first === rollbackLine ? 2 : 1);
    update("a", second);
    assert.equal(count(context, "a"), 1);
    assert.equal(count(context, "b"), second === rollbackLine ? 1 : 0);
    update("a", rollbackLine);
    assert.equal(count(context, "a"), 2, "a match is consumed once");
  }
});

test("a later modify, a new session, and opening the log cannot undo unrelated errors", async () => {
  const context = page();
  const update = (...lines) => context.applyStrategyLog({ strategy_id: "a", lines });
  update(rollbackLine);
  update({ ...crossLine, timestamp_ns: 200 });
  assert.equal(count(context, "a"), 1);
  update({ kind: "new_session", level: "info" }, crossLine);
  assert.equal(count(context, "a"), 1);
  await context.selectLogStrategy("a");
  await context.selectLogStrategy("a");
  update(rollbackLine);
  assert.equal(count(context, "a"), 1);
});
