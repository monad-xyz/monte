import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../src/ui/viewer.js", import.meta.url), "utf8");
const line = (id, text) => ({ id, text, level: "info" });

/// A page with strategy "s" open, talking to a viewer whose stored lines are `server.lines`.
function page(server) {
  const listeners = {};
  const context = vm.createContext({
    logStrategyId: "s", logLines: [], logRequestToken: 0, LOG_LINE_LIMIT: 2000,
    strategyErrorCounts: new Map(), books: new Map(), ladders: new Set(), latestStatus: null,
    els: { strategiesPanel: { open: true }, logBody: {} },
    renderLog() {}, renderStatus() {}, renderStrategyPanel() {}, loadChartHistory() {},
    logLineVisible: () => false, escapeHtml: String,
    fetch: () => server.fetch(),
    EventSource: class {
      addEventListener(name, listener) { listeners[name] = listener; }
      close() {}
    },
  });
  for (const [start, end] of [
    ["async function loadLogHistory(", "/// Pressing Chart on"],
    ["function applyStrategyLog(", "function renderLog("],
    ["let events;", "syncLadderSubscriptions();\nupdatePanelVisibility();"],
  ]) {
    vm.runInContext(source.slice(source.indexOf(start), source.indexOf(end)), context);
  }
  context.syncLadderSubscriptions();
  return {
    async connect() {
      listeners.open();
      await new Promise(resolve => setImmediate(resolve));
    },
    stream: (...lines) => listeners.strategy_log({ data: JSON.stringify({ strategy_id: "s", lines }) }),
    texts: () => Array.from(context.logLines, entry => entry.text),
  };
}
const viewer = lines => {
  const server = {
    lines,
    fetch: async () => ({ ok: true, json: async () => ({ lines: server.lines }) }),
  };
  return server;
};

test("reconnecting to the same viewer adds the lines it missed", async () => {
  const server = viewer([line(1, "a"), line(2, "b")]);
  const tab = page(server);
  await tab.connect();
  server.lines = [...server.lines, line(3, "c")];
  await tab.connect();
  assert.deepEqual(tab.texts(), ["a", "b", "c"]);
});

test("reconnecting to a restarted viewer drops the old viewer's lines", async () => {
  const server = viewer([line(1, "old 1"), line(2, "old 2"), line(3, "old 3")]);
  const tab = page(server);
  await tab.connect();
  server.lines = [line(1, "new 1")];
  await tab.connect();
  assert.deepEqual(tab.texts(), ["new 1"]);
  tab.stream(line(2, "new 2"));
  assert.deepEqual(tab.texts(), ["new 1", "new 2"]);
});

test("a failed history request keeps the lines until one succeeds", async () => {
  const server = viewer([line(1, "a"), line(2, "b")]);
  const tab = page(server);
  await tab.connect();
  const { fetch } = server;
  server.fetch = async () => ({ ok: false, status: 503 });
  await tab.connect();
  assert.deepEqual(tab.texts(), ["a", "b"]);
  server.fetch = fetch;
  server.lines = [line(1, "new 1")];
  await tab.connect();
  assert.deepEqual(tab.texts(), ["new 1"]);
});

test("lines that stream in during the history request follow it once", async () => {
  const server = viewer([line(1, "old 1"), line(2, "old 2")]);
  const tab = page(server);
  await tab.connect();
  let respond;
  server.fetch = () => new Promise(resolve => { respond = resolve; });
  const connected = tab.connect();
  tab.stream(line(1, "new 1"));
  tab.stream(line(2, "new 2"));
  respond({ ok: true, json: async () => ({ lines: [line(1, "new 1")] }) });
  await connected;
  assert.deepEqual(tab.texts(), ["new 1", "new 2"]);
});

test("log tabs filter history and incoming lines without losing updates", () => {
  let change;
  const logBody = {
    innerHTML: "",
    querySelector: () => null,
    insertAdjacentHTML(_, html) { this.innerHTML += html; },
  };
  const context = vm.createContext({
    logStrategyId: "s", logLines: [], LOG_LINE_LIMIT: 2000,
    els: {
      logTabs: { addEventListener(_, listener) { change = listener; } },
      logTitle: {}, logBody, logFollow: { checked: false },
    },
    updatePanelVisibility() {}, renderLogLine: row => row.text, escapeHtml: String,
  });
  vm.runInContext(source.slice(source.indexOf("let logFilter ="), source.indexOf("els.logFollow.addEventListener")), context);
  vm.runInContext(source.slice(source.indexOf("function applyStrategyLog("), source.indexOf("const LOG_SIDE_CLASS")), context);
  const select = value => change({ target: { value } });
  const stream = (...lines) => context.applyStrategyLog({ strategy_id: "s", lines });
  stream({ ...line(1, "order"), kind: "ack" }, { ...line(2, "fill"), kind: "fill" });
  assert.equal(logBody.innerHTML, "orderfill");
  select("problems");
  assert.match(logBody.innerHTML, /No problems yet/);
  stream({ ...line(3, "warning"), level: "warn" }, { ...line(4, "error"), level: "error" });
  assert.ok(logBody.innerHTML.endsWith("warningerror"));
  select("fills");
  assert.equal(logBody.innerHTML, "fill");
  stream({ ...line(5, "cancel"), kind: "cancel_ack" }, { ...line(6, "trade"), kind: "fill" });
  assert.equal(logBody.innerHTML, "filltrade");
  select("problems");
  assert.equal(logBody.innerHTML, "warningerror");
  select("updates");
  assert.equal(logBody.innerHTML, "orderfillwarningerrorcanceltrade");
});
