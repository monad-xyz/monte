import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const read = file => readFileSync(new URL("../src/monte/paper/" + file, import.meta.url), "utf8");
const graph = vm.runInNewContext(read("blocks.js") + "\nsignalGraph");

test("shared inputs are drawn once, after every consumer, independent of JSON order", () => {
  const strategy = JSON.parse(read("starter_strategy.json"));
  strategy.signals.reverse();
  const before = JSON.stringify(strategy);
  const { nodes, dependsOn } = graph(strategy);
  assert.equal(nodes.size, strategy.signals.length);
  const fair = strategy.actors[0].valuation;
  assert.equal(nodes.get(fair).depth, 1);
  assert.equal(nodes.get("Midpoint:coinbase_price").depth, 4);
  for (const node of nodes.values()) {
    for (const input of node.inputs) assert.ok(nodes.get(input).depth > node.depth);
  }
  assert.ok(dependsOn(fair, "EMA:coinbase_average"));
  assert.ok(dependsOn(fair, fair));
  assert.ok(!dependsOn("EMA:coinbase_average", fair));
  assert.equal(JSON.stringify(strategy), before);
});

test("nested references match whole IDs and keep unrelated signals visible", () => {
  const { nodes } = graph({ actors: [], signals: [
    { id: "A:x", sources: [{ input: "B:x" }], text: "See C:x" },
    { id: "B:x", value: 0 }, { id: "C:x", enabled: false },
  ] });
  assert.deepEqual([...nodes.get("A:x").inputs], ["B:x"]);
  assert.equal(nodes.get("C:x").depth, 1);
});

test("invalid graphs report an error so the editor can keep the JSON draft", () => {
  assert.throws(() => graph({ actors: [], signals: [{ id: "a" }, { id: "a" }] }), /unique ID/);
  assert.throws(() => graph({ actors: [], signals: [
    { id: "a", input: "b" }, { id: "b", inputs: ["a"] },
  ] }), /Circular/);
  assert.throws(() => graph({ actors: "bad" }), /arrays/);
});

const { create, constantId, compactConstants, setReference, StrategyGraph } = vm.runInNewContext(
  read("blocks.js") + "\n" + read("block_controls.js") +
  "\n({create: newSignal, constantId, compactConstants, setReference, StrategyGraph})"
);
test("a new Signal is independent until an existing block selects it", () => {
  const strategy = JSON.parse(read("starter_strategy.json"));
  const schema = { params: { instrument: { kind: "str" } } };
  const signal = create("Midpoint", "offset", schema, strategy);
  assert.equal(signal.instrument, strategy.actors[0].instrument);
  strategy.signals.push(signal);
  const fair = strategy.signals.find(item => item.id === strategy.actors[0].valuation);
  assert.equal(graph(strategy).dependsOn(fair.id, signal.id), false);
  assert.throws(() => create("Midpoint", "offset", schema, strategy), /already exists/);
  fair.signals.push(signal.id);
  fair.weights.push(0);
  assert.equal(graph(strategy).dependsOn(fair.id, signal.id), true);
});

test("new computed Signals use existing inputs or one shared inline Constant", () => {
  const schema = { params: { input: { kind: "Signal" }, clock: { kind: "Signal" }, length: { kind: "Signal" } } };
  const strategy = JSON.parse(read("starter_strategy.json"));
  const ema = create("EMA", "smooth", schema, strategy);
  assert.equal(ema.input, "Microprice:lighter_price");
  assert.equal(ema.clock, "TimeClock:half_second");
  assert.equal(ema.length, "Constant:60_ticks");
  const empty = { signals: [] };
  const seeded = create("EMA", "smooth", schema, empty);
  assert.equal(empty.signals.length, 1);
  assert.equal(empty.signals[0].type, "Constant");
  assert.equal(seeded.length, seeded.input);
  assert.equal(seeded.clock, seeded.input);
});

test("search ranks an exact name above prefixes and descriptions without changing catalog order", () => {
  const filter = vm.runInNewContext(read("block_controls.js") + "\nfilterChoices");
  const options = [
    { label: "Microprice", detail: "Weighted midpoint" },
    { label: "midpoint_fast", detail: "EMA:midpoint_fast" },
    { label: "Midpoint", detail: "Midpoint:reference" },
  ];
  assert.deepEqual(Array.from(filter(options, " MIDPOINT "), item => item.label),
    ["Midpoint", "midpoint_fast", "Microprice"]);
  assert.equal(filter(options, "ema:")[0], options[1]);
  assert.equal(filter(options, "absent").length, 0);
  assert.equal(filter(options, "")[0], options[0]);
});

test("all input menus offer one Constant even if no eligible nodes remain", () => {
  const owner = "EMA:one";
  const view = graph({ actors: [], signals: [
    { type: "EMA", id: owner, length: "Constant:length" },
    { type: "Constant", id: "Constant:length", value: 60 },
    { type: "Constant", id: "Constant:other", value: 5 },
  ] });
  const choices = StrategyGraph.prototype.choices.call(view, owner, "Constant:length");
  assert.equal(choices.length, 2);
  assert.equal(choices[1].label, "Add Signal");
  assert.equal(choices[0].constant, true);
  assert.equal(choices[0].selected, true);
});

test("equal inline values share an ID and editing one slot splits it off", () => {
  const strategy = JSON.parse(read("starter_strategy.json"));
  const average = strategy.signals.find(s => s.type === "EMA");
  const mix = strategy.signals.find(s => s.id === strategy.actors[0].valuation);
  const original = average.length;
  mix.signals.push(constantId(strategy, 60));
  mix.weights.push(0);
  assert.equal(mix.signals.at(-1), original);
  setReference(strategy, average, "length", constantId(strategy, 30));
  assert.notEqual(average.length, original);
  assert.equal(strategy.signals.find(s => s.id === original).value, 60);
  setReference(strategy, average, "length", constantId(strategy, 60));
  assert.equal(average.length, original);
  assert.equal(strategy.signals.filter(s => s.type === "Constant").length, 1);
  setReference(strategy, average, "length", average.input);
  assert.ok(strategy.signals.some(s => s.id === original));
  mix.signals.pop();
  compactConstants(strategy, original);
  assert.ok(!strategy.signals.some(s => s.id === original));
});

test("deduplication rewrites nested references without touching names, text or ordinary numbers", () => {
  const strategy = {
    actors: [{ valuation: "Constant:b", quantity: 2 }],
    signals: [
      { id: "Constant:a", type: "Constant", value: 2 },
      { id: "Constant:b", type: "Constant", value: 2 },
      { id: "Constant:0", type: "Constant", value: 3 },
      { id: "Expression:x", type: "Expression", signals: ["Constant:b"], expression: "s0 + 2" },
    ],
    pnl_mark_signal: { MON: "Constant:b" },
  };
  assert.equal(compactConstants(strategy), true);
  assert.equal(strategy.signals.length, 3);
  assert.equal(strategy.actors[0].valuation, "Constant:a");
  assert.equal(strategy.actors[0].quantity, 2);
  assert.equal(strategy.pnl_mark_signal.MON, "Constant:a");
  assert.deepEqual(strategy.signals.at(-1).signals, ["Constant:a"]);
  assert.equal(strategy.signals.at(-1).expression, "s0 + 2");
  assert.equal(compactConstants(strategy), false);
  assert.notEqual(constantId(strategy, 0), "Constant:0");
  for (const n of [-1.25, 1e-12, 0]) {
    const id = constantId(strategy, n);
    assert.match(id, /^Constant:[a-zA-Z0-9_-]+$/);
    assert.equal(constantId(strategy, n), id);
  }
});

const EditHistory = vm.runInNewContext(read("blocks.js") + "\nEditHistory");

test("one undo restores all digits typed during a field edit", () => {
  const edits = new EditHistory("original");
  const group = {};
  edits.record("one", { label: "Weight", before: 0, after: 1, group });
  edits.record("ten", { label: "Weight", before: 1, after: 10, group });
  assert.equal(edits.last.before, 0);
  assert.equal(edits.last.after, 10);
  edits.record("new signal", { label: "Signal", before: "None", after: "EMA:slow" });
  assert.equal(edits.undo(), "ten");
  assert.equal(edits.last.label, "Weight");
  assert.equal(edits.undo(), "original");
  assert.equal(edits.last, undefined);
});

test("JSON edits show the changed lines and preserve incomplete drafts", () => {
  const edits = new EditHistory('{\n  "n": 2\n}');
  edits.record('{\n  "n": \n}');
  assert.equal(edits.last.label, "JSON · Line 2");
  assert.equal(edits.last.before, '"n": 2');
  assert.equal(edits.last.after, '"n":');
  edits.record('{\n  "n": 42\n}');
  assert.equal(edits.undo(), '{\n  "n": \n}');
  assert.equal(edits.undo(), '{\n  "n": 2\n}');
});

test("reverting an edit in the same group leaves no undo step", () => {
  const edits = new EditHistory("a");
  const group = {};
  edits.record("b", null, group);
  edits.record("a", null, group);
  assert.equal(edits.last, undefined);
});

test("undo and redo traverse grouped block edits and JSON in both directions", () => {
  const edits = new EditHistory("initial");
  const group = {};
  edits.record("1", { label: "Weight", before: 0, after: 1, group });
  edits.record("12", { label: "Weight", before: 1, after: 12, group });
  edits.record("incomplete JSON");
  for (let i = 0; i < 3; i++) {
    assert.equal(edits.undo(), "12");
    assert.equal(edits.undo(), "initial");
    assert.equal(edits.undo(), "initial");
    assert.equal(edits.next.before, 0);
    assert.equal(edits.next.after, 12);
    assert.equal(edits.redo(), "12");
    assert.equal(edits.last.label, "Weight");
    assert.equal(edits.redo(), "incomplete JSON");
    assert.equal(edits.redo(), "incomplete JSON");
    assert.equal(edits.next, undefined);
  }
});

test("only a new edit discards the redo stack", () => {
  const edits = new EditHistory("a");
  edits.record("b");
  edits.record("c");
  edits.undo();
  edits.record("b");
  assert.ok(edits.next);
  edits.record("d");
  assert.equal(edits.next, undefined);
  assert.equal(edits.redo(), "d");
  assert.equal(edits.undo(), "b");
  assert.equal(edits.undo(), "a");
});

const addFeeds = vm.runInNewContext(read("blocks.js") + "\naddReferencedFeeds");

test("add known referenced feeds once and preserve explicit feed settings", () => {
  const strategy = JSON.parse(read("starter_strategy.json"));
  const settings = { instrument: "COINBASE.MONUSD", enabled: true };
  strategy.feeds = [settings];
  strategy.signals.push({ instrument: "BINANCE.MONUSDT" }, { instrument: "BINANCE.MONUSDT" },
    { instrument: "UNKNOWN" }, { expression: "BINANCE.MONUSDTP" });
  const markets = ["LIGHTER.MONUSDCP", "BINANCE.MONUSDT", "BINANCE.MONUSDTP", "COINBASE.MONUSD"];
  assert.deepEqual([...addFeeds(strategy, markets)], ["BINANCE.MONUSDT", "LIGHTER.MONUSDCP"]);
  assert.deepEqual(strategy.feeds.map(item => item.instrument), ["COINBASE.MONUSD", "BINANCE.MONUSDT", "LIGHTER.MONUSDCP"]);
  assert.equal(strategy.feeds[0], settings);
  assert.equal(addFeeds(strategy, markets).length, 0);
  delete strategy.feeds;
  assert.equal(addFeeds(strategy, markets).length, 3);
});

test("a new strategy quotes only the chosen market and uses its default PnL mark", () => {
  const create = vm.runInNewContext(read("blocks.js") + "\nsingleMarketStrategy");
  const instrument = "EXTENDED.BTCUSDCP";
  const strategy = JSON.parse(JSON.stringify(create(read("starter_strategy.json"), instrument, 0.001)));
  assert.deepEqual(strategy.feeds, [{ instrument }]);
  assert.equal(strategy.actors[0].instrument, instrument);
  assert.equal(strategy.actors[0].quantity, 0.001);
  assert.deepEqual(strategy.signals, [
    { id: strategy.actors[0].valuation, type: "Microprice", instrument, exclude_own_orders: true },
  ]);
  assert.equal(strategy.pnl_mark_signal, undefined);
});

test("New strategy lists MON markets first and sorts each group by full name", () => {
  const sorted = vm.runInNewContext(read("blocks.js") + "\nstrategyMarkets");
  const names = ["OKX.MONTRY", "KRAKEN.BTCUSD", "LIGHTER.MONUSDCP", "BYBIT.MONUSDTP",
    "COINBASE.MONUSD", "BINANCE.ADAUSDT", "HYPERLIQUID.MONADUSDC"];
  const markets = new Map(names.map(name => [name, {}]));
  assert.deepEqual(Array.from(sorted(markets), ([name]) => name), ["BYBIT.MONUSDTP", "COINBASE.MONUSD",
    "LIGHTER.MONUSDCP", "OKX.MONTRY", "BINANCE.ADAUSDT", "HYPERLIQUID.MONADUSDC", "KRAKEN.BTCUSD"]);
  assert.deepEqual([...markets.keys()], names);
});

test("Add Signal avoids circular inputs and leaves failed additions out of the draft", () => {
  const owner = { type: "EMA", id: "EMA:one" };
  const strategy = { actors: [], signals: [owner, { type: "EMA", id: "EMA:two", input: owner.id }] };
  const eligible = id => !graph(strategy).dependsOn(id, owner.id);
  const input = { kind: "Signal" };
  assert.throws(() => create("EMA", "new", { params: { input, unknown: {} } }, strategy, eligible));
  assert.equal(strategy.signals.length, 2);
  const added = create("EMA", "new", { params: { input } }, strategy, eligible);
  strategy.signals.push(added);
  setReference(strategy, owner, "input", added.id);
  assert.equal(added.input, "Constant:1");
  assert.equal(graph(strategy).dependsOn("EMA:two", added.id), true);
});

test("renaming a block updates full IDs in nested inputs, actors and the PnL mark", () => {
  const rename = vm.runInNewContext(read("blocks.js") + "\nrenameBlock");
  const strategy = JSON.parse(read("starter_strategy.json"));
  const actor = strategy.actors[0];
  const price = strategy.signals[0];
  const fair = strategy.signals.at(-1);
  actor.nested = [{ value: price.id, note: "See " + price.id }];
  const change = rename(strategy, price, "book");
  assert.equal(change.before, "Microprice:lighter_price");
  assert.equal(strategy.pnl_mark_signal, "Microprice:book");
  assert.equal(actor.nested[0].value, "Microprice:book");
  assert.equal(actor.nested[0].note, "See Microprice:lighter_price");
  assert.equal(fair.signals[0], price.id);
  assert.throws(() => rename(strategy, fair, "depth_lean"), /already exists/);
  assert.throws(() => rename(strategy, fair, "bad name"), /letters/);
  assert.equal(actor.valuation, fair.id);
  rename(strategy, fair, "new_price");
  assert.equal(actor.valuation, "LinearCombination:new_price");
  rename(strategy, actor, "maker");
  assert.equal(actor.id, "Quoter:maker");
  assert.ok(graph(strategy).dependsOn(actor.valuation, price.id));
});

test("fixed choices follow the current level count and book field settings", () => {
  const options = vm.runInNewContext(read("block_controls.js") + "\nparameterOptions");
  const actor = JSON.parse(read("starter_strategy.json")).actors[0];
  const modes = ["cancel_then_submit", "cancel_and_submit", "submit_then_cancel", "modify"];
  const choices = options(actor, "price_change_mode", modes);
  assert.deepEqual(choices.map(item => item.label), modes);
  assert.deepEqual(choices.filter(item => item.selected).map(item => item.label), [actor.price_change_mode]);
  actor.num_levels = 2;
  assert.equal(options(actor, "price_change_mode", modes).some(item => item.label === "modify"), false);
  const field = { type: "BookField", field: "far_price", exclude_own_orders: true };
  const fields = ["price", "quantity", "near_price", "far_price"];
  assert.deepEqual(options(field, "field", fields).map(item => item.label), ["price", "quantity"]);
  assert.equal(field.field, "far_price");
});

test("only the matching parameter receives its dropdown choices", () => {
  const hours = { days: ["Mon"], time_zone: "UTC" };
  const feed = { seeding_mode: "default" };
  const view = Object.create(StrategyGraph.prototype);
  view.catalog = { trading_hours: { days: ["Mon", "Tue"], time_zone: ["UTC"] },
    feed_settings: { seeding_mode: ["default", "immediate"] } };
  view.strategy = { trading_hours: hours, feed_settings: { "EXAMPLE.TEST": feed } };
  assert.deepEqual(view.parameterChoices(hours.days, "0"), ["Mon", "Tue"]);
  assert.deepEqual(view.parameterChoices(hours, "time_zone"), ["UTC"]);
  assert.deepEqual(view.parameterChoices(feed, "seeding_mode"), ["default", "immediate"]);
  assert.equal(view.parameterChoices({}, "seeding_mode"), undefined);
  assert.equal(view.parameterChoices({}, "expression", { kind: "str" }), undefined);
  assert.deepEqual(view.parameterChoices({}, "side", { choices: ["bid", "ask"] }), ["bid", "ask"]);
});

const readings = vm.runInNewContext(read("blocks.js") + "\nsignalReadings");
test("live readings preserve zero and integer text, and explain invalid dependencies", () => {
  const strategy = JSON.parse(read("starter_strategy.json"));
  const { nodes } = graph(strategy);
  const input = "Microprice:lighter_price", output = strategy.actors[0].valuation;
  const values = Object.fromEntries([...nodes.keys()].map(id => [id, 0]));
  const feeds = [{ instrument: strategy.actors[0].instrument, valid: false, stale: true }];
  const snapshot = () => readings(nodes, strategy, strategy, { run: "A", values, feeds });
  assert.equal(snapshot().get(input).text, "0");
  values[input] = "9007199254740993";
  assert.equal(snapshot().get(input).text, values[input]);
  values[input] = values[output] = null;
  assert.equal(snapshot().get(input).text, "Stale feed");
  assert.equal(snapshot().get(output).state, "invalid");
  assert.match(snapshot().get(output).detail, /Microprice:lighter_price/);
  assert.equal(readings(nodes, strategy, strategy, { run: "A" }).get(output).state, "idle");
  assert.equal(readings(nodes, strategy, strategy, {}).get(output).state, "idle");
});

test("draft edits hide live values for downstream signals until applied or undone", () => {
  const strategy = JSON.parse(read("starter_strategy.json"));
  const draft = structuredClone(strategy);
  const { nodes } = graph(draft);
  const values = Object.fromEntries([...nodes.keys()].map(id => [id, 1]));
  const snapshot = () => readings(nodes, draft, strategy, { run: "B", values });
  const clock = nodes.get("TimeClock:half_second").signal;
  clock.interval_seconds = 2;
  assert.equal(snapshot().get(clock.id).state, "draft");
  assert.equal(snapshot().get(draft.actors[0].valuation).state, "draft");
  assert.equal(snapshot().get("Microprice:lighter_price").state, "live");
  clock.interval_seconds = 0.5;
  assert.equal(snapshot().get(draft.actors[0].valuation).state, "live");
});

test("only signals that use the edited feed lose their live readings", () => {
  const strategy = JSON.parse(read("starter_strategy.json"));
  const draft = structuredClone(strategy);
  const { nodes } = graph(draft);
  const values = Object.fromEntries([...nodes.keys()].map(id => [id, 1]));
  values["PriceForSize:lighter_deep_price"] = null;
  draft.feed_settings = { "COINBASE.MONUSD": { seeding_mode: "immediate" } };
  const result = readings(nodes, draft, strategy, { run: "C", values });
  assert.equal(result.get("Microprice:lighter_price").state, "live");
  assert.equal(result.get("PriceForSize:lighter_deep_price").text, "Check book depth");
  assert.equal(result.get("Midpoint:coinbase_price").state, "draft");
  assert.equal(result.get(draft.actors[0].valuation).state, "draft");
});
