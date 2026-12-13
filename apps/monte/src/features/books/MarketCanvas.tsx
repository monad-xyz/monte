// A market over the last minutes: the spread as a shaded band between best
// bid and ask, each strategy's fair value, our orders as lines for as long as
// they rested (ending where they filled, were canceled or moved), and our
// fills as arrows, partial ones hollow. Time before the page opened is
// hatched: the history is kept in the page, so it starts there. Beside a price grid it uses the grid's rows as its price axis, so a
// line on the chart sits on the row of its price.

import { useEffect, useLayoutEffect, useRef, useState } from "react";
import * as f from "../../lib/format.ts";
import { timeTicks } from "../../lib/timeTicks.ts";
import type { InstrumentHistory, MarketSample } from "../../lib/marketHistory.ts";
import { lowerBound } from "../../lib/search.ts";

export type ChartLayout =
  | { kind: "aligned"; yOf: (price: number) => number; top: number; bottom: number }
  | { kind: "free" };

interface DrawOptions {
  entry: InstrumentHistory | undefined;
  /** Strategies whose fair values, orders and fills to draw; null for every one. */
  strategies: string[] | null;
  windowMs: number;
  nowMs: number;
  showOrders: boolean;
  layout: ChartLayout;
  format: (price: number) => string;
  hoverX: number | null;
}

const FV_COLORS = ["--chart-1", "--chart-2", "--chart-3", "--chart-4", "--chart-5"];

/** Gridline prices a tick apart when ticks are far enough apart, labelled every few. */
function priceTicks(min: number, max: number, tick: number | null, height: number) {
  const span = Math.max(max - min, 1e-12);
  let step: number;
  let every = 1;
  if (tick && tick > 0) {
    const pxPerTick = (tick / span) * height;
    step = Number(((pxPerTick >= 3 ? 1 : Math.ceil(3 / Math.max(pxPerTick, 1e-9))) * tick).toPrecision(10));
    const pxPerStep = (step / span) * height;
    if (pxPerStep < 13) {
      const needed = Math.ceil(13 / Math.max(pxPerStep, 1e-9));
      every = [2, 5, 10, 20, 25, 50, 100, 200, 500, 1000].find(n => n >= needed) ?? needed;
    }
  } else {
    const raw = span / Math.max(1, Math.floor(height / 32));
    const magnitude = 10 ** Math.floor(Math.log10(raw));
    step = Number((([1, 2, 2.5, 5, 10].find(m => m * magnitude >= raw) ?? 10) * magnitude).toPrecision(10));
  }
  const out: { value: number; label: boolean }[] = [];
  const first = Math.ceil(min / step - 1e-9);
  const last = Math.floor(max / step + 1e-9);
  if (last - first > 2000) return out;
  for (let i = first; i <= last; i++) out.push({ value: Number((i * step).toPrecision(10)), label: every === 1 || ((i % every) + every) % every === 0 });
  return out;
}

// Reading custom properties forces a style pass, so the colours are read
// once per theme, not on every frame: any change to the root's attributes
// (theme, palette, density, the appearance's inline variables) drops them.
let themeVersion = 0;
if (typeof MutationObserver !== "undefined" && typeof document !== "undefined") {
  new MutationObserver(() => { themeVersion += 1; }).observe(document.documentElement, { attributes: true });
}
let cached: { version: number; colors: Record<string, string>; color: (name: string, fallback: string) => string } | null = null;

function themeColors(canvas: HTMLCanvasElement) {
  if (cached && cached.version === themeVersion) return cached;
  const css = getComputedStyle(canvas);
  const memo = new Map<string, string>();
  const color = (name: string, fallback: string) => {
    let value = memo.get(name);
    if (value == null) { value = css.getPropertyValue(name).trim() || fallback; memo.set(name, value); }
    return value;
  };
  const colors = {
    bid: color("--color-bid", "#79aaff"),
    ask: color("--color-ask", "#ffa86b"),
    grid: color("--color-divider", "rgba(255,255,255,0.07)"),
    muted: color("--color-text-subtle", "#888"),
    panel: color("--color-surface-sunken", "#111"),
    surface: color("--color-surface", "#1a1a1a"),
    text: color("--color-text", "#eee"),
    font: color("--font-sans", "system-ui, sans-serif"),
  };
  cached = { version: themeVersion, colors, color };
  return cached;
}

/** Draws the chart; returns what the hovered moment shows, as lines of text. */
function draw(canvas: HTMLCanvasElement, width: number, height: number, o: DrawOptions): string[] | null {
  const ratio = window.devicePixelRatio || 1;
  if (canvas.width !== Math.round(width * ratio) || canvas.height !== Math.round(height * ratio)) {
    canvas.width = Math.round(width * ratio);
    canvas.height = Math.round(height * ratio);
  }
  const ctx = canvas.getContext("2d");
  if (!ctx) return null;
  ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
  ctx.clearRect(0, 0, width, height);
  const { colors, color } = themeColors(canvas);
  // The app's own face at 11px, like every other small label; not a code font.
  ctx.font = `11px ${colors.font}`;

  const { entry, windowMs, nowMs } = o;
  const t1 = nowMs;
  const t0 = nowMs - windowMs;
  const aligned = o.layout.kind === "aligned";
  const pad = aligned
    ? { top: o.layout.kind === "aligned" ? o.layout.top : 0, right: 0, bottom: 0, left: 4 }
    : { top: 8, right: 64, bottom: 18, left: 8 };
  const plotW = Math.max(10, width - pad.left - pad.right);
  const plotH = aligned && o.layout.kind === "aligned"
    ? Math.max(10, o.layout.bottom - o.layout.top)
    : Math.max(10, height - pad.top - pad.bottom);
  const wanted = (strategy: string) => o.strategies == null || o.strategies.includes(strategy);

  const samples = entry?.samples ?? [];
  const start = lowerBound(samples, t0);
  const from = Math.max(0, start - 1);
  const spans = o.showOrders ? (entry?.spans ?? []).filter(s => wanted(s.strategy) && (s.end ?? t1) >= t0) : [];
  const fills = (entry?.fills ?? []).filter(fill => wanted(fill.strategy) && fill.t >= t0 && fill.t <= t1);
  const fvKeys = new Set<string>();
  for (let i = from; i < samples.length; i++) for (const key of Object.keys(samples[i].fvs)) if (wanted(key)) fvKeys.add(key);
  // One fair value is grey: the palette's first colours sit too near bid blue and ask orange.
  const fvColor = new Map(Array.from(fvKeys).sort().map((key, i, all) => [key, all.length === 1
    ? color("--chart-neutral", "#9ca3af")
    : color(FV_COLORS[i % FV_COLORS.length], "#a78bfa")]));

  let yOf: (price: number) => number;
  if (o.layout.kind === "aligned") {
    yOf = o.layout.yOf;
  } else {
    let min = Infinity;
    let max = -Infinity;
    const take = (v: number | null | undefined) => {
      if (v == null || !Number.isFinite(v)) return;
      if (v < min) min = v;
      if (v > max) max = v;
    };
    for (let i = from; i < samples.length; i++) {
      take(samples[i].bid);
      take(samples[i].ask);
      for (const key of fvKeys) take(samples[i].fvs[key]);
    }
    for (const span of spans) take(span.price);
    for (const fill of fills) take(fill.price);
    if (!Number.isFinite(min)) {
      ctx.fillStyle = colors.muted;
      ctx.fillText("Collecting prices: the chart fills in as the page stays open", pad.left + 4, pad.top + 16);
      return null;
    }
    const span = Math.max(max - min, entry?.tick ? entry.tick * 4 : Math.abs(min) * 1e-4 || 1e-6);
    const center = (max + min) / 2;
    const lo = center - span * 0.6;
    const hi = center + span * 0.6;
    yOf = v => pad.top + ((hi - v) / (hi - lo)) * plotH;
    ctx.strokeStyle = colors.grid;
    ctx.lineWidth = 1;
    for (const tick of priceTicks(lo, hi, entry?.tick ?? null, plotH)) {
      const y = Math.round(yOf(tick.value)) + 0.5;
      if (y < pad.top + 3 || y > pad.top + plotH - 3) continue;
      ctx.globalAlpha = tick.label ? 1 : 0.45;
      ctx.beginPath();
      ctx.moveTo(pad.left, y);
      ctx.lineTo(pad.left + plotW, y);
      ctx.stroke();
      ctx.globalAlpha = 1;
      const last = samples[samples.length - 1];
      const underTag = [last?.ask, last?.bid].some(v => v != null && Number.isFinite(v) && Math.abs(yOf(v) - y) < 12);
      if (tick.label && !underTag) {
        ctx.fillStyle = colors.muted;
        ctx.fillText(o.format(tick.value), pad.left + plotW + 6, y + 3);
      }
    }
  }
  const xOf = (t: number) => pad.left + ((t - t0) / (t1 - t0)) * plotW;

  // Before the first sample there is nothing to show: the page was not open.
  const firstT = samples.length ? samples[0].t : t1;
  if (firstT > t0) {
    const x2 = Math.min(pad.left + plotW, xOf(firstT));
    const w = x2 - pad.left;
    ctx.save();
    ctx.beginPath();
    ctx.rect(pad.left, pad.top, w, plotH);
    ctx.clip();
    // Faint: it marks an absence, so it should not outweigh the prices beside it.
    ctx.strokeStyle = colors.grid;
    ctx.globalAlpha = 0.55;
    ctx.lineWidth = 1;
    ctx.beginPath();
    for (let d = -plotH; d < w; d += 8) {
      ctx.moveTo(pad.left + d, pad.top + plotH);
      ctx.lineTo(pad.left + d + plotH, pad.top);
    }
    ctx.stroke();
    ctx.globalAlpha = 1;
    ctx.restore();
    const note = samples.length ? "Before this page opened" : "Collecting since this page opened";
    const nw = ctx.measureText(note).width;
    if (w > nw + 24) {
      const nx = pad.left + (w - nw) / 2;
      const ny = pad.top + plotH / 2;
      ctx.fillStyle = colors.surface;
      ctx.fillRect(nx - 6, ny - 10, nw + 12, 16);
      ctx.fillStyle = colors.muted;
      ctx.fillText(note, nx, ny + 2);
    }
  }

  // Time: round clock times (UTC, like the rest of the app), along the top in
  // a grid's header and along the bottom otherwise; "now" at the right edge.
  ctx.strokeStyle = colors.grid;
  ctx.lineWidth = 1;
  const time = timeTicks(t0, t1, width < 320 ? 2 : Math.max(3, Math.floor(plotW / 90)));
  const labelY = aligned ? pad.top - 8 : pad.top + plotH + 13;
  const nowLabel = "now";
  const nowW = ctx.measureText(nowLabel).width;
  ctx.fillStyle = colors.muted;
  ctx.fillText(nowLabel, pad.left + plotW - nowW - 2, labelY);
  for (const t of time.ticks) {
    const x = Math.round(xOf(t)) + 0.5;
    ctx.beginPath();
    ctx.moveTo(x, pad.top);
    ctx.lineTo(x, pad.top + plotH);
    ctx.stroke();
    const label = time.format(t);
    const lw = ctx.measureText(label).width;
    const lx = x - lw / 2;
    if (lx < pad.left || lx + lw > pad.left + plotW - nowW - 8) continue;
    ctx.fillText(label, lx, labelY);
  }

  ctx.save();
  ctx.beginPath();
  ctx.rect(pad.left, pad.top, plotW, plotH);
  ctx.clip();

  for (const span of spans) {
    const end = span.end ?? t1;
    const x1 = xOf(Math.max(span.start, t0));
    const x2 = xOf(end);
    const y = Math.round(yOf(span.price)) + 0.5;
    const open = span.end == null;
    const sideColor = span.side === "buy" ? colors.bid : colors.ask;
    ctx.strokeStyle = sideColor;
    ctx.globalAlpha = open ? 0.9 : 0.4;
    ctx.lineWidth = open ? 3 : 2;
    ctx.lineCap = "round";
    ctx.beginPath();
    ctx.moveTo(x1 + 1, y);
    ctx.lineTo(Math.max(x1 + 1, x2 - 1), y);
    ctx.stroke();
    ctx.lineCap = "butt";
    if (open) {
      // Still resting: a dot at "now" with a soft halo.
      ctx.globalAlpha = 0.25;
      ctx.fillStyle = sideColor;
      ctx.beginPath();
      ctx.arc(x2 - 4, y, 6, 0, Math.PI * 2);
      ctx.fill();
      ctx.globalAlpha = 1;
      ctx.beginPath();
      ctx.arc(x2 - 4, y, 3, 0, Math.PI * 2);
      ctx.fill();
    } else if (span.outcome === "canceled" || span.outcome === "moved") {
      ctx.lineWidth = 1.5;
      // A short upright bar where it left without filling.
      ctx.beginPath();
      ctx.moveTo(x2, y - 3);
      ctx.lineTo(x2, y + 3);
      ctx.stroke();
    }
  }
  ctx.globalAlpha = 1;

  const step = (value: (s: MarketSample) => number | null | undefined, stroke: string, width: number, dash?: number[]) => {
    ctx.strokeStyle = stroke;
    ctx.lineWidth = width;
    ctx.setLineDash(dash ?? []);
    ctx.beginPath();
    let started = false;
    let lastY = 0;
    for (let i = from; i < samples.length; i++) {
      const v = value(samples[i]);
      if (v == null || !Number.isFinite(v)) {
        // The value held until this moment, then nothing is known.
        if (started) ctx.lineTo(xOf(samples[i].t), lastY);
        started = false;
        continue;
      }
      const x = xOf(samples[i].t);
      const y = yOf(v);
      if (!started) ctx.moveTo(x, y);
      else {
        ctx.lineTo(x, lastY);
        ctx.lineTo(x, y);
      }
      started = true;
      lastY = y;
    }
    const last = samples[samples.length - 1];
    if (started && last && value(last) != null) ctx.lineTo(xOf(t1), lastY);
    ctx.stroke();
    ctx.setLineDash([]);
  };
  // The spread: the band between best ask and best bid, as steps. A gap in
  // the quotes ends one band; the last runs on to now.
  ctx.fillStyle = colors.muted;
  ctx.globalAlpha = 0.12;
  type Quote = { x: number; ask: number; bid: number };
  const band = (run: Quote[], endX: number) => {
    if (!run.length) return;
    const last = run[run.length - 1];
    ctx.beginPath();
    ctx.moveTo(run[0].x, run[0].ask);
    for (let i = 1; i < run.length; i++) { ctx.lineTo(run[i].x, run[i - 1].ask); ctx.lineTo(run[i].x, run[i].ask); }
    ctx.lineTo(endX, last.ask);
    ctx.lineTo(endX, last.bid);
    for (let i = run.length - 1; i > 0; i--) { ctx.lineTo(run[i].x, run[i].bid); ctx.lineTo(run[i].x, run[i - 1].bid); }
    ctx.lineTo(run[0].x, run[0].bid);
    ctx.closePath();
    ctx.fill();
  };
  let run: Quote[] = [];
  for (let i = from; i < samples.length; i++) {
    const { bid, ask, t } = samples[i];
    if (bid == null || ask == null || !Number.isFinite(bid) || !Number.isFinite(ask)) {
      band(run, xOf(t));
      run = [];
      continue;
    }
    run.push({ x: xOf(t), ask: yOf(ask), bid: yOf(bid) });
  }
  band(run, xOf(t1));
  ctx.globalAlpha = 1;
  step(s => s.bid, colors.bid, 1.25);
  step(s => s.ask, colors.ask, 1.25);
  // Dashed, so a fair value is never read as a quote whatever its colour.
  for (const [key, stroke] of fvColor) step(s => s.fvs[key], stroke, 1.5, [4, 3]);

  // Fills: up for buys, down for sells; hollow while the order was only partly filled.
  const r = aligned ? 5 : 4.5;
  for (const fill of fills) {
    const x = xOf(fill.t);
    const y = yOf(fill.price);
    const buy = fill.side === "buy";
    ctx.beginPath();
    if (buy) {
      ctx.moveTo(x, y - r);
      ctx.lineTo(x + r * 0.85, y + r * 0.75);
      ctx.lineTo(x - r * 0.85, y + r * 0.75);
    } else {
      ctx.moveTo(x, y + r);
      ctx.lineTo(x + r * 0.85, y - r * 0.75);
      ctx.lineTo(x - r * 0.85, y - r * 0.75);
    }
    ctx.closePath();
    ctx.lineWidth = 1.25;
    if (fill.partial) {
      ctx.fillStyle = colors.panel;
      ctx.fill();
      ctx.strokeStyle = buy ? colors.bid : colors.ask;
      ctx.stroke();
    } else {
      ctx.fillStyle = buy ? colors.bid : colors.ask;
      ctx.fill();
      ctx.strokeStyle = colors.panel;
      ctx.stroke();
    }
  }

  let tip: string[] | null = null;
  if (o.hoverX != null && o.hoverX >= pad.left && o.hoverX <= pad.left + plotW && samples.length) {
    const t = t0 + ((o.hoverX - pad.left) / plotW) * (t1 - t0);
    ctx.strokeStyle = colors.muted;
    ctx.lineWidth = 1;
    ctx.setLineDash([3, 3]);
    ctx.beginPath();
    ctx.moveTo(Math.round(o.hoverX) + 0.5, pad.top);
    ctx.lineTo(Math.round(o.hoverX) + 0.5, pad.top + plotH);
    ctx.stroke();
    ctx.setLineDash([]);
    // The state at that moment is the last sample at or before it.
    let at: MarketSample | null = null;
    for (let i = from; i < samples.length && samples[i].t <= t; i++) at = samples[i];
    if (at?.gap) {
      tip = [`${f.clock(t)} UTC`, "No data: this book was not being received"];
    } else if (at) {
      tip = [`${f.clock(t)} UTC`];
      if (at.ask != null) tip.push(`Ask ${o.format(at.ask)}`);
      if (at.bid != null) {
        const bps = at.ask != null ? ` · ${(((at.ask - at.bid) / ((at.ask + at.bid) / 2)) * 1e4).toFixed(1)} bps` : "";
        tip.push(`Bid ${o.format(at.bid)}${bps}`);
      }
      const mid = at.bid != null && at.ask != null ? (at.bid + at.ask) / 2 : null;
      for (const key of fvColor.keys()) {
        const fv = at.fvs[key];
        const label = fvColor.size > 1 ? `FV ${f.strategyName(key)}` : "FV";
        if (fv == null) tip.push(`${label} invalid`);
        else tip.push(`${label} ${o.format(fv)}${mid ? ` · ${(((fv - mid) / mid) * 1e4 >= 0 ? "+" : "")}${(((fv - mid) / mid) * 1e4).toFixed(1)} bps` : ""}`);
      }
      const resting = spans.filter(s => s.start <= t && (s.end ?? t1) >= t);
      if (resting.length) tip.push(`Orders ${resting.map(s => `${s.side === "buy" ? "B" : "S"} ${o.format(s.price)}`).join(", ")}`);
      const near = Math.max(1000, (t1 - t0) * 0.015);
      const nearFills = fills.filter(fill => Math.abs(fill.t - t) <= near);
      if (nearFills.length) {
        tip.push(`Fills ${nearFills.map(fill => `${fill.side === "buy" ? "▲" : "▼"}${f.quantity(fill.quantity)}${fill.partial ? " (part)" : ""} @ ${o.format(fill.price)}`).join(", ")}`);
      }
    }
  }
  ctx.restore();

  // On its own price axis, the latest bid and ask sit in tags at the edge.
  const latest = samples[samples.length - 1];
  if (!aligned && latest) {
    const tags = [
      { v: latest.ask, fill: colors.ask },
      { v: latest.bid, fill: colors.bid },
    ].filter((tag): tag is { v: number; fill: string } => tag.v != null && Number.isFinite(tag.v));
    let previousY = -Infinity;
    for (const tag of tags) {
      // Ask first: it is the higher price, so it sits above.
      const y = Math.max(yOf(tag.v), previousY + 16);
      previousY = y;
      const x = pad.left + plotW + 2;
      ctx.fillStyle = tag.fill;
      ctx.beginPath();
      ctx.roundRect(x, y - 8, pad.right - 4, 16, 3);
      ctx.fill();
      ctx.fillStyle = colors.surface;
      ctx.fillText(o.format(tag.v), x + 4, y + 3.5);
    }
  }
  return tip;
}

export function MarketCanvas(props: Omit<DrawOptions, "hoverX"> & { label: string; className?: string }) {
  const wrap = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const [size, setSize] = useState({ width: 0, height: 0 });
  const [hoverX, setHoverX] = useState<number | null>(null);
  const [tip, setTip] = useState<string[] | null>(null);

  useEffect(() => {
    const element = wrap.current;
    if (!element) return;
    const measure = () => setSize({ width: element.clientWidth, height: element.clientHeight });
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  // Redrawn on every render: the parent re-renders on each book update and every second.
  useLayoutEffect(() => {
    if (!canvas.current || size.width < 10 || size.height < 10) return;
    const lines = draw(canvas.current, size.width, size.height, { ...props, hoverX });
    setTip(previous => (previous?.join("\n") === lines?.join("\n") ? previous : lines));
  });

  return (
    <div
      ref={wrap}
      className={props.className ?? "market-canvas"}
      onPointerMove={event => setHoverX(event.clientX - event.currentTarget.getBoundingClientRect().left)}
      onPointerLeave={() => setHoverX(null)}
    >
      <canvas ref={canvas} role="img" aria-label={props.label} style={{ width: size.width, height: size.height }} />
      {tip && hoverX != null ? (
        <div className="market-canvas__tip" style={{ left: hoverX > size.width / 2 ? undefined : hoverX + 12, right: hoverX > size.width / 2 ? size.width - hoverX + 12 : undefined }}>
          {tip.map((line, i) => <div key={i}>{line}</div>)}
        </div>
      ) : null}
    </div>
  );
}
