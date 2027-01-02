const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

// Runs functions of a page's inline script against stand-in elements.
function runPage(page, names, globals) {
  const html = fs.readFileSync(path.join(__dirname, "..", page), "utf8");
  const source = names.map((name) => {
    const start = html.search(new RegExp(`^    (async )?function ${name}\\(`, "m"));
    assert.notEqual(start, -1, `${page} has no ${name}`);
    return html.slice(start, html.indexOf("\n    }\n", start) + 6);
  }).join("\n");
  const element = () => ({ style: {}, textContent: "", innerHTML: "", value: "", replaceChildren() {} });
  const els = new Proxy({}, { get: (all, name) => all[name] ??= element() });
  const context = vm.createContext({
    els, URL, URLSearchParams, AbortController,
    window: { location: { href: "http://localhost/", search: "" }, history: { replaceState() {} } },
    ...globals,
  });
  vm.runInContext(source, context);
  return context;
}

const response = (ok, payload) => ({ ok, status: ok ? 200 : 500, json: async () => payload });

function availabilityPage(fetch) {
  const shown = [];
  const page = runPage("coverage.html", ["loadCoverage", "applyFilters", "coverageFilterKey", "setLoading"], {
    fetch, shown, rangeNotice: "", coverageData: null, coverageRequest: 0, coverageAbort: undefined,
    requestedFilterKey: undefined, filterState: { exchange: null, family: null },
    selectedRequestWindow: () => ({ start: "2026-12-27T00:00:00Z", end: "2026-12-28T00:00:00Z" }),
    showColo() {}, renderFilters() {}, writeFilters() {}, updateExpandButton() {},
    render: (payload) => shown.push(payload.exchanges),
  });
  return { page, shown };
}

test("availability keeps an error status after a failed load", async () => {
  const { page } = availabilityPage(async () => response(false, { error: "coverage request failed" }));
  await page.loadCoverage();
  assert.equal(page.els.status.textContent, "error");
  assert.equal(page.els.warnings.textContent, "coverage request failed");
});

test("availability loads again when a filter is undone before its load ends", async () => {
  const pending = [];
  const { page, shown } = availabilityPage((url) => new Promise((resolve) => {
    const exchanges = new URL(url, "http://localhost").searchParams.getAll("exchange");
    pending.push(() => resolve(response(true, { colo: "", exchanges })));
  }));
  const settle = async () => { for (const answer of pending.splice(0)) answer(); await new Promise(setImmediate); };
  page.loadCoverage();
  await settle();
  page.filterState.exchange = new Set(["BINANCE"]);
  page.applyFilters();
  page.filterState.exchange = null;
  page.applyFilters();
  await settle();
  assert.deepEqual(shown.at(-1).length, 0);
});

test("stats keeps an error status after a failed load", async () => {
  const page = runPage("stats.html", ["loadStats", "setLoading"], {
    fetch: async () => response(false, { error: "hourly stats request failed" }),
    requestId: 0, datesLoading: false, hourlyRows: [], requestedSelection: () => ({}),
    statsQueryString: () => "", paintDateSquares() {}, updateTableRows() {}, render() {},
  });
  await page.loadStats();
  assert.equal(page.els.status.textContent, "error");
  assert.equal(page.datesLoading, false);
});
