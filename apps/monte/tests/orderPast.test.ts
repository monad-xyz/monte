import { test } from "node:test";
import assert from "node:assert/strict";
import { orderPast } from "../src/lib/orderPast.ts";
import { MarketHistory, firstKnown } from "../src/lib/marketHistory.ts";
import type { Book, LogLine, Order, Strategy } from "../src/lib/types.ts";

const M = "KURU2.MONUSDC";
let next = 0;
const line = (s: number, kind: string, id: string | null, text: string): LogLine =>
  ({ id: ++next, timestamp_ns: s * 1e9, level: "info", kind, text, internal_order_id: id });
const read = (lines: LogLine[], market: string | null = M) => orderPast("s1", lines, market, ns => Number(ns) / 1e6);

test("an order is followed from its confirmation to its end", () => {
  const { spans, fills } = read([
    line(1, "submit", "a", "SUB Bid 10 MON @ 0.02 USDC"),
    line(2, "ack", "a", "ACK SUB Bid 10 MON @ 0.02 USDC"),
    line(4, "modify_ack", "a", "ACK MOD Bid 10 MON @ 0.021 USDC"),
    line(5, "fill", "a", "FILL Bid 4 MON @ 0.021 USDC"),
    line(6, "fill", "a", "FILL Bid 6 MON @ 0.021 USDC"),
    line(7, "ack", "b", "ACK SUB Ask 5 MON @ 0.03 USDC"),
    line(8, "cancel_ack", "b", "ACK CXL Ask 5 MON @ 0.03 USDC"),
    line(9, "ack", "c", "ACK SUB Ask 5 MON @ 0.031 USDC"),
  ]);
  assert.deepEqual(spans.map(s => [s.id, s.side, s.price, s.start, s.end, s.outcome]), [
    ["a", "buy", 0.02, 2000, 4000, "moved"],
    ["a", "buy", 0.021, 4000, 6000, "filled"],
    ["b", "sell", 0.03, 7000, 8000, "canceled"],
    ["c", "sell", 0.031, 9000, null, "active"],
  ]);
  assert.deepEqual(fills.map(f => [f.quantity, f.partial]), [[4, true], [6, false]]);
});

test("another run's orders, and lines whose market is unknown, are left out", () => {
  const lines = [
    line(1, "fill", "a", "FILL Bid 4 MON @ 0.021 USDC"),
    line(2, "info", null, "new session x"),
    line(3, "fill", "a", "FILL Bid 5 MON @ 0.022 USDC"),
  ];
  assert.deepEqual(read(lines).fills.map(f => f.quantity), [5]);
  assert.equal(read(lines, null).fills.length, 0);
});

test("the past joins what was recorded without repeating it", () => {
  const book: Book = { instrument: M, bids: [{ price: 0.02, quantity: 1 }], asks: [{ price: 0.03, quantity: 1 }] };
  const order = (id: string, price: number, filled: number): Order => ({
    internal_order_id: id, side: "buy", instrument: M, price, quantity: 10, remaining_quantity: 10 - filled,
    filled_quantity: filled, created_timestamp: 1e9, updated_timestamp: 90e9,
  });
  const strategy = { strategy_id: "s1", active_orders: [order("open", 0.021, 4)] } as Strategy;
  const history = new MarketHistory();
  const lines = [
    line(1, "ack", "open", "ACK SUB Bid 10 MON @ 0.02 USDC"),
    line(20, "ack", "gone", "ACK SUB Bid 10 MON @ 0.019 USDC"),
    line(30, "fill", "gone", "FILL Bid 10 MON @ 0.019 USDC"),
    line(50, "modify_ack", "open", "ACK MOD Bid 10 MON @ 0.021 USDC"),
    line(90, "fill", "open", "FILL Bid 4 MON @ 0.021 USDC"),
    line(120, "ack", "later", "ACK SUB Bid 10 MON @ 0.02 USDC"),
    line(130, "cancel_ack", "later", "ACK CXL Bid 10 MON @ 0.02 USDC"),
  ];
  assert.equal(history.needsPast("s1"), false, "nothing to join until its orders have been seen");
  history.record(100_000, new Map([[M, book]]), [{ strategy, online: true }], (_s, ns) => Number(ns) / 1e6);
  assert.equal(history.needsPast("s1"), true);
  history.addPast("s1", read(lines));
  history.addPast("s1", read(lines));

  const entry = history.get(M)!;
  assert.deepEqual(entry.spans.map(s => [s.id, s.price, s.start, s.end]).sort((a, b) => Number(a[2]) - Number(b[2])), [
    ["open", 0.02, 1000, 50_000],
    ["gone", 0.019, 20_000, 30_000],
    ["open", 0.021, 50_000, null],
  ]);
  assert.deepEqual(entry.fills.map(f => [f.orderId, f.t]), [["gone", 30_000], ["open", 90_000]]);
  assert.equal(firstKnown(entry, ["s1"]), 1000);
  assert.equal(firstKnown(entry, ["other"]), 100_000, "another strategy's orders do not stretch the chart");
});
