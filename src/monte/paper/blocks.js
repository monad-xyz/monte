"use strict";

// Keep ordinary Monte references in the draft. Editing one slot rebinds the
// reference instead of changing a Constant that another block may also use.
function isConstant(signal) {
  return signal?.type === "Constant" && Number.isFinite(signal.value);
}

function constantId(strategy, value) {
  if (!Number.isFinite(value)) throw Error("Enter a finite number.");
  const signals = strategy.signals ??= [];
  const existing = signals.find(item => isConstant(item) && item.value === value);
  if (existing) return existing.id;
  const base = "Constant:" + String(value).replaceAll("-", "neg_").replace(".", "_").replace("+", "");
  let id = base;
  for (let i = 2; signals.some(item => item.id === id); i++) id = base + "_" + i;
  signals.push({ type: "Constant", id, value });
  return id;
}

// Keep the first definition of each value, including its original name. Only
// prune a newly disconnected Constant, preserving unrelated imported entries.
function compactConstants(strategy, disconnected) {
  const canonical = new Map(), aliases = new Map();
  for (const signal of strategy.signals ?? []) {
    if (!isConstant(signal)) continue;
    if (canonical.has(signal.value)) aliases.set(signal.id, canonical.get(signal.value));
    else canonical.set(signal.value, signal.id);
  }
  if (!aliases.size && !disconnected) return false;
  let referenced = false;
  function visit(object) {
    for (const [key, value] of Object.entries(object)) {
      if (key === "id" || key === "type") continue;
      if (value && typeof value === "object") visit(value);
      else if (typeof value === "string") {
        if (aliases.has(value)) object[key] = aliases.get(value);
        if (object[key] === disconnected) referenced = true;
      }
    }
  }
  visit(strategy);
  const before = strategy.signals.length;
  strategy.signals = strategy.signals.filter(signal => !aliases.has(signal.id)
    && (referenced || signal.id !== disconnected || !isConstant(signal)));
  return before !== strategy.signals.length;
}

function renameBlock(strategy, object, name) {
  if (!/^[A-Za-z0-9_-]+$/.test(name)) throw Error("Use letters, numbers, underscores or hyphens.");
  const before = object.id;
  const prefix = before == null ? object.type + ":" : before.slice(0, before.indexOf(":") + 1);
  const after = prefix + name;
  if (before === after) return null;
  if ([...strategy.actors, ...(strategy.signals ?? [])].some(item => item.id === after)) {
    throw Error("That ID already exists. Choose another name.");
  }
  function replaceReferences(container) {
    for (const [key, value] of Object.entries(container)) {
      if (key === "id" || key === "type") continue;
      if (value && typeof value === "object") replaceReferences(value);
      else if (value === before) container[key] = after;
    }
  }
  if (before) replaceReferences(strategy);
  object.id = after;
  return { label: "Rename " + object.type, before: before ?? object.type, after };
}

function setReference(strategy, object, key, id) {
  const previous = object[key];
  object[key] = id;
  if (previous !== id) compactConstants(strategy, previous);
}

// Read the actual parameter values, including nested lists and maps. A reference
// is the full Signal ID, never a substring of a formula or a display name.
function signalGraph(strategy) {
  const { actors, signals = [] } = strategy ?? {};
  if (!Array.isArray(actors) || !Array.isArray(signals)) throw Error("Expected arrays of actors and signals.");
  const nodes = new Map();
  for (const signal of signals) {
    if (!signal || typeof signal.id !== "string" || !signal.id || nodes.has(signal.id)) {
      throw Error("Give each Signal a unique ID in JSON.");
    }
    nodes.set(signal.id, { signal, inputs: new Set(), depth: 1 });
  }
  const collect = (value, inputs) => {
    if (nodes.has(value)) inputs.add(value);
    else if (value && typeof value === "object") Object.values(value).forEach(item => collect(item, inputs));
  };
  for (const { signal, inputs } of nodes.values()) {
    const { id, type, ...params } = signal;
    collect(params, inputs);
  }
  // Shared inputs go to the right of their deepest consumer.
  const seen = new Set(), visiting = new Set(), order = [];
  function visit(id) {
    if (visiting.has(id)) throw Error("Circular Signal dependency at " + id + ". Correct it in JSON.");
    if (seen.has(id)) return;
    visiting.add(id);
    nodes.get(id).inputs.forEach(visit);
    visiting.delete(id);
    seen.add(id);
    order.push(id);
  }
  nodes.forEach((_, id) => visit(id));
  for (const id of order.reverse()) {
    const node = nodes.get(id);
    for (const key of node.inputs) nodes.get(key).depth = Math.max(nodes.get(key).depth, node.depth + 1);
  }
  function dependsOn(id, target, checked = new Set()) {
    if (id === target) return true;
    if (checked.has(id)) return false;
    checked.add(id);
    for (const key of nodes.get(id).inputs) if (dependsOn(key, target, checked)) return true;
    return false;
  }
  return { nodes, dependsOn };
}

function element(tag, className, text) {
  const el = document.createElement(tag);
  el.className = className;
  if (text !== undefined) el.textContent = text;
  return el;
}

const shortId = id => id.slice(id.indexOf(":") + 1);
const fieldName = key => key.replaceAll("_", " ");

function requiredFeeds(strategy) {
  const required = new Set();
  function visit(value) {
    if (!value || typeof value !== "object") return;
    if (typeof value.instrument === "string") required.add(value.instrument);
    Object.values(value).forEach(visit);
  }
  visit(strategy.actors);
  visit(strategy.signals);
  return required;
}

function addReferencedFeeds(strategy, markets) {
  const existing = new Set(strategy.feeds?.map(feed => feed.instrument));
  const added = [...requiredFeeds(strategy)].filter(id => markets.includes(id) && !existing.has(id));
  for (const instrument of added.sort()) (strategy.feeds ??= []).push({ instrument });
  return added;
}

function strategyMarkets(trading) {
  // Match the base asset, so MONAD and MONTRA stay in alphabetical order.
  const mon = /\.MON(?:USD[CT]?|EUR|GBP|AUD|CAD|JPY|TRY|KRW|BTC|ETH|BNB|BRL|FDUSD)P?$/;
  return [...trading].sort(([a], [b]) => Number(mon.test(b)) - Number(mon.test(a)) || a.localeCompare(b));
}

function singleMarketStrategy(starter, instrument, quantity) {
  const strategy = JSON.parse(starter);
  const valuation = "Microprice:price";
  strategy.actors = [{ ...strategy.actors[0], instrument, quantity, valuation }];
  strategy.signals = [{ id: valuation, type: "Microprice", instrument, exclude_own_orders: true }];
  strategy.feeds = [{ instrument }];
  delete strategy.pnl_mark_signal; // Use Monte's default Microprice on the traded book.
  return strategy;
}

// Only display an engine value if the draft still defines the same computation.
// Editing one branch should leave readings on unrelated branches visible.
function signalReadings(nodes, draft, running, telemetry) {
  const readings = new Map();
  const definitions = new Map((running?.signals ?? []).map(signal => [signal.id, signal]));
  const feeds = new Map((telemetry?.feeds ?? []).map(feed => [feed.instrument, feed]));
  const values = telemetry?.values;
  const same = (left, right) => JSON.stringify(left) === JSON.stringify(right);
  const feedConfig = strategy => new Map((strategy?.feeds ?? []).map(feed =>
    [feed.instrument, [feed, strategy.feed_settings?.[feed.instrument]]]));
  const draftFeeds = feedConfig(draft), liveFeeds = feedConfig(running);
  function read(id) {
    if (readings.has(id)) return readings.get(id);
    const { signal, inputs } = nodes.get(id);
    const result = (state, text, detail = text) => {
      const reading = { state, text, detail };
      readings.set(id, reading);
      return reading;
    };
    if (!telemetry?.run) return result("idle", "Not running");
    const dependencies = [...inputs].map(input => [input, read(input)]);
    if (!same(draftFeeds.get(signal.instrument), liveFeeds.get(signal.instrument)) ||
        !same(signal, definitions.get(id)) ||
        dependencies.some(([, reading]) => reading.state === "draft")) {
      return result("draft", "Draft", "This signal or one of its inputs differs from the running strategy.");
    }
    if (!values) return result("idle", values === null ? "Values unavailable" : "Waiting for status");
    if (!Object.hasOwn(values, id)) return result("idle", "No reading");
    const value = values[id];
    if (value !== null) {
      const text = typeof value === "number" ? String(Number(value.toPrecision(9))) : String(value);
      return result("live", text, String(value));
    }
    const feed = feeds.get(signal.instrument);
    if (feed && !feed.valid) {
      const reason = feed.stale ? "Stale feed" : feed.crossed ? "Crossed book" :
        feed.gapped ? "Missing updates" : "Waiting for feed";
      return result("invalid", reason, reason + " · " + feed.instrument);
    }
    const invalid = dependencies.filter(([, reading]) => reading.state === "invalid").map(([input]) => input);
    if (invalid.length) return result("invalid", "Check " + shortId(invalid[0]), "Invalid inputs: " + invalid.join(", "));
    if (["PriceForSize", "PriceForNotional"].includes(signal.type)) {
      return result("invalid", "Check book depth", "Check the displayed size on the required sides within the depth limit.");
    }
    if (signal.type === "EMA") {
      return result("invalid", "Check clock", "The average needs a valid input and length on a nonzero clock tick.");
    }
    if (signal.type === "TimeLag") {
      return result("invalid", "Check history", "The input must have a valid sample at least " + signal.lag_seconds + " seconds ago.");
    }
    if (signal.type === "RollingRank") {
      return result("invalid", "Check sample count", "The first output needs " + (signal.min_periods ?? signal.window) + " clocked samples.");
    }
    return result("invalid", "No valid output", "The engine has no valid value yet. Check the parameters and input data.");
  }
  for (const id of nodes.keys()) read(id);
  return readings;
}

class StrategyGraph {
  constructor(get, update) {
    this.get = get;
    this.update = update;
    this.canvas = get("canvas");
    this.viewport = get("viewport");
    this.zoom = 1;
    get("fit").onclick = () => this.fit();
    get("scale").onclick = () => this.resize(1);
    get("smaller").onclick = () => this.resize(this.zoom / 1.2);
    get("larger").onclick = () => this.resize(this.zoom * 1.2);
    get("jump").onclick = () => openPicker(get("jump"), this.blocks, item => this.focusBlock(item.block), this.viewport);
    this.markets = [];
    get("add-feed").onclick = () => {
      const options = this.feedChoices().filter(item => !this.feedRows.has(item.label));
      openPicker(get("add-feed"), options, item => this.addFeed(item.label), this.viewport, this.registerFeed);
    };
    get("add-signal").onclick = () => this.pickSignalType(get("add-signal"));
    get("cancel-signal").onclick = () => get("signal-dialog").close();
    get("pane").addEventListener("close", () => { get("parameter-tip").hidden = true; });
    this.viewport.addEventListener("scroll", () => { get("parameter-tip").hidden = true; });
    const view = this.viewport;
    view.onpointerdown = event => {
      if (event.button || event.pointerType === "touch" || event.target.closest(".block")) return;
      view.setPointerCapture(event.pointerId);
      view.classList.add("dragging");
    };
    view.onpointermove = event => {
      if (view.hasPointerCapture(event.pointerId) && view.classList.contains("dragging")) {
        view.scrollBy(-event.movementX, -event.movementY);
      }
    };
    view.onlostpointercapture = () => view.classList.remove("dragging");
    this.canvas.addEventListener("toggle", () => this.layout(), true);
    new ResizeObserver(() => this.layout()).observe(this.canvas);
  }

  pickSignalType(trigger, owner, connect) {
    const options = Object.entries(this.catalog.signals)
      .filter(([type]) => !["Constant", "CandleField", "BlockchainAttr", "ExternalScalar"].includes(type))
      .map(([label, schema]) => ({ label, detail: schema.summary, schema }));
    openPicker(trigger, options, item => this.askSignal(item, owner, connect), this.viewport);
  }

  pickInput(trigger, choices, owner, connect) {
    openPicker(trigger, choices, item => {
      if (item.add) this.pickSignalType(trigger, owner, connect);
      else connect(item);
    }, this.viewport);
  }

  askSignal({ label: type, detail, schema }, owner, connect) {
    const base = type.replace(/([a-z])([A-Z])/g, "$1_$2").toLowerCase();
    let name = base;
    for (let n = 2; this.nodes.has(type + ":" + name); n++) name = base + "_" + n;
    this.askBlockName("Add " + type, detail, name, "Signal", "Add Signal", value => {
      const eligible = id => !owner || !this.dependsOn(id, owner);
      const signal = newSignal(type, value, schema, this.strategy, eligible);
      (this.strategy.signals ??= []).push(signal);
      if (connect) connect(signal);
      else this.rebuild({ label: "Signal", before: "None", after: signal.id });
      return this.nodes.get(signal.id).card;
    });
  }

  askBlockName(title, detail, name, kind, action, apply) {
    const get = this.get;
    get("signal-title").textContent = title;
    get("signal-summary").textContent = detail;
    get("signal-error").textContent = "";
    get("block-name-label").textContent = kind + " name";
    get("block-submit").textContent = action;
    get("signal-name").value = name;
    get("signal-dialog").showModal();
    get("signal-name").select();
    get("signal-form").onsubmit = event => {
      event.preventDefault();
      try {
        const card = apply(get("signal-name").value.trim());
        get("signal-dialog").close();
        if (card) this.focusBlock(card);
      } catch (error) {
        get("signal-error").textContent = error.message;
      }
    };
  }

  focusBlock(block) {
    this.resize(Math.max(1, this.zoom));
    block.scrollIntoView({ block: "center", inline: "center" });
    block.focus({ preventScroll: true });
  }

  docsLink(type, kind) {
    const path = this.catalog.docs?.[type];
    const link = element("a", "docs-link");
    link.href = "https://www.monte.trade" + (typeof path === "string" ? path :
      kind === "actor" ? "/concepts/actors/" : "/signals/");
    link.target = "_blank";
    link.rel = "noopener noreferrer";
    link.title = "Open " + type + " documentation in a new tab";
    link.setAttribute("aria-label", link.title);
    link.innerHTML = `<svg aria-hidden="true" width="12" height="12" viewBox="0 0 24 24" fill="none"
      stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
      <path d="M10 5H5a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-5M14 3h7v7M21 3 10 14"/>
    </svg>`;
    return link;
  }

  render(strategy, keepPosition = false) {
    // Validate IDs before any normalization, so malformed JSON stays editable.
    let graph = signalGraph(strategy);
    this.hasAliases = compactConstants(strategy);
    if (this.hasAliases) graph = signalGraph(strategy);
    const { nodes, dependsOn } = graph;
    this.nodes = nodes;
    const names = new Set();
    this.ambiguous = new Set();
    for (const [id, node] of nodes) {
      if (isConstant(node.signal)) continue;
      if (names.has(shortId(id))) this.ambiguous.add(shortId(id));
      names.add(shortId(id));
    }
    this.dependsOn = dependsOn;
    this.strategy = strategy;
    this.links = [];
    this.blocks = [];
    this.canvas.replaceChildren();
    const columns = [];
    const column = index => {
      while (columns.length <= index) {
        const col = element("div", "block-column");
        columns.push(col);
        this.canvas.append(col);
      }
      return columns[index];
    };
    this.get("parameter-tip").hidden = true;
    const block = (kind, type, title, object) => {
      const label = kind === "actor" ? "ACTOR · " + type : kind === "strategy" ? "STRATEGY" : type;
      const box = element("section", "block " + kind);
      box.tabIndex = -1;
      box.setAttribute("aria-label", label + " " + title);
      const head = element("div", "block-head");
      head.append(this.docsLink(type, kind), element("small", "", label), element("strong", "", title));
      if (object || this.renameStrategy) {
        const rename = element("button", "rename-block", "Rename");
        rename.setAttribute("aria-label", "Rename " + kind + " " + title);
        rename.onclick = () => {
          if (!object) return this.renameStrategy();
          const label = kind === "actor" ? "Actor" : "Signal";
          this.askBlockName("Rename " + type, "All references in this strategy will update.", title,
            label, "Rename", name => {
              const change = renameBlock(this.strategy, object, name);
              if (!change) return;
              this.rebuild(change);
              return this.blocks.find(item => item.object === object)?.block;
            });
        };
        head.append(rename);
      }
      box.append(head);
      this.blocks.push({ label: title, detail: label, block: box, object });
      return box;
    };
    const root = block("strategy", "Strategy", this.get("editing-name").textContent);
    column(0).append(root);
    this.feedRows = new Map();
    root.append(this.feedList(strategy));
    for (const actor of strategy.actors) {
      if (!actor || typeof actor !== "object") throw Error("Expected an actor object in JSON.");
      const card = block("actor", actor.type, shortId(String(actor.id ?? actor.type)), actor);
      card.append(this.fields(actor, null, ["id", "type"]));
      root.append(card);
    }
    root.append(this.fields(strategy, null, ["actors", "signals", "feeds"]));
    const used = new Set(this.links.map(link => link.target));
    for (const node of nodes.values()) node.inputs.forEach(id => used.add(id));
    for (const [id, node] of nodes) {
      if (isConstant(node.signal)) continue;
      const card = block("signal", node.signal.type || "Signal", shortId(id), node.signal);
      if (!used.has(id)) {
        const badge = element("small", "unlinked", "Unused");
        badge.title = "Choose this Signal in another block to connect it.";
        card.firstElementChild.prepend(badge);
      }
      node.card = card;
      node.reading = element("div", "reading");
      node.reading.append(element("span", ""), element("strong", ""));
      card.append(node.reading);
      card.append(this.fields(node.signal, id, ["id", "type"]));
      column(node.depth).append(card);
    }
    const count = (n, label) => n + " " + label + (n === 1 ? "" : "s");
    this.get("counts").textContent = count(strategy.actors.length, "actor") + " · " + count(this.blocks.length - strategy.actors.length - 1, "signal");
    this.updateReadings();
    this.layout();
    if (!keepPosition) this.fit(.65);
  }

  updateReadings() {
    if (!this.nodes) return;
    const readings = signalReadings(this.nodes, this.strategy, this.running, this.telemetry);
    for (const [id, { state, text, detail }] of readings) {
      const { reading, card } = this.nodes.get(id);
      if (!reading) continue; // Constants appear directly in the input slot.
      card.classList.toggle("invalid-signal", state === "invalid");
      reading.dataset.state = state;
      reading.firstElementChild.textContent = state === "live" ? "● Live" : state === "invalid" ? "Invalid" : "Value";
      reading.lastElementChild.textContent = text;
      reading.title = detail;
    }
  }

  addFeed(instrument) {
    if (!this.feedRows.has(instrument)) {
      (this.strategy.feeds ??= []).push({ instrument });
      this.rebuild({ label: "Feed", before: "None", after: instrument });
    }
    this.feedRows.get(instrument).scrollIntoView({ block: "nearest", inline: "nearest" });
  }

  feedList(strategy) {
    const feeds = strategy.feeds ?? [];
    const required = requiredFeeds(strategy);
    const list = element("div", "slots feed-list");
    list.append(parameterLabel("Feeds", "feeds", this.catalog.strategy.feeds));
    feeds.forEach((feed, index) => {
      const id = feed.instrument;
      const row = element("div", "feed-row");
      const remove = element("button", "", "−");
      remove.setAttribute("aria-label", "Remove feed " + id);
      remove.disabled = required.has(id) && feeds.filter(item => item.instrument === id).length === 1;
      remove.title = remove.disabled ? "An Actor or Signal uses this feed" : "Remove feed";
      remove.onclick = () => {
        feeds.splice(index, 1);
        this.rebuild({ label: "Feed", before: id, after: "Removed" });
      };
      row.append(element("span", "", id), element("small", ""), remove);
      this.feedRows.set(id, row);
      list.append(row);
      if (Object.keys(feed).some(key => key !== "instrument")) {
        list.append(this.fields(feed, null, ["instrument"]));
      }
    });
    this.updateFeeds(this.feedStatus);
    return list;
  }

  marketStatus(id, known = this.markets.includes(id)) {
    const venue = id.split(".")[0];
    const error = this.marketErrors?.[venue.toLowerCase()];
    const requirement = this.marketRequirements?.[venue];
    return this.feedStatus?.[id] ?? error ?? (!known ? "Unknown" :
      requirement ? "Requires " + requirement : "On demand");
  }

  updateFeeds(status) {
    this.feedStatus = status;
    if (!this.feedRows) return;
    this.get("add-feed").disabled = !this.registerFeed && this.markets.every(id => this.feedRows.has(id));
    for (const [id, row] of this.feedRows) {
      const badge = row.querySelector("small");
      const text = this.marketStatus(id);
      if (badge.textContent === text) continue;
      badge.textContent = text;
      badge.className = text === "Live" ? "good" : /blocked|unavailable|Unknown|^Needs /i.test(text) ? "bad" : "";
    }
  }

  feedChoices(selected) {
    return this.markets.map(label => {
      const block = this.feedRows.get(label);
      const detail = (block ? "In strategy" : "Add feed") + " · " + this.marketStatus(label, true);
      return { label, detail, block, selected: selected === label };
    });
  }

  instrumentPicker(object, owner) {
    const before = object.instrument;
    const select = element("button", "picker-trigger", before);
    select.setAttribute("aria-label", "Instrument for " + (owner ?? object.id ?? object.type));
    select.setAttribute("aria-haspopup", "listbox");
    select.onclick = () => {
      const choices = this.feedChoices(before).filter(item => owner || this.trading.has(item.label));
      openPicker(select, choices, ({ label }) => {
        if (before === label) return;
        object.instrument = label;
        this.rebuild({ label: shortId(owner ?? object.id ?? object.type) + " · instrument", before, after: label });
      }, this.viewport);
    };
    return select;
  }

  parameterChoices(object, key, info) {
    if (info?.choices) return info.choices;
    const hours = this.strategy.trading_hours;
    if (hours && object === hours.days) return this.catalog.trading_hours?.days;
    if (object === hours && key === "time_zone") return this.catalog.trading_hours?.time_zone;
    if (Object.hasOwn(this.catalog.feed_settings ?? {}, key) &&
        Object.values(this.strategy.feed_settings ?? {}).includes(object)) {
      return this.catalog.feed_settings[key];
    }
  }

  parameterPicker(object, key, title, choices) {
    const select = element("button", "picker-trigger", object[key] ?? "Default");
    select.setAttribute("aria-label", title);
    select.setAttribute("aria-haspopup", "listbox");
    select.title = select.textContent;
    select.onclick = () => {
      const before = object[key];
      const options = parameterOptions(object, key, choices);
      openPicker(select, options, ({ label }) => {
        if (before === label) return;
        object[key] = label;
        select.textContent = select.title = label;
        const block = select.closest(".block").querySelector(".block-head strong").textContent;
        this.update(this.strategy, { label: block + " · " + title, before, after: label });
      }, this.viewport);
    };
    return select;
  }

  fields(object, owner, skip = [], parentHelp = null) {
    const help = owner ? this.catalog.signals[this.nodes.get(owner).signal.type]?.params
      : object.type === "Quoter" || object.type === "Aggressor" ? this.catalog.actor : this.catalog.strategy;
    const slots = element("div", "slots");
    const mix = object.type === "LinearCombination" && Array.isArray(object.signals)
      && Array.isArray(object.weights) && object.weights.length === object.signals.length
      && object.weights.every(value => typeof value === "number");
    if (mix) this.combination(slots, object, owner);
    for (const [key, value] of Object.entries(object)) {
      if (skip.includes(key) || (mix && ["weights", "signals"].includes(key))) continue;
      const title = Array.isArray(object) ? "Item " + (Number(key) + 1) : fieldName(key);
      const localKey = key.replace("global_", "");
      const info = help?.[key] ?? (help === this.catalog.actor ? help[localKey] : null) ?? parentHelp;
      const label = parameterLabel(title, key, info);
      if (value !== null && typeof value === "object") {
        const group = element("details", "");
        group.open = owner !== null || Object.keys(value).some(k => this.nodes.has(value[k]));
        const summary = element("summary", "");
        summary.append(label);
        group.append(summary, this.fields(value, owner, [], info));
        slots.append(group);
      } else {
        const row = element("div", "slot");
        const choices = this.parameterChoices(object, key, info);
        row.append(label);
        if (key === "instrument" && (owner || this.strategy.actors.includes(object))) {
          row.classList.add("wide");
          row.append(this.instrumentPicker(object, owner));
        } else if (choices?.length) {
          row.classList.add("wide");
          row.append(this.parameterPicker(object, key, title, choices));
        } else if (this.nodes.has(value)) {
          row.classList.add("wide");
          row.append(this.reference(row, object, key, owner, title));
        } else {
          if (typeof value === "string") row.classList.add("wide");
          row.append(this.input(object, key, title));
        }
        slots.append(row);
      }
    }
    return slots;
  }

  input(object, key, title, onEdit) {
    const input = element("input", "");
    const value = object[key];
    input.setAttribute("aria-label", title);
    if (typeof value === "boolean") {
      input.type = "checkbox";
      input.checked = value;
    } else if (typeof value === "number") {
      input.type = "number";
      input.step = "any";
      input.required = true;
      input.value = value;
    } else {
      input.value = value ?? "null";
      input.readOnly = value === null;
    }
    // A focus session is one edit, even for a multi-digit number.
    let group;
    input.onfocus = () => { group = {}; };
    input.oninput = () => {
      if (!input.validity.valid) {
        this.get("feedback").textContent = "Enter a number. The previous value is still in use.";
        return;
      }
      const before = object[key];
      object[key] = input.type === "checkbox" ? input.checked :
        input.type === "number" ? input.valueAsNumber : input.value;
      if (before === object[key]) return;
      onEdit?.(object[key]);
      const block = input.closest(".block").querySelector(".block-head strong").textContent;
      this.update(this.strategy, { label: block + " · " + title, before, after: object[key], group });
    };
    input.onblur = () => { if (!input.validity.valid) input.value = object[key]; };
    return input;
  }

  choices(owner, selected) {
    const options = [{
      constant: true, label: "Constant", detail: "Enter a number here",
      selected: isConstant(this.nodes.get(selected)?.signal),
    }, { add: true, label: "Add Signal", detail: "Create and connect a new Signal" }];
    for (const [id, node] of this.nodes) {
      if (isConstant(node.signal)) continue;
      if (owner && this.dependsOn(id, owner)) continue;
      options.push({ id, label: shortId(id), detail: id, block: node.card, selected: id === selected });
    }
    return options;
  }

  referenceName(id) {
    const signal = this.strategy.signals.find(item => item.id === id);
    return isConstant(signal) ? "Constant (" + signal.value + ")" : id;
  }

  reference(row, object, key, owner, title) {
    const value = object[key];
    const signal = this.nodes.get(value)?.signal;
    const inline = isConstant(signal);
    const label = shortId(String(value));
    const select = element("button", "picker-trigger", inline ? "Constant" : this.ambiguous.has(label) ? value : label);
    select.setAttribute("aria-haspopup", "listbox");
    select.setAttribute("aria-label", title);
    select.onclick = () => {
      this.pickInput(select, this.choices(owner, value), owner, item => {
        if (item.constant && inline) {
          row.querySelector(".constant-field input").select();
          return;
        }
        if (item.id === value && !item.constant) return;
        const id = item.constant ? constantId(this.strategy, 0) : item.id;
        const block = row.closest(".block").querySelector(".block-head strong").textContent;
        const change = { label: block + " · " + title, before: this.referenceName(object[key]), after: this.referenceName(id) };
        setReference(this.strategy, object, key, id);
        this.rebuild(change, item.constant ? { object, key } : null);
      });
    };
    if (inline) {
      const field = element("div", "constant-field");
      const input = this.input({ value: signal.value }, "value", "Constant for " + title, number => {
        setReference(this.strategy, object, key, constantId(this.strategy, number));
      });
      field.append(select, input, this.docsLink("Constant", "signal"));
      if (this.focusSlot?.object === object && this.focusSlot.key === key) this.focusSlot.input = input;
      return field;
    }
    const port = element("button", "port");
    port.title = "Go to " + object[key];
    port.setAttribute("aria-label", port.title);
    port.disabled = !this.nodes.has(object[key]);
    port.onclick = () => this.focusBlock(this.nodes.get(object[key]).card);
    row.append(port);
    select.title = String(value);
    this.links.push({ row, target: object[key] });
    return select;
  }

  combination(slots, signal, owner) {
    const labels = element("div", "mix-label");
    const params = this.catalog.signals.LinearCombination.params;
    labels.append(parameterLabel("Weight", "weights", params.weights), parameterLabel("Signal", "signals", params.signals));
    slots.append(labels);
    signal.signals.forEach((id, index) => {
      const row = element("div", "slot mix");
      const remove = element("button", "", "−");
      remove.setAttribute("aria-label", "Remove input " + (index + 1));
      remove.disabled = signal.signals.length === 1;
      remove.onclick = () => {
        const [removed] = signal.signals.splice(index, 1);
        const [weight] = signal.weights.splice(index, 1);
        const before = weight + " × " + this.referenceName(removed);
        compactConstants(this.strategy, removed);
        this.rebuild({ label: shortId(owner) + " · Input " + (index + 1), before, after: "Removed" });
      };
      row.append(this.input(signal.weights, index, "Weight for " + (isConstant(this.nodes.get(id)?.signal) ? "input " + (index + 1) : id)),
        this.reference(row, signal.signals, index, owner, "Signal " + (index + 1)), remove);
      slots.append(row);
    });
    const add = element("button", "add-input", "+ Add input");
    add.setAttribute("aria-haspopup", "listbox");
    add.onclick = () => {
      const choices = this.choices(owner).filter(item => item.constant || !signal.signals.includes(item.id));
      this.pickInput(add, choices, owner, item => {
        const key = signal.signals.length;
        signal.signals.push(item.constant ? constantId(this.strategy, 0) : item.id);
        signal.weights.push(0);
        const change = { label: shortId(owner) + " · Input " + (key + 1), before: "None",
          after: "0 × " + this.referenceName(signal.signals[key]) };
        this.rebuild(change, item.constant ? { object: signal.signals, key } : null);
      });
    };
    slots.append(add);
  }

  rebuild(change, focusSlot = null) {
    const added = addReferencedFeeds(this.strategy, this.markets);
    if (added.length) {
      change.after += added.length === 1 && added[0] === change.after
        ? " (feed added)" : " (+ feed " + added.join(", ") + ")";
    }
    this.update(this.strategy, change);
    this.focusSlot = focusSlot;
    this.render(this.strategy, true);
    this.focusSlot = null;
    if (focusSlot?.input) {
      focusSlot.input.focus();
      focusSlot.input.select();
    }
  }

  layout() {
    if (!this.canvas.offsetWidth || !this.nodes) return;
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("width", this.canvas.offsetWidth);
    svg.setAttribute("height", this.canvas.offsetHeight);
    svg.setAttribute("aria-hidden", "true");
    svg.innerHTML = '<defs><marker id="tip" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto"><path d="M0 0 L10 5 L0 10Z" fill="#73dfc5"/></marker></defs>';
    this.canvas.querySelector(":scope > svg")?.remove();
    this.canvas.append(svg);
    const origin = this.canvas.getBoundingClientRect();
    const local = el => {
      const rect = el.getBoundingClientRect();
      return { left: (rect.left - origin.left) / this.zoom, right: (rect.right - origin.left) / this.zoom,
        top: (rect.top - origin.top) / this.zoom, bottom: (rect.bottom - origin.top) / this.zoom };
    };
    let top = 0, bottom = 0;
    for (const { row, target } of this.links) {
      const card = this.nodes.get(target)?.card;
      if (!card || !row.offsetWidth) continue;
      const source = local(row), dest = local(card);
      const x = source.right + 12, y = source.bottom - 14;
      const end = dest.left - 2, at = dest.top + 27;
      const path = document.createElementNS(svg.namespaceURI, "path");
      let d = "M " + x + " " + y;
      if (end - x < 140) {
        const mid = (x + end) / 2;
        d += ` C ${mid} ${y}, ${mid} ${at}, ${end} ${at}`;
      } else {
        // Route dependencies that skip a column outside the intervening blocks.
        const high = y + at < this.canvas.offsetHeight;
        const offset = 8 + 5 * ((high ? top++ : bottom++) % 5);
        const lane = high ? offset : this.canvas.offsetHeight - offset;
        const a = x + 18 + offset, b = end - 18 - offset;
        d += ` C ${a} ${y}, ${a} ${y}, ${a} ${(y + lane) / 2}
          S ${a} ${lane}, ${a + 22} ${lane} H ${b - 22}
          C ${b} ${lane}, ${b} ${lane}, ${b} ${(at + lane) / 2}
          S ${b} ${at}, ${end} ${at}`;
      }
      path.setAttribute("d", d);
      path.setAttribute("class", "wire");
      path.setAttribute("marker-end", "url(#tip)");
      svg.append(path);
      const highlight = on => {
        path.classList.toggle("lit", on);
        card.classList.toggle("lit", on);
      };
      row.onmouseenter = row.onfocusin = () => highlight(true);
      row.onmouseleave = row.onfocusout = () => highlight(false);
    }
    this.resize(this.zoom);
  }

  fit(minimum = .15) {
    const view = this.viewport;
    this.resize(Math.max(minimum, Math.min(1, view.clientWidth / this.canvas.offsetWidth,
      view.clientHeight / this.canvas.offsetHeight)));
    view.scrollTo(0, 0);
  }

  resize(value) {
    const view = this.viewport;
    const zoom = Math.min(2, Math.max(.15, value));
    const ratio = zoom / this.zoom;
    const left = (view.scrollLeft + view.clientWidth / 2) * ratio - view.clientWidth / 2;
    const top = (view.scrollTop + view.clientHeight / 2) * ratio - view.clientHeight / 2;
    this.zoom = zoom;
    this.canvas.style.transform = "scale(" + zoom + ")";
    this.get("sheet").style.width = Math.ceil(this.canvas.offsetWidth * zoom) + "px";
    this.get("sheet").style.height = Math.ceil(this.canvas.offsetHeight * zoom) + "px";
    this.get("scale").textContent = Math.round(zoom * 100) + "%";
    if (ratio !== 1) view.scrollTo(left, top);
  }
}

// Compare text so the preview also works while JSON is incomplete.
function jsonChange(previous, current) {
  const oldLines = previous.split("\n"), newLines = current.split("\n");
  let start = 0, end = 0;
  while (start < oldLines.length && oldLines[start] === newLines[start]) start++;
  while (end < Math.min(oldLines.length, newLines.length) - start &&
    oldLines.at(-end - 1) === newLines.at(-end - 1)) end++;
  const excerpt = lines => lines.slice(start, lines.length - end).join("\n").trim() || "—";
  return { label: "JSON · Line " + (start + 1), before: excerpt(oldLines), after: excerpt(newLines) };
}

class EditHistory {
  constructor(text) {
    this.current = text;
    this.steps = [];
    this.future = [];
  }

  get last() { return this.steps.at(-1); }
  get next() { return this.future.at(-1); }

  record(text, change, group = change?.group) {
    if (text === this.current) return;
    this.future.length = 0;
    const prior = group && group === this.last?.group ? this.steps.pop() : null;
    const snapshot = prior?.snapshot ?? this.current;
    this.current = text;
    if (snapshot === text) return;
    const detail = change ?? jsonChange(snapshot, text);
    this.steps.push({ ...detail, group, snapshot, before: prior && change ? prior.before : detail.before });
    // Bound retained source text even for large imports.
    let size = 0;
    for (let i = this.steps.length - 1; i >= 0; --i) {
      size += this.steps[i].snapshot.length;
      if (i < this.steps.length - 50 || size > 10000000) {
        this.steps.splice(0, i + 1);
        break;
      }
    }
  }

  undo() { return this.move(this.steps, this.future); }
  redo() { return this.move(this.future, this.steps); }

  move(from, to) {
    const step = from.pop();
    if (step) {
      to.push({ ...step, snapshot: this.current });
      this.current = step.snapshot;
    }
    return this.current;
  }
}
