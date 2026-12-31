"use strict";

// Position overlays in viewport coordinates. The graph itself may be zoomed or scrolled.
function placeOverlay(overlay, anchor) {
  const rect = anchor.getBoundingClientRect();
  const { offsetWidth: width, offsetHeight: height } = overlay;
  const left = Math.min(innerWidth - width - 12, Math.max(12, rect.left));
  const below = rect.bottom + 6;
  overlay.style.left = left + "px";
  overlay.style.top = Math.max(8, below + height < innerHeight - 8 ? below : rect.top - height - 6) + "px";
}

function parameterLabel(label, key, info) {
  const container = element("span", "param-name", label);
  const help = element("button", "param-help", "?");
  help.type = "button";
  help.setAttribute("aria-label", "Help for " + label);
  const tip = document.getElementById("parameter-tip");
  function show() {
    const source = info?.source ?? "Strategy JSON";
    const text = info?.text ?? "This parameter has no description in the source.";
    tip.replaceChildren(element("strong", "", key), element("div", "", text), element("small", "", source));
    tip.hidden = false;
    help.setAttribute("aria-describedby", tip.id);
    placeOverlay(tip, help);
  }
  function hide() {
    tip.hidden = true;
    help.removeAttribute("aria-describedby");
  }
  help.onmouseenter = help.onfocus = show;
  help.onmouseleave = help.onblur = hide;
  help.onclick = event => { event.preventDefault(); event.stopPropagation(); show(); };
  help.onkeydown = event => {
    if (event.key === "Escape") { event.preventDefault(); hide(); }
  };
  container.append(help);
  return container;
}

function filterChoices(options, query) {
  const term = query.trim().toLowerCase();
  if (!term) return options;
  const exact = [], prefix = [], other = [];
  for (const item of options) {
    const name = item.label.toLowerCase();
    if (name === term) exact.push(item);
    else if (name.startsWith(term)) prefix.push(item);
    else if (name.includes(term) || item.detail.toLowerCase().includes(term)) other.push(item);
  }
  return [...exact, ...prefix, ...other];
}

function parameterOptions(object, key, choices) {
  const current = object[key];
  return choices.filter(value => {
    if (key === "price_change_mode" && object.num_levels > 1 && value === "modify") return false;
    if (object.type === "BookField" && key === "field" && object.exclude_own_orders) {
      return value === "price" || value === "quantity";
    }
    return true;
  }).map(label => ({ label, detail: "", selected: label === current }));
}

// The same picker serves the block finder, Signal inputs and the type catalog.
function openPicker(trigger, options, choose, viewport, register) {
  const menu = document.getElementById("picker");
  if (menu.matches(":popover-open")) menu.hidePopover();
  // A modal makes controls outside it inert. Keep the menu with its trigger.
  const host = trigger.closest("dialog") ?? document.body;
  if (menu.parentElement !== host) host.append(menu);
  const search = element("input", "");
  search.type = "search";
  search.placeholder = "Search…";
  search.setAttribute("role", "combobox");
  search.setAttribute("aria-label", "Search choices");
  search.setAttribute("aria-expanded", "true");
  search.setAttribute("aria-controls", "choices");
  const list = element("div", "choices");
  list.id = "choices";
  list.setAttribute("role", "listbox");
  menu.replaceChildren(search, list);
  if (register) {
    const add = element("button", "register-feed", "Other venues · Enter native ID…");
    add.onclick = () => {
      menu.hidePopover();
      register(search.value.trim());
    };
    menu.append(add);
  }
  const left = viewport.scrollLeft, top = viewport.scrollTop;
  let matches = [], current = -1, preview;
  function highlight(index) {
    preview?.classList.remove("preview");
    list.children[current]?.classList.remove("current");
    current = index;
    preview = matches[index]?.block;
    if (index < 0) {
      search.removeAttribute("aria-activedescendant");
      viewport.scrollTo(left, top);
      return;
    }
    while (list.children.length <= current) appendChoices();
    const row = list.children[current];
    row.classList.add("current");
    search.setAttribute("aria-activedescendant", row.id);
    if (preview) {
      preview.classList.add("preview");
      const rect = preview.getBoundingClientRect(), view = viewport.getBoundingClientRect();
      if (rect.right < view.left || rect.left > view.right || rect.bottom < view.top || rect.top > view.bottom) {
        preview.scrollIntoView({ block: "center", inline: "center" });
      }
    }
  }
  function commit(index) {
    const option = matches[index];
    if (!option) return;
    menu.hidePopover();
    choose(option);
  }
  function filter() {
    highlight(-1);
    const query = search.value.trim();
    matches = filterChoices(options, query);
    list.replaceChildren();
    appendChoices();
    list.scrollTop = 0;
    if (!matches.length) list.append(element("div", "empty", "No matches"));
    else if (query) highlight(0);
  }
  // Search the entire directory but only render the next page as it comes into view.
  function appendChoices() {
    const start = list.children.length;
    list.append(...matches.slice(start, start + 100).map((item, offset) => {
      const i = start + offset;
      const row = element("div", "choice");
      row.id = "choice-" + i;
      row.setAttribute("role", "option");
      row.setAttribute("aria-selected", Boolean(item.selected));
      row.append(element("strong", "", item.label));
      if (item.detail) row.append(element("small", "", item.detail));
      row.onmouseenter = () => highlight(i);
      row.onclick = () => commit(i);
      return row;
    }));
  }
  list.onscroll = () => {
    if (list.scrollTop + list.clientHeight >= list.scrollHeight - 100) appendChoices();
  };
  list.onmouseleave = () => highlight(-1);
  search.oninput = filter;
  search.onkeydown = event => {
    if (event.key === "Escape") {
      event.preventDefault();
      menu.hidePopover();
    } else if (event.key === "Enter") {
      event.preventDefault();
      commit(Math.max(0, current));
    } else if (event.key === "Tab" && !register) {
      menu.hidePopover();
    } else if (matches.length && ["ArrowDown", "ArrowUp"].includes(event.key)) {
      event.preventDefault();
      const down = event.key === "ArrowDown";
      highlight(current < 0 ? (down ? 0 : matches.length - 1) : (current + (down ? 1 : -1) + matches.length) % matches.length);
      list.children[current].scrollIntoView({ block: "nearest" });
    }
  };
  menu.onbeforetoggle = event => {
    if (event.newState === "closed") {
      highlight(-1);
      trigger.setAttribute("aria-expanded", "false");
      trigger.focus({ preventScroll: true });
    }
  };
  trigger.setAttribute("aria-expanded", "true");
  filter();
  menu.showPopover();
  placeOverlay(menu, trigger);
  search.focus({ preventScroll: true });
}

// These are editable example values for required parameters, not runtime defaults.
// Optional scalar defaults come directly from the Python Signal constructors.
function newSignal(type, name, schema, strategy, eligible = () => true) {
  const signals = strategy.signals ?? [];
  const id = type + ":" + name;
  if (!/^[A-Za-z0-9_-]+$/.test(name)) throw Error("Use letters, numbers, underscores or hyphens.");
  if (signals.some(item => item.id === id)) throw Error("That Signal ID already exists. Choose another name.");
  // A new input must not use its consumer or anything downstream of it.
  const inputs = signals.filter(s => eligible(s.id));
  const first = kind => inputs.find(s => s.type === kind)?.id;
  const price = first("Microprice") ?? first("Midpoint") ?? inputs[0]?.id;
  // A graph without an input can still start with a computed Signal.
  // Stage fallback Constants until all required parameters are available.
  const draft = { signals: signals.slice() };
  const fallback = () => price ?? constantId(draft, 1);
  const examples = {
    instrument: strategy.actors?.[0]?.instrument ?? strategy.feeds?.[0]?.instrument,
    expression: "s0", weights: [1], interval_seconds: 1,
    lag_seconds: 1, target_qty: 1000, target_notional: 10, max_depth_bps: 200,
    side: "bid", field: "price", attr: "quantity", window: 20, window_s: 60,
    output: "middle", mode: type === "Aggregate" ? "sum" : "packets",
    expiry_s: Math.floor(Date.now() / 1000) + 31536000,
    trees: [{ split_indices: [0], split_conditions: [0], left_children: [-1], right_children: [-1], default_left: [false] }],
  };
  const signal = { id, type };
  for (const [key, param] of Object.entries(schema.params)) {
    if (param.default === null && key !== "max_depth_bps") continue;
    if (param.kind === "Sequence[Signal]") {
      signal[key] = [fallback()];
    } else if (param.kind === "Signal") {
      const preferred = ["clock", "snap_signal", "update_signal"].includes(key) ? first("TimeClock")
        : ["length", "half_life", "num_std", "weight"].includes(key) ? first("Constant") : null;
      signal[key] = preferred ?? fallback();
    } else {
      const example = examples[key];
      signal[key] = param.default ?? (param.choices && !param.choices.includes(example) ? param.choices[0] : example);
      if (signal[key] === undefined) throw Error("Set " + key + " in JSON for this Signal type.");
    }
  }
  if (draft.signals.length > signals.length) (strategy.signals ??= []).push(...draft.signals.slice(signals.length));
  return signal;
}
