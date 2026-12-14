// A strategy's key figures in three layouts: a compact strip for the page
// header, a card of stats with trends, and a list for the side panel.

import type { CSSProperties } from "react";
import { Meter, Sparkline, cx } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { drawdownLevel, netMarkouts } from "../../lib/health.ts";
import { onlyPosition, state, tradedInstruments } from "../../lib/store.ts";
import { parseMarket, quoteOf } from "../../lib/market.ts";
import { statusAsOf } from "../strategies/bits.tsx";
import type { Strategy } from "../../lib/types.ts";
import "./stats.css";

/**
 * The four figures that say how a run is going: what it made, how far it is
 * from its limits, what it holds, and whether its fills are good. Activity
 * (fill count, volume) rides under the markout; rejects and errors raise
 * alerts and live in the execution view.
 */
function figures(strategy: Strategy) {
  const id = strategy.strategy_id;
  const samples = state.samples.get(id) ?? [];
  const history = state.history.get(id);
  const points = history?.points ?? [];
  const pnlSeries = points.length > 1 ? points.slice(-240).map(p => Number(p.pnl)) : samples.map(s => s.pnl);
  const mo16Index = (history?.horizons_seconds ?? []).indexOf(16);
  const mo = netMarkouts(strategy).get(16);
  const drawdown = f.finite(strategy.drawdown);
  const reduce = f.finite(strategy.drawdown_reduce);
  const shutdown = f.finite(strategy.drawdown_shutdown);
  const level = drawdownLevel(strategy);
  const fills = Number(strategy.fills) || 0;
  const submits = Number(strategy.submit_actions_sent) || 0;
  const positions = strategy.positions ?? [];
  const position = onlyPosition(strategy);
  const quote = quoteOf(tradedInstruments(strategy));
  // Positions are never added across instruments: a start only reads for one.
  const startSub = positions.length === 1 ? `Started at ${f.compact(positions[0].starting_position)}` : "Per instrument in the side panel";
  const tone = level === "ok" ? "" as const : level;
  return [
    {
      key: "pnl", label: "PnL", info: `Net of fees, in ${quote || "quote currency"}, marked to the strategy's PnL mark`,
      value: f.signed(strategy.pnl, 2), unit: f.finite(strategy.pnl) == null ? "" : quote, tone: f.tone(strategy.pnl),
      sub: `High water ${f.fixed(strategy.high_water_mark, 2)}${strategy.pnl_mark_valid === false ? " · mark invalid" : ""}`,
      trend: <Sparkline values={pnlSeries} width={120} height={22} baseline={0} tone={f.tone(strategy.pnl)} />,
    },
    {
      key: "drawdown", label: "Drawdown", info: "Distance below the high water mark. Reduce mode starts at the first limit, shutdown at the second.",
      value: drawdown == null ? "—" : f.fixed(drawdown, 2), unit: drawdown == null ? "" : quote, tone,
      sub: `Reduce ${f.limit(reduce)} · Stop ${f.limit(shutdown)}${drawdown == null ? " · mark invalid" : ""}`,
      trend: (
        <Meter
          value={shutdown && drawdown != null ? Math.max(0, drawdown) / shutdown : null}
          mark={shutdown && reduce ? reduce / shutdown : null}
          tone={tone}
          label={`Drawdown ${drawdown == null ? "unknown" : f.fixed(drawdown, 2)}; shutdown ${f.limit(shutdown)}; reduce ${f.limit(reduce)}`}
        />
      ),
    },
    {
      key: "position", label: "Position", info: positions.map(p => `${p.instrument}: ${p.position}`).join("\n") || "No positions",
      value: position != null ? f.compact(position) : `${positions.length || "No"} ${f.plural(positions.length, "instrument")}`,
      unit: position != null ? parseMarket(positions[0].instrument).base : "", tone: "" as const, sub: startSub,
      trend: <Sparkline values={samples.map(s => s.position)} width={120} height={22} tone="accent" />,
    },
    {
      key: "mo16", label: "Markout 16s", info: `Net of fees (${f.fixed(strategy.markouts?.[0]?.fee_quote, 2)} so far). Marked to the strategy's PnL mark: use it to watch this run, not to compare strategies.\n${submits ? f.percent(fills / submits, 1) : "—"} of orders filled`,
      value: f.signed(mo, 2), unit: mo == null ? "" : quote, tone: f.tone(mo), sub: !fills ? "No fills yet" : `${fills.toLocaleString("en-US")} fills · ${f.money(strategy.fill_volume_quote, quote)}`,
      trend: <Sparkline values={points.slice(-240).map(p => Number(p.markouts?.[mo16Index]))} width={120} height={22} baseline={0} tone={f.tone(mo)} />,
    },
  ];
}

const toneClass = (tone: string) => (tone === "warning" ? "warning-text" : tone === "critical" ? "critical-text" : tone);

/** Header layout: one quiet line of figures; detail is in the tooltip. */
export function StatsStrip({ strategy, omit = [] }: { strategy: Strategy; omit?: string[] }) {
  const items = figures(strategy).filter(item => !omit.includes(item.key));
  // Gone quiet: the last figures stay, muted, each saying when they are from;
  // their usual line moves to the tip.
  const asOf = statusAsOf(strategy);
  return (
    <dl className={cx("stats-strip", asOf && "stats-strip--stale")} aria-label="Key figures" style={{ "--stats-cols": items.length } as CSSProperties}>
      {items.map(item => (
        // Focusable when it has more to say than shows: the keyboard reaches its tip too.
        <div key={item.key} className="stats-strip__item" data-tip={[item.info, item.sub].filter(Boolean).join("\n")} tabIndex={item.info ? 0 : undefined}>
          <dt>{item.label}</dt>
          <dd className={toneClass(item.tone)}>
            {item.value}
            {item.unit ? <span className="stats-strip__unit">{item.unit}</span> : null}
          </dd>
          {/* Drawdown keeps its limits in words under the meter: they are not on screen anywhere else with the panel folded. */}
          {item.key === "drawdown" ? <div className="stats-strip__meter">{item.trend}</div> : null}
          <span className="stats-strip__sub">{asOf ?? item.sub}</span>
        </div>
      ))}
    </dl>
  );
}
