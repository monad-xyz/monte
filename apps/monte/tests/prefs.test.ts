import { test } from "node:test";
import assert from "node:assert/strict";
import { DEFAULT_PREFS, LEVELS, RAIL_WIDTH, validPrefs, type Prefs } from "../src/lib/prefs.ts";

const prefs = (over: Record<string, unknown>) => validPrefs({ ...DEFAULT_PREFS, ...over } as Prefs);

test("validPrefs keeps what it understands", () => {
  assert.deepEqual(validPrefs({ ...DEFAULT_PREFS }), { ...DEFAULT_PREFS, notify: DEFAULT_PREFS.notify === true });
});

test("validPrefs puts back unknown choices", () => {
  const out = prefs({ strategyTab: "gone", tableView: "nope", strategyView: "x", marketView: "y", marketWindow: 7 });
  assert.equal(out.strategyTab, DEFAULT_PREFS.strategyTab);
  assert.equal(out.tableView, DEFAULT_PREFS.tableView);
  assert.equal(out.strategyView, DEFAULT_PREFS.strategyView);
  assert.equal(out.marketView, DEFAULT_PREFS.marketView);
  assert.equal(out.marketWindow, DEFAULT_PREFS.marketWindow);
});

test("validPrefs clamps numbers and drops malformed lists", () => {
  const out = prefs({
    levels: 9999, bookLevels: "abc", railWidth: 10,
    workspace: [{ instrument: "a" }, null, { instrument: 3 }],
    layouts: { ok: ["x", "y"], bad: [1], worse: "z" },
    expanded: "no",
  });
  assert.equal(out.levels, LEVELS.max);
  assert.equal(out.bookLevels, DEFAULT_PREFS.bookLevels);
  assert.equal(out.railWidth, RAIL_WIDTH.min);
  assert.deepEqual(out.workspace, [{ instrument: "a" }]);
  assert.deepEqual(out.layouts, { ok: ["x", "y"] });
  assert.deepEqual(out.expanded, []);
});

test("validPrefs reads booleans strictly where off is the default, loosely where on is", () => {
  const out = prefs({ notify: "yes", characterKeys: undefined, overviewBooks: 0, marketOrders: null });
  assert.equal(out.notify, false);
  assert.equal(out.characterKeys, true);
  assert.equal(out.overviewBooks, true);
  assert.equal(out.marketOrders, true);
});

test("validPrefs keeps each strategy's book choices and drops malformed ones", () => {
  const out = prefs({
    strategyBooks: {
      s1: { hidden: ["A"], shown: ["B", 3] },
      s2: { hidden: [], shown: [] },
      s3: "nope",
      s4: { shown: ["C"] },
    },
  });
  assert.deepEqual(out.strategyBooks, { s1: { hidden: ["A"], shown: ["B"] }, s4: { hidden: [], shown: ["C"] } });
  assert.deepEqual(prefs({ strategyBooks: ["x"] }).strategyBooks, {});
});
