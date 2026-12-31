"use strict";

const watchColors = ["#79dec3", "#8fbdff", "#c0a7ff", "#ffc280", "#f090ae", "#8ce3fa", "#def394"];
const quoteFormat = new Intl.NumberFormat("en-US", { maximumSignificantDigits: 10 });
const formatPrice = n => Number.isFinite(n) ? quoteFormat.format(n) : "—";
const formatChange = n => (n > 0 ? "+" : "") + n.toFixed(3) + "%";
const timeLabel = t => new Date(t).toTimeString().slice(0, 8);
const watchKey = "monte.paper.watch.history";

function currentBook(book, now) {
  return book?.valid && book.mid > 0 && book.best_bid && book.best_ask && book.last_update_ns / 1e6 >= now - 30000;
}

// One sample per second, with the most recent price in the current second.
function samplePrice(points, time, mid, bid, ask) {
  const last = points.at(-1);
  if (last && last[0] > time) return;
  if (last && Math.floor(last[0] / 1000) === Math.floor(time / 1000)) points.pop();
  points.push([time, mid, bid, ask]);
  while (points[0][0] < time - 1800000) points.shift();
}

// Compare every line from the start of the overlapping time range. A late
// subscription must not make different starting times look comparable.
function priceWindow(series, now, windowMs, compare) {
  const start = now - windowMs;
  const lines = series.map(line => ({...line, data: line.points.filter(([t]) => t >= start && t <= now)}));
  const first = lines.filter(line => line.data.length).map(line => line.data[0][0]);
  if (compare && first.length) {
    const common = Math.max(...first);
    for (const line of lines) {
      const prices = line.data.filter(([t]) => t >= common);
      line.data = prices.map(([t,p]) => [t, (p / prices[0][1] - 1) * 100]);
    }
  }
  return lines;
}

function quoteLines(points) {
  // Old tabs may have cached midpoint-only samples. Never infer a spread.
  const quotes = points.filter(([, , bid, ask]) => Number.isFinite(bid) && Number.isFinite(ask));
  return [
    { name: "Bid", color: "#8fbdff", points: quotes.map(([t, , bid]) => [t, bid]) },
    { name: "Ask", color: "#ff969e", points: quotes.map(([t, , , ask]) => [t, ask]) },
  ];
}

// Keep the old price until the next sample. The cursor reads the same
// horizontal segment that the user sees, including just before a jump.
function traceSteps(ctx, data, x, y, hover) {
  let previous, reading;
  for (const [time, price] of data) {
    const px = x(time);
    if (!previous || time - previous.time > 3000) {
      ctx.moveTo(px, y(price));
    } else {
      ctx.lineTo(px, y(previous.price));
      if (previous.price !== price) ctx.lineTo(px, y(price));
      if (previous.px <= hover && hover < px) reading = previous.price;
    }
    if (hover === px) reading = price;
    previous = { time, price, px };
  }
  return reading;
}

function plotPrices(canvas, series, now, windowMs, compare) {
  const w = canvas.clientWidth, h = canvas.clientHeight;
  if (!w || !h) return;
  const scale = devicePixelRatio || 1;
  canvas.width = Math.round(w * scale);
  canvas.height = Math.round(h * scale);
  const ctx = canvas.getContext("2d");
  ctx.scale(scale, scale);
  ctx.font = "11px ui-monospace, monospace";
  const visible = priceWindow(series, now, windowMs, compare);
  const first = Math.min(...visible.map(line => line.data[0]?.[0] ?? now));
  windowMs = Math.min(windowMs, Math.max(10000, now - first));
  const start = now - windowMs;
  const format = compare ? formatChange : formatPrice;
  let min = Infinity, max = -Infinity;
  for (const { data } of visible) for (const [,price] of data) {
    min = Math.min(min, price);
    max = Math.max(max, price);
  }
  const tip = canvas.nextElementSibling;
  tip.hidden = true;
  if (!Number.isFinite(min)) {
    ctx.textAlign = "center";
    ctx.fillStyle = "#a3a3b3";
    ctx.fillText("Waiting for market data", w / 2, h / 2);
    return;
  }
  const pad = (max - min) * .12 || (compare ? .01 : max * .0001);
  min -= pad;
  max += pad;
  const right = Math.max(40, w - Math.max(ctx.measureText(format(max)).width, ctx.measureText(format(min)).width) - 16);
  const bottom = h - 22;
  const x = time => 3 + (time - start) / windowMs * (right - 3);
  const y = price => 8 + (max - price) / (max - min) * (bottom - 8);
  ctx.textBaseline = "middle";
  ctx.fillStyle = "#a3a3b3";
  ctx.strokeStyle = "#30313c";
  for (let i = 0; i <= 4; ++i) {
    const level = min + (max - min) * i / 4;
    ctx.beginPath();
    ctx.moveTo(3, y(level)); ctx.lineTo(right, y(level)); ctx.stroke();
    ctx.fillText(format(level), right + 9, y(level));
  }
  const ticks = Math.max(1, Math.floor(right / 115));
  for (let i = 0; i <= ticks; ++i) {
    const time = start + windowMs * i / ticks;
    ctx.textAlign = i === 0 ? "left" : i === ticks ? "right" : "center";
    ctx.fillText(timeLabel(time), x(time), h - 7);
  }
  const hover = canvas.hoverX;
  const reading = [];
  if (hover >= 3 && hover <= right) {
    ctx.strokeStyle = "#777983";
    ctx.beginPath(); ctx.moveTo(hover, 5); ctx.lineTo(hover, bottom); ctx.stroke();
  }
  for (const { name, color, data, button, label } of visible) {
    if (button && label === "Live") {
      button.textContent = name + "  " + (data.length ? formatChange(data.at(-1)[1]) : "Waiting") + "  ×";
    }
    if (!data.length) continue;
    ctx.beginPath();
    const value = traceSteps(ctx, data, x, y, hover);
    ctx.strokeStyle = color; ctx.lineWidth = 1.6; ctx.stroke();
    const [t,p] = data.at(-1);
    ctx.fillStyle = color;
    ctx.beginPath(); ctx.arc(x(t), y(p), 3, 0, Math.PI * 2); ctx.fill();
    if (value !== undefined) {
      reading.push(name + "  " + format(value));
      ctx.beginPath(); ctx.arc(hover, y(value), 3, 0, Math.PI * 2); ctx.fill();
    }
  }
  if (reading.length) {
    tip.textContent = [timeLabel(start + (hover - 3) / (right - 3) * windowMs), ...reading].join("\n");
    tip.hidden = false;
    tip.style.left = Math.max(0, Math.min(hover + 10, w - tip.offsetWidth)) + "px";
  }
}

class Watch {
  constructor(url, defaultMarkets) {
    this.defaultMarkets = defaultMarkets;
    this.url = url;
    this.grid = $("watch-grid");
    this.history = new Map();
    this.books = new Map();
    this.cards = new Map();
    this.status = {};
    try {
      const cached = JSON.parse(sessionStorage.getItem(watchKey) || "[]");
      this.history = new Map(cached.filter(([,points]) => points.at(-1)?.[0] > Date.now() - 1800000));
    } catch { /* A browser may disable storage. */ }
    $("watch-tab").onclick = () => this.mode(true);
    $("strategy-tab").onclick = () => this.mode(false);
    let watching = true;
    try { watching = localStorage.getItem("monte.paper.mode") !== "strategies"; } catch {}
    this.mode(watching);
    $("watch-list").onchange = event => this.edit(data => { data.active = event.target.value; });
    $("watch-new").onclick = () => this.nameList(false);
    $("watch-rename").onclick = () => this.nameList(true);
    $("list-cancel").onclick = () => $("list-dialog").close();
    $("watch-delete").onclick = () => {
      if (confirm("Delete watchlist “" + this.data.active + "”?")) this.edit(data => {
        delete data.lists[data.active];
        data.active = Object.keys(data.lists)[0];
      });
    };
    $("watch-add").onclick = () => this.picker();
    $("watch-refresh").onclick = () => $("refresh-markets").click();
    $("watch-minutes").onchange = event => this.edit((_, list) => { list.minutes = Number(event.target.value); });
    for (const button of document.querySelectorAll("[data-layout]")) {
      button.onclick = () => this.edit((_, list) => { list.layout = button.dataset.layout; });
    }
    window.addEventListener("keydown", event => {
      if (this.visible && (event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k" &&
          !document.querySelector("dialog[open]")) {
        event.preventDefault();
        $("watch-add").click();
      }
    });
    window.addEventListener("pagehide", () => {
      const recent = [...this.history].filter(([,points]) => points.at(-1)?.[0] > Date.now() - 1800000);
      try { sessionStorage.setItem(watchKey, JSON.stringify(recent)); } catch {}
    });
    setInterval(() => this.paint(), 400);
  }

  get visible() { return document.body.classList.contains("watching"); }
  get list() { return this.data.lists[this.data.active]; }

  mode(watching) {
    document.body.classList.toggle("watching", watching);
    $("watch-tab").setAttribute("aria-pressed", watching);
    $("strategy-tab").setAttribute("aria-pressed", !watching);
    // The shared search popover must be inside the modal when editing.
    (watching ? document.body : $("pane")).append($("picker"));
    try { localStorage.setItem("monte.paper.mode", watching ? "watch" : "strategies"); } catch {}
    if (watching) this.paint();
    else showMarkets(status.viewer_markets ?? this.defaultMarkets);
  }

  message(text = "") {
    $("watch-message").hidden = !text;
    $("watch-message").textContent = text;
  }

  async load() {
    try {
      const data = await api("/api/watchlists");
      if (this.data && this.data.revision > data.revision) return;
      this.data = data;
      this.render();
    } catch (error) { this.message(error.message); }
  }

  sync(state) {
    this.status = state;
    if (!this.saving && state.watch_revision > (this.data?.revision ?? -1)) this.load();
  }

  async edit(change) {
    if (this.saving || !this.data) return;
    this.message();
    const next = structuredClone(this.data);
    change(next, next.lists[next.active]);
    this.saving = true;
    $("watch").inert = true;
    try {
      await api("/api/watchlists", JSON.stringify(next));
      next.revision++;
      this.data = next;
      this.render();
    } catch (error) {
      await this.load();
      this.message(error.message);
    } finally {
      this.saving = false;
      $("watch").inert = false;
    }
  }

  nameList(rename) {
    $("watch-title").textContent = rename ? "Rename watchlist" : "New watchlist";
    $("list-submit").textContent = rename ? "Rename" : "Create";
    const input = $("list-name");
    input.value = rename ? this.data.active : "";
    input.oninput = () => input.setCustomValidity("");
    input.oninput();
    $("list-form").onsubmit = event => {
      event.preventDefault();
      const name = input.value.trim();
      if (!name || Object.keys(this.data.lists).some(key => key.toLowerCase() === name.toLowerCase() &&
          (!rename || key !== this.data.active))) {
        input.setCustomValidity("Enter a unique watchlist name.");
        input.reportValidity();
        return;
      }
      $("list-dialog").close();
      this.edit((data, current) => {
        if (rename) delete data.lists[data.active];
        data.lists = {...data.lists, [name]: rename ? current : { markets: [], minutes: 5, layout: "charts" }};
        data.active = name;
      });
    };
    $("list-dialog").showModal();
    input.select();
  }

  picker() {
    const selected = new Set(this.list.markets);
    const options = graph.markets.filter(name => !selected.has(name)).map(label => ({
      label, detail: graph.marketStatus(label, true)
    }));
    const add = name => this.edit((_, list) => {
      if (!list.markets.includes(name)) list.markets.push(name);
    });
    openPicker($("watch-add"), options, item => add(item.label), this.grid, query => registerFeed(query, add));
  }

  connect() {
    const key = [...this.list.markets].sort().join(",");
    if (this.selection === key) return;
    for (const [id, points] of this.history) {
      if (points.at(-1)?.[0] < Date.now() - 1800000) this.history.delete(id);
    }
    this.selection = key;
    this.events?.close();
    this.events = null;
    this.connected = false;
    this.books.clear();
    if (!key) return;
    const source = this.events = new EventSource(this.url + "/events?instruments=" + encodeURIComponent(key));
    const selected = new Set(this.list.markets);
    const snapshot = event => {
      if (source !== this.events) return;
      const data = JSON.parse(event.data);
      this.books = new Map(data.books.filter(b => selected.has(b.instrument)).map(b => [b.instrument,b]));
      this.connected = true;
    };
    for (const type of ["snapshot","books","status","strategies"]) source.addEventListener(type, snapshot);
    source.onerror = () => { if (source === this.events) this.connected = false; };
  }

  render() {
    const { markets, layout, minutes } = this.list;
    const names = Object.keys(this.data.lists);
    $("watch-list").replaceChildren(...names.map(name => new Option(name,name)));
    $("watch-list").value = this.data.active;
    $("watch-delete").disabled = names.length < 2;
    $("watch-minutes").value = minutes;
    $("watch-minutes").hidden = layout === "books";
    for (const button of document.querySelectorAll("[data-layout]")) {
      button.setAttribute("aria-pressed", button.dataset.layout === layout);
    }
    this.connect();
    this.grid.replaceChildren();
    this.grid.className = layout;
    this.grid.style.setProperty("--columns", markets.length <= 1 ? 1 : markets.length <= 4 ? 2 : 3);
    this.cards.clear();
    if (!markets.length) {
      const empty = element("div", "watch-empty");
      empty.append(element("h2", "", "Add a market to start watching"), element("p", "", "Search by venue or symbol. No strategy is required."));
      const add = element("button", "primary", "+ Add market");
      add.onclick = () => $("watch-add").click();
      empty.append(add);
      this.grid.append(empty);
    } else if (layout === "compare") {
      const panel = element("section", "watch-card");
      panel.append(element("h2", "", "Midpoint change · % since first shared sample"));
      const key = element("div", "compare-key");
      markets.forEach((id, i) => {
        const button = this.removeButton(id);
        button.style.color = watchColors[i % watchColors.length];
        key.append(button);
        this.cards.set(id, { button });
      });
      this.comparison = this.plot(panel);
      panel.append(key);
      this.grid.append(panel);
    } else {
      for (const id of markets) this.card(id);
    }
    this.paint();
  }

  removeButton(id) {
    const button = element("button", "", "×");
    button.title = "Remove " + id + " from watchlist";
    button.setAttribute("aria-label", button.title);
    button.onclick = () => this.edit((_, list) => { list.markets = list.markets.filter(name => name !== id); });
    return button;
  }

  plot(panel) {
    const wrap = element("div", "watch-plot");
    const canvas = element("canvas", "");
    canvas.onpointermove = e => { canvas.hoverX = e.offsetX; this.paint(); };
    canvas.onpointerleave = () => { canvas.hoverX = null; this.paint(); };
    wrap.append(canvas, element("output", ""));
    panel.append(wrap);
    return canvas;
  }

  card(id) {
    const panel = element("section", "watch-card");
    const head = element("div", "watch-name");
    head.draggable = true;
    head.title = "Drag to reorder or use Alt + arrow keys";
    head.tabIndex = 0;
    head.onkeydown = e => {
      if (!e.altKey || !["ArrowLeft","ArrowRight","ArrowUp","ArrowDown"].includes(e.key)) return;
      e.preventDefault();
      const i = this.list.markets.indexOf(id);
      const j = i + (["ArrowLeft","ArrowUp"].includes(e.key) ? -1 : 1);
      if (j >= 0 && j < this.cards.size) {
        this.edit((_, list) => list.markets.splice(j, 0, list.markets.splice(i,1)[0]))
          .then(() => this.cards.get(id)?.head.focus());
      }
    };
    head.ondragstart = e => e.dataTransfer.setData("text/plain", id);
    panel.ondragover = e => { e.preventDefault(); panel.classList.add("drop"); };
    panel.ondragleave = () => panel.classList.remove("drop");
    panel.ondrop = e => {
      e.preventDefault();
      panel.classList.remove("drop");
      const from = e.dataTransfer.getData("text/plain");
      if (from === id || !this.cards.has(from)) return;
      this.edit((_, list) => {
        const target = list.markets.indexOf(id);
        list.markets.splice(list.markets.indexOf(from), 1);
        list.markets.splice(target, 0, from);
      });
    };
    const badge = element("small", "");
    head.append(element("i", "", "⠿"), element("strong", "", id), badge, this.removeButton(id));
    const quote = element("div", "quote");
    const price = element("b", ""), change = element("span", ""), spread = element("small", "");
    quote.append(price, change, spread);
    panel.append(head, quote);
    const depth = element("div", "watch-depth");
    let canvas;
    if (this.list.layout === "books") panel.append(depth);
    else {
      canvas = this.plot(panel);
      canvas.setAttribute("aria-label", "Best bid and ask prices for " + id);
    }
    const legend = element("div", "legend");
    const bid = element("span", "bid"), ask = element("span", "ask");
    legend.append(bid, ask);
    panel.append(legend);
    this.grid.append(panel);
    this.cards.set(id, { head, badge, price, change, spread, bid, ask, canvas, depth });
  }

  paint() {
    if (!this.data) return;
    const now = Date.now(), windowMs = this.list.minutes * 60000;
    const series = [];
    let live = 0;
    for (const [id, card] of this.cards) {
      const book = this.books.get(id);
      const valid = this.connected && currentBook(book, now);
      const points = this.history.get(id) ?? [];
      if (valid) {
        live++;
        samplePrice(points, now, book.mid, book.best_bid.price, book.best_ask.price);
        this.history.set(id, points);
      }
      if (!this.visible || document.hidden) continue;
      const state = this.status.feed_status?.[id];
      const label = valid ? "Live" : state === "Region blocked" || state === "Unavailable" || state?.startsWith("Needs ") ? state :
        !this.connected ? "Connecting…" : book ? "Stale" : state ? "Waiting for prices" : "Unavailable";
      const color = watchColors[series.length % watchColors.length];
      const line = { name: id, points, color, button: card.button, label };
      series.push(line);
      const initial = points.find(([t]) => t >= now - windowMs);
      const change = valid && initial ? (book.mid / initial[1] - 1) * 100 : null;
      if (card.button) {
        if (!valid) card.button.textContent = id + "  " + label + "  ×";
        continue;
      }
      card.badge.textContent = label;
      card.badge.className = valid ? "good" : "bad";
      card.price.textContent = valid ? formatPrice(book.mid) : "—";
      card.change.textContent = change === null ? "" : formatChange(change);
      card.change.className = change < 0 ? "bad" : "good";
      card.spread.textContent = valid ? book.spread_bps.toFixed(2) + " bps spread" : "";
      card.bid.textContent = "Bid  " + (valid ? formatPrice(book.best_bid.price) : "—");
      card.ask.textContent = "Ask  " + (valid ? formatPrice(book.best_ask.price) : "—");
      if (card.canvas) plotPrices(card.canvas, quoteLines(points), now, windowMs, false);
      else this.depth(card.depth, valid ? book : null);
    }
    if (this.visible && series.length && this.list.layout === "compare") {
      plotPrices(this.comparison, series, now, windowMs, true);
    }
    const running = ["running","starting"].includes(this.status.state);
    $("watch-status").textContent = live + " / " + this.cards.size + " markets live" + (running ? " · Paper strategy running" : "");
  }

  depth(container, book) {
    if (!book) return container.replaceChildren(element("p", "", "Waiting for a current order book"));
    const asks = book.asks.slice(0,7).reverse(), bids = book.bids.slice(0,7);
    const largest = Math.max(...asks.concat(bids).map(item => item.quantity));
    const level = side => item => {
      const row = element("div", "book-level " + side);
      const tint = side === "ask" ? "#ff969e20" : "#8fbdff20";
      row.style.background = "linear-gradient(to left, " + tint + " " + item.quantity / largest * 100 + "%, transparent 0)";
      row.append(element("span", "", formatPrice(item.price)), element("span", "", formatPrice(item.quantity)));
      return row;
    };
    const labels = element("div", "legend");
    labels.append(element("span", "", "Price"), element("span", "", "Quantity"));
    container.replaceChildren(...asks.map(level("ask")), labels, ...bids.map(level("bid")));
  }
}
