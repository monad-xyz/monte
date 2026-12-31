import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../src/monte/paper/watch.js", import.meta.url), "utf8");
const { currentBook, priceWindow, samplePrice, quoteLines, traceSteps } = vm.runInNewContext(
  source + "\n({currentBook, priceWindow, samplePrice, quoteLines, traceSteps})"
);

test("comparison starts at the first shared sample and preserves raw prices", () => {
  const lines = [{points: [[1, 1], [2, 10], [3, 15]]}, {points: [[2, 30], [3, 15]]}, {points: []}];
  const result = priceWindow(lines, 3, 10, true);
  assert.equal(result[0].data[0][0], 2);
  assert.equal(result[0].data.at(-1)[1], 50);
  assert.equal(result[1].data.at(-1)[1], -50);
  assert.equal(result[2].data.length, 0);
  assert.equal(priceWindow(lines, 3, 1, false)[0].data[0][1], 10);
  assert.equal(lines[0].points.length, 3);
});

test("samples retain 30 minutes with at most one point per second", () => {
  const history = [];
  for (const time of [0, 2000, 2300, 1801000]) samplePrice(history, time, time);
  assert.deepEqual(history.map(p => p[0]), [2300, 1801000]);
});

test("a stale, invalid or one-sided book cannot report a live price", () => {
  const book = {valid: true, mid: 3, best_bid: {}, best_ask: {}, last_update_ns: 1e9};
  assert.ok(currentBook(book, 30000));
  assert.ok(!currentBook(book, 32000));
  assert.ok(!currentBook({...book,valid:false}, 1000));
  assert.ok(!currentBook({...book,best_bid:null}, 1000));
});

test("charts retain both quotes even when only the spread changes", () => {
  const history = [[0, 100]];
  samplePrice(history, 1000, 100, 99, 101);
  samplePrice(history, 2000, 100, 98, 102);
  const [bid, ask] = quoteLines(history);
  assert.deepEqual(Array.from(bid.points, point => [...point]), [[1000, 99], [2000, 98]]);
  assert.deepEqual(Array.from(ask.points, point => [...point]), [[1000, 101], [2000, 102]]);
  assert.equal(priceWindow([{points: history}], 2000, 2000, true)[0].data.at(-1)[1], 0);
});

test("prices step at the update time and the cursor skips gaps", () => {
  const path = [];
  const ctx = {
    moveTo: (x,y) => path.push(["move",x,y]),
    lineTo: (x,y) => path.push(["line",x,y]),
  };
  const trace = hover => traceSteps(ctx, [[0,10],[1000,11],[5000,9]], t => t, p => p, hover);
  assert.equal(trace(999), 10);
  assert.deepEqual(path, [["move",0,10],["line",1000,10],["line",1000,11],["move",5000,9]]);
  assert.equal(trace(1000), 11);
  assert.equal(trace(3000), undefined);
});
