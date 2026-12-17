import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Card, Notice, CardHeader, Legend, ScrollRow, Segmented, TimeChart, cx, type Series } from "../../ds/index.ts";
import { HorizonChart } from "./HorizonChart.tsx";
import { netMarkouts } from "../../lib/health.ts";
import * as f from "../../lib/format.ts";
import { setPref, state } from "../../lib/store.ts";
import { useSortable } from "../../app/sortable.tsx";

import { RANGES } from "./ranges.ts";

const DEFAULT_HORIZONS = [0, 1, 2, 4, 8, 16];
const RAMP_STEPS = 6;
const DRAWDOWN_PX = 64;
const DRAWDOWN_LABEL_PX = 16;

const PERFORMANCE_CARDS = ["pnl", "markout", "horizon"];
const PERFORMANCE_LABEL: Record<string, string> = { pnl: "PnL", markout: "Cumulative markout", horizon: "Markout by horizon" };

/**
 * Horizons are ordered, so they share one hue from faint (at the fill) to
 * strong (the longest), the same in every chart that shows them.
 */
function horizonColor(index: number, count: number) {
  const step = count <= 1 ? RAMP_STEPS : Math.round((index * (RAMP_STEPS - 1)) / (count - 1)) + 1;
  return `var(--horizon-${step})`;
}

const horizonLabel = (seconds: number) => (seconds === 0 ? "Fill" : `${seconds}s`);

function historyPoints(strategyId: string) {
  const history = state.history.get(strategyId);
  if (!history?.points?.length) return { points: [], horizons: [] as number[] };
  const range = state.prefs.chartRange;
  const last = Number(history.points[history.points.length - 1].timestamp_ns) / 1e6;
  const from = range ? last - range : -Infinity;
  const points = history.points.map(p => ({ ...p, t: Number(p.timestamp_ns) / 1e6 })).filter(p => p.t >= from);
  return { points, horizons: history.horizons_seconds ?? [] };
}

/**
 * A chart that takes the height its cell is given (in the mosaic, the
 * height of the two cards beside it). The chart sits on top of the cell
 * rather than inside its flow, so it never makes the cell taller.
 */
function FillHeight({ min, children }: { min: number; children: (height: number) => ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);
  const [height, setHeight] = useState(min);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => setHeight(Math.max(min, Math.floor(el.clientHeight)));
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [min]);
  return (
    <div className="fill-height" ref={ref} style={{ minHeight: min }}>
      <div className="fill-height__inner">{children(height)}</div>
    </div>
  );
}

export function PerformanceTab({ strategyId }: { strategyId: string }) {
  const { points, horizons: historyHorizons } = historyPoints(strategyId);
  const [hoverT, setHoverT] = useState<number | null>(null);
  const [focus, setFocus] = useState<string | null>(null);
  const strategy = state.strategies.get(strategyId);
  const net = netMarkouts(strategy);
  // One list of horizons for both markout charts, so a horizon keeps its color.
  const horizons = historyHorizons.length
    ? historyHorizons
    : net.size ? Array.from(net.keys()).sort((a, b) => a - b) : DEFAULT_HORIZONS;
  const colorOf = (seconds: number) => horizonColor(Math.max(0, horizons.indexOf(seconds)), horizons.length);

  const pnl = points.map(p => ({ t: p.t, v: Number(p.pnl) }));
  // Drawn below zero; a point without a valid mark is a gap, not a drawdown of 0.
  const drawdown = points.map(p => {
    const d = f.finite(p.drawdown);
    return { t: p.t, v: d == null ? NaN : -Math.max(0, d) };
  });
  // Drawdown is measured from the high water mark, so the mark is PnL plus drawdown.
  const hwm = points.map((p, i) => ({ t: p.t, v: pnl[i].v - drawdown[i].v }));
  const last = pnl[pnl.length - 1]?.v;
  // Figures as the rest of the console shows them: drawdown as a size, not negative.
  const lastHwm = hwm[hwm.length - 1]?.v;
  const lastDrawdown = -(drawdown[drawdown.length - 1]?.v ?? NaN);
  const worstDrawdown = -drawdown.reduce((worst, p) => (Number.isFinite(p.v) ? Math.min(worst, p.v) : worst), 0);

  const range = (
    <Segmented label="Time range" value={state.prefs.chartRange} onChange={value => setPref("chartRange", value)} options={RANGES} />
  );
  const noFills = strategy?.fills != null && Number(strategy.fills) === 0;
  const markoutSeries: Series[] = noFills ? [] : historyHorizons.map((h, i) => ({
    key: `h${h}`,
    label: horizonLabel(h),
    color: colorOf(h),
    points: points.map(p => ({ t: p.t, v: Number(p.markouts?.[i]) })),
  }));
  const horizonPoints = horizons.map(h => ({ key: `h${h}`, label: horizonLabel(h), color: colorOf(h), value: net.get(h) ?? null }));
  // One precision for every horizon, so the figures line up: fewer decimals for bigger numbers.
  const biggest = Math.max(0, ...horizonPoints.map(p => Math.abs(p.value ?? 0)));
  const horizonDecimals = biggest >= 100 ? 0 : biggest >= 10 ? 1 : 2;
  const money = (v: number) => f.signed(v, 2);

  const pnlCharts = (height: number) => (
    <div className="pnl-stack">
      <TimeChart
        label="PnL against its high water mark"
        height={Math.max(144, height - DRAWDOWN_PX - DRAWDOWN_LABEL_PX - 8)}
        format={money}
        baseline={0}
        hideTime
        hoverT={hoverT}
        onHover={setHoverT}
        series={[
          { key: "pnl", label: "PnL", color: "var(--color-pos)", points: pnl, signed: true, tag: true },
          { key: "hwm", label: "High water", color: "var(--color-text-subtle)", points: hwm, dashed: true },
        ]}
        empty="PnL history appears after the strategy has run for a few seconds"
      />
      {pnl.length > 1 ? (
        <div className="pnl-stack__drawdown">
          <span className="pnl-stack__label">Drawdown</span>
          <TimeChart
            label="Drawdown from the high water mark"
            height={DRAWDOWN_PX}
            format={money}
            baseline={0}
            compact
            hoverT={hoverT}
            onHover={setHoverT}
            series={[{ key: "drawdown", label: "Drawdown", color: "var(--color-neg)", points: drawdown, area: true }]}
          />
        </div>
      ) : null}
    </div>
  );
  // The first card takes the big slot (left, as tall as the other two);
  // dropping a card on another
  // trades their slots, and each takes the size of the slot it is in.
  const sortable = useSortable("performance", PERFORMANCE_CARDS, { label: id => PERFORMANCE_LABEL[id], swap: true });
  const fill = (main: boolean) => main;

  const pnlCard = (main: boolean) => (
    <Card flush className={cx("performance__pnl", fill(main) && "performance__main")}>
      <CardHeader
        title="PnL"
        subtitle={last != null ? <span className={f.tone(last)}>{f.signed(last, 2)}</span> : null}
        actions={range}
        reorder={sortable.reorder("pnl")}
      />
      <div className={cx("chart-pad", fill(main) && "chart-pad--fill")}>
        {pnl.length > 1 ? (
          <ScrollRow as="dl" className="pnl-figures">
            <div><dt>High water</dt><dd>{f.fixed(lastHwm, 2)}</dd></div>
            <div><dt>Drawdown</dt><dd>{f.fixed(lastDrawdown, 2)}</dd></div>
            <div><dt>Worst drawdown in range</dt><dd>{f.fixed(worstDrawdown, 2)}</dd></div>
          </ScrollRow>
        ) : null}
        {fill(main) ? <FillHeight min={300}>{pnlCharts}</FillHeight> : pnlCharts(230)}
        <Legend items={[
          // Half and half: the line is green above zero and red below.
          { label: "PnL", color: "linear-gradient(90deg, var(--color-pos) 50%, var(--color-neg) 50%)", kind: "line" },
          { label: "High water", color: "var(--color-text-subtle)", kind: "dashed" },
          { label: "Drawdown", color: "var(--color-neg)", kind: "band" },
        ]} />
      </div>
    </Card>
  );
  const markoutChart = (height: number) => (
    <TimeChart
      label="Cumulative markout by horizon"
      height={height}
      format={money}
      baseline={0}
      series={markoutSeries}
      emphasis={focus}
      empty="Markouts appear after the first fills"
    />
  );
  const markoutCard = (main: boolean) => (
    <Card flush className={cx("performance__markout", fill(main) && "performance__main")}>
      <CardHeader title="Cumulative markout" subtitle="Net of fees" reorder={sortable.reorder("markout")} />
      <div className={cx("chart-pad", fill(main) && "chart-pad--fill")}>
        {fill(main) ? <FillHeight min={260}>{markoutChart}</FillHeight> : markoutChart(170)}
        {markoutSeries.length ? <Legend
          items={markoutSeries.map(s => ({ key: s.key, label: s.label, color: s.color, kind: "line" }))}
          active={focus}
          onHover={setFocus}
        /> : null}
      </div>
    </Card>
  );
  const horizonChart = (height: number) => (
    <HorizonChart
      label="Net markout at each horizon after the fill"
      height={height}
      format={v => f.signed(v, horizonDecimals)}
      points={horizonPoints}
      active={focus}
      onHover={setFocus}
    />
  );
  const horizonCard = (main: boolean) => (
    <Card flush className={cx("performance__horizon", fill(main) && "performance__main")}>
      <CardHeader title="Markout by horizon" subtitle="This run, net of fees" reorder={sortable.reorder("horizon")} />
      <div className={cx("chart-pad", fill(main) && "chart-pad--fill")}>
        {fill(main) ? <FillHeight min={260}>{horizonChart}</FillHeight> : horizonChart(190)}
      </div>
    </Card>
  );
  const cards: Record<string, (main: boolean) => ReactNode> = { pnl: pnlCard, markout: markoutCard, horizon: horizonCard };
  return (
    <div className="performance">
      {state.historyErrors.has(strategyId)
        ? <Notice live tone="warning">History unavailable. Charts may be incomplete. Retrying automatically.</Notice>
        : !state.history.has(strategyId) ? <p role="status">Loading strategy history…</p> : null}
      <div ref={sortable.container} className="performance__cards">
        {sortable.order.map((id, index) => <div key={id} {...sortable.slot()}>{cards[id](index === 0)}</div>)}
      </div>
      {sortable.live}
      <p className="footnote">Markouts are marked to the strategy's PnL mark. Good for watching this run; not comparable with research markouts, which use the microprice.</p>
    </div>
  );
}
