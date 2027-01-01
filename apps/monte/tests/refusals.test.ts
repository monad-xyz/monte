import { test } from "node:test";
import assert from "node:assert/strict";
import { logRefusals, missingFills } from "../src/lib/refusals.ts";
import { latest } from "../src/lib/orderLog.ts";
import type { LogLine } from "../src/lib/types.ts";

let n = 0;
const line = (s: number, kind: string, reject_reason: string | null = null, over: Partial<LogLine> = {}): LogLine => ({
  id: ++n, timestamp_ns: s * 1e9, kind, reject_reason, side: "buy", instrument: "KURU2.A", internal_order_id: `Strategy:s|Quoter:q|${over.side ?? "buy"}|${n}`,
  price: 1, quantity: 1, text: "", tier: reject_reason ? "watch" : null, ...over,
});
const times = (count: number, make: (i: number) => LogLine) => Array.from({ length: count }, (_, i) => make(i));
const titles = (lines: LogLine[], s: number) => logRefusals(lines, s * 1000).map(r => r.title);

test("ten refusals in a row on a side warn, and only an accepted order on that side ends the run", () => {
  const cross = (i: number) => line(1000 + i, i % 2 ? "reject" : "modify_reject", "post_only_would_cross");
  assert.deepEqual(titles(times(9, cross), 1010), []);
  assert.deepEqual(titles(times(10, cross), 1010), ["Orders keep being refused"]);
  const broken = (by: LogLine) => titles([...times(5, cross), by, ...times(5, cross)], 1010);
  assert.deepEqual(broken(line(1005, "ack")), []);
  assert.deepEqual(broken(line(1005, "ack", null, { side: "sell" })), ["Orders keep being refused"], "the other side");
  assert.deepEqual(broken(line(1005, "new_session", null, { new_session: true })), [], "a restart counts afresh");
  assert.deepEqual(titles(times(10, cross), 1400), [], "over, if nothing came of it since");
});

test("a run of a routine reason warns too, and kinds are counted apart", () => {
  assert.deepEqual(titles(times(10, i => line(1000 + i, "modify_reject", "replaced_order_gone", { tier: "routine" })), 1010), ["Orders keep being refused"]);
  const mixed = [...times(9, i => line(1000 + i, "reject", "post_only_would_cross")), ...times(2, i => line(1010 + i, "reject", "not_sent"))];
  assert.deepEqual(titles(mixed, 1012), []);
  assert.deepEqual(titles([...mixed, line(1012, "reject", "not_sent")], 1012), ["Orders not reaching the venue"]);
});

test("the second refused cancel of one order is critical, unless it does not count toward the shutdown", () => {
  const cancel = (s: number, reason: string, id = "x|1") => line(s, "cancel_reject", reason, { internal_order_id: id });
  const [found] = logRefusals([cancel(1000, "order_not_live"), cancel(1001, "venue_error")], 1_002_000);
  assert.deepEqual([found.title, found.severity], ["Cancel refused again", "critical"]);
  assert.deepEqual(titles([cancel(1000, "order_not_live"), cancel(1001, "order_not_live", "x|2")], 1002), []);
  assert.deepEqual(titles([cancel(1000, "order_not_live"), line(1001, "cancel_ack", null, { internal_order_id: "x|1" }), cancel(1002, "order_not_live")], 1002), []);
  for (const reason of ["batch_rolled_back", "order_already_filled", "rate_limited"]) {
    assert.deepEqual(titles([cancel(1000, reason), cancel(1000.1, reason)], 1002), [], reason);
  }
});

test("rate limits warn at the third wait, a burst refused at once being one", () => {
  const limited = (s: number) => line(s, "reject", "rate_limited");
  assert.deepEqual(titles([limited(1000), limited(1000.1), limited(1000.2), limited(1001.2)], 1002), []);
  assert.deepEqual(titles([limited(1000), limited(1001.1), limited(1003.2)], 1004), ["Rate limited repeatedly"]);
  assert.deepEqual(titles([limited(1000), limited(1001.1), limited(1003.2)], 1070), []);
});

test("a venue reconnecting for 20 s warns until an order is accepted", () => {
  const down = (s: number) => line(s, "cancel_reject", "reconnecting", { internal_order_id: "x|1" });
  assert.deepEqual(titles([down(1000), down(1019)], 1019), []);
  assert.deepEqual(titles([down(1000), down(1021)], 1021), ["Venue still reconnecting"]);
  assert.deepEqual(titles([down(1000), down(1021), line(1022, "ack")], 1022), []);
  assert.deepEqual(titles([down(1000), down(1200)], 1200), [], "two short losses");
});

test("over a fifth of enough submits refused warns; routine refusals are left out", () => {
  const mix = (refused: number, accepted: number, over: Partial<LogLine> = {}) => titles([
    ...times(refused, i => line(1000 + i, "reject", "post_only_would_cross", { internal_order_id: `a${i}|buy|1`, ...over })),
    ...times(accepted, i => line(1030 + i, "ack")),
  ], 1060);
  assert.deepEqual(mix(5, 15), ["Many orders refused"]);
  assert.deepEqual(mix(4, 16), []);
  assert.deepEqual(mix(5, 14), [], "too few to say");
  assert.deepEqual(mix(5, 15, { tier: "routine" }), []);
});

test("a filled order warns once its fill is 30 s late", () => {
  const strategy = (status: string) => ({ strategy_id: "s", active_orders: [{ side: "buy" as const, instrument: "KURU2.A", price: 1, status, updated_timestamp: 1000e9 }] });
  assert.equal(missingFills(strategy("pending_fill"), 1_029_000).length, 0);
  assert.equal(missingFills(strategy("pending_fill"), 1_030_000)[0].title, "Fill not received");
  assert.equal(missingFills(strategy("resting"), 1_090_000).length, 0);
});

test("the order list leaves routine lines out but keeps an order the venue dropped", () => {
  const lines = [line(1, "expired", null, { tier: "routine" }), line(2, "expired"), line(3, "cancel_reject", "order_already_filled", { tier: "routine" }), line(4, "reject", "post_only_would_cross")];
  assert.deepEqual(latest(lines, "orders", 9).map(e => e.action), ["Rejected", "Expired"]);
});
