// Every simulation the backend can read, a card per run and a row per case,
// judged by the same figures side by side: what it made, how far it fell,
// how much it traded and how. Picking cases (a row, or its box) compares
// them above the list; the arrow at a row's end opens it. Nothing here is
// live: the page says so, and nothing on it can act.

import { useEffect, useState, type CSSProperties } from "react";
import {
  Button, Card, CardHeader, DataTable, EmptyState, Icon, IconButton, Legend, Notice, PageHeader, Segmented, Sparkline, Tag, TimeChart, cx,
  prefersReducedMotion, useToast, type Column, type Series, type ToastFn,
} from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import {
  COMPARE_LIMIT, caseById, caseFigures, compareColor, compareDashed, quoted, setCompare, setCompareView, sinceStart, toggleCompare, useSimView,
  type CaseFigures, type CompareView,
} from "../../lib/simulations.ts";
import { dayLabel } from "../../lib/timeTicks.ts";
import type { SimulationCase, SimulationDetail, SimulationRun } from "../../lib/types.ts";
import { backendLabel } from "../../lib/api.ts";
import { navigate, routeHref } from "../../app/router.ts";
import { MarketName } from "../assets/MarketIdentity.tsx";
import { loadDetail, reloadList, useListReload, useSimulationList, useSimulations } from "./data.ts";
import "./simulations.css";

const MS_PER_NS = 1e-6;
/** Boxes that pulse while nothing is picked: enough to show the gesture. */
const PULSING = 3;

/** "01 Dec → 08 Dec", or one day when the run fits in it. */
export function windowLabel(startNs: number, endNs: number): string {
  const from = dayLabel(startNs * MS_PER_NS);
  const to = dayLabel(endNs * MS_PER_NS - 1);
  return from === to ? from : `${from} → ${to}`;
}

/** "USDC", "USDC and ETH", "USDC, ETH and BTC". */
function listOf(words: string[]): string {
  return words.length < 2 ? words.join("") : `${words.slice(0, -1).join(", ")} and ${words[words.length - 1]}`;
}

/** The message when a fifth case is asked for: the four chosen stay. */
export const COMPARE_FULL = `Already comparing ${COMPARE_LIMIT}: remove one first`;

/** Ticks or unticks a case, saying so when a fifth is refused. */
export function toggleOrSay(id: string, toast: ToastFn) {
  if (!toggleCompare(id)) toast(COMPARE_FULL, "info");
}

/** A compared case's mark: its colour as a line, dashed for the fourth. */
function CaseSwatch({ id }: { id: string }) {
  return (
    <span
      className={cx("ds-swatch", compareDashed(id) ? "ds-swatch--dashed" : "ds-swatch--line", "sims__swatch")}
      style={{ "--swatch": compareColor(id) } as CSSProperties}
      aria-hidden="true"
    />
  );
}

/** A case's row: its figures worked out once per render. */
interface Row { sim: SimulationCase; fig: CaseFigures }

function columns(run: SimulationRun, chosen: string[], pulse: Map<string, number>, toast: ToastFn): Column<Row>[] {
  const gas = run.cases.some(sim => sim.summary?.gas_quote != null);
  const full = chosen.length >= COMPARE_LIMIT;
  return [
    {
      key: "pick",
      header: <span className="sr-only">Compare</span>,
      width: 44,
      render: ({ sim }) => {
        const on = chosen.includes(sim.id);
        const order = pulse.get(sim.id);
        return (
          // The row ticks it too; the box is there for the keyboard and to show the state.
          // Full, it stays focusable (aria-disabled, not disabled): its tip is reachable, and a press says why.
          <span className="sims__pick" onClick={event => event.stopPropagation()}>
            <input
              type="checkbox"
              className={cx(order != null && "sims__pulse")}
              style={order != null ? ({ "--pulse-order": order } as CSSProperties) : undefined}
              checked={on}
              aria-disabled={!on && full ? true : undefined}
              aria-label={`Compare ${sim.name}`}
              data-tip={!on && full ? `Up to ${COMPARE_LIMIT} at once` : undefined}
              onChange={() => toggleOrSay(sim.id, toast)}
            />
            {on ? <CaseSwatch id={sim.id} /> : null}
          </span>
        );
      },
    },
    {
      key: "case",
      header: "Case",
      render: ({ sim }) => (
        <span className="sims__case">
          {/* The way in, as a link: the row itself picks the case for comparing. */}
          <a className="sims__name" href={routeHref({ page: "simulations", id: sim.id })} onClick={event => event.stopPropagation()}>{sim.name}</a>
          {sim.strategy ? <span className="muted">{sim.strategy}</span> : null}
        </span>
      ),
    },
    {
      key: "market",
      header: "Instrument",
      render: ({ sim }) => sim.instruments.length === 1
        ? <MarketName instrument={sim.instruments[0]} size="sm" />
        : <span className="muted">{sim.instruments.length} instruments</span>,
    },
    {
      key: "trend",
      header: "Over the run",
      render: ({ sim, fig }) => <Sparkline values={sim.pnl_trend ?? []} width={112} height={24} baseline={0} tone={f.tone(fig.pnl)} />,
    },
    { key: "pnl", header: "PnL", align: "right", title: "Net of fees, marked to the fair value at the end", render: ({ fig }) => <span className={f.tone(fig.pnl)}>{quoted(fig.pnl, fig.quote)}</span> },
    ...(gas ? [{ key: "net", header: "After gas", align: "right" as const, title: "PnL less the gas the spec counted", render: ({ fig }: Row) => <span className={f.tone(fig.net)}>{quoted(fig.net, fig.quote)}</span> }] : []),
    { key: "dd", header: "Max drawdown", align: "right", title: "The deepest fall from the high water mark", render: ({ fig }) => drawdownIn(fig.maxDrawdown, fig.quote) },
    { key: "fills", header: "Fills", align: "right", render: ({ fig }) => fig.fills.toLocaleString("en-US") },
    { key: "volume", header: "Volume", align: "right", title: "Quote amount filled", render: ({ fig }) => f.money(fig.volume, fig.quote) },
    { key: "passive", header: "Passive", align: "right", title: "Share of the volume that rested on the book", render: ({ fig }) => f.percent(fig.passiveShare, 0) },
    { key: "rejects", header: "Rejects", align: "right", title: "Share of submits the venue refused", render: ({ fig }) => f.percent(fig.rejectRate, 1) },
    { key: "exposure", header: "Max position", align: "right", title: "The furthest from flat, either side", render: ({ fig }) => f.compact(fig.maxExposure) },
    {
      key: "open",
      header: <span className="sr-only">Open</span>,
      width: 52,
      render: ({ sim }) => (
        // Pinned to the table's right edge, over the figures when the row scrolls.
        <span className="sims__open" onClick={event => event.stopPropagation()}>
          <IconButton morph variant="ghost" size="sm" icon="chevronRight" label={`Open ${sim.name}`} onClick={() => navigate({ page: "simulations", id: sim.id })} />
        </span>
      ),
    },
  ];
}

function RunCard({ run, chosen, pulse }: { run: SimulationRun; chosen: string[]; pulse: Map<string, number> }) {
  const toast = useToast();
  const rows = run.cases.map(sim => ({ sim, fig: caseFigures(sim) }));
  const created = run.created_unix_ms ? f.age(Date.now() - run.created_unix_ms) : null;
  const picked = new Set(chosen);
  return (
    <Card flush aria-labelledby={`run-${run.id}`}>
      <CardHeader
        id={`run-${run.id}`}
        title={run.id}
        subtitle={
          <span className="sims__meta">
            <span>{windowLabel(run.start_ns, run.end_ns)}</span>
            <span className="dot-sep" />
            <span>{run.cases.length} {f.plural(run.cases.length, "case")}</span>
            {run.spec ? <><span className="dot-sep" /><code className="sims__spec">{run.spec}</code></> : null}
            {created ? <><span className="dot-sep" /><span>Written {created}</span></> : null}
          </span>
        }
      />
      <DataTable
        label={`Cases of ${run.id}`}
        columns={columns(run, chosen, pulse, toast)}
        rows={rows}
        rowKey={row => row.sim.id}
        selectedKeys={picked}
        onRowClick={row => toggleOrSay(row.sim.id, toast)}
        className="sims__table"
      />
    </Card>
  );
}

/** A figure compared across cases; `better` says which way wins, 0 when neither does. */
interface Metric {
  label: string;
  info?: string;
  value: (fig: CaseFigures) => number | null;
  show: (v: number | null, fig: CaseFigures) => string;
  better: 1 | -1 | 0;
  toned?: boolean;
  /** An amount in the case's quote currency: not comparable across currencies. */
  money?: boolean;
}

/** A drawdown is an amount too, unsigned: "12.40 USDC". */
function drawdownIn(value: number | null, quote: string): string {
  const text = f.fixed(value, 2);
  return value == null || !quote ? text : `${text} ${quote}`;
}

const METRICS: Metric[] = [
  { label: "PnL", value: fig => fig.pnl, show: (v, fig) => quoted(v, fig.quote), better: 1, toned: true, money: true },
  { label: "After gas", value: fig => (fig.gas == null ? null : fig.net), show: (v, fig) => quoted(v, fig.quote), better: 1, toned: true, money: true },
  { label: "Max drawdown", value: fig => fig.maxDrawdown, show: (v, fig) => drawdownIn(v, fig.quote), better: -1, money: true },
  { label: "PnL per drawdown", info: "PnL over the deepest fall: how much was made for the pain taken", value: fig => (fig.pnl != null && fig.maxDrawdown ? fig.pnl / fig.maxDrawdown : null), show: v => f.fixed(v, 2), better: 1, toned: true },
  { label: "Fills", value: fig => fig.fills, show: v => (v == null ? "—" : v.toLocaleString("en-US")), better: 0 },
  { label: "Volume", value: fig => fig.volume, show: (v, fig) => f.money(v, fig.quote), better: 0, money: true },
  { label: "Passive", value: fig => fig.passiveShare, show: v => f.percent(v, 0), better: 0 },
  { label: "Rejects", value: fig => fig.rejectRate, show: v => f.percent(v, 1), better: -1 },
  { label: "Max position", value: fig => fig.maxExposure, show: v => f.compact(v), better: -1 },
];

/**
 * The winning value of a metric, when more than one case has it and one way
 * is better. A case that never filled wins nothing: its zero drawdown and
 * zero rejects are the absence of trading, not good trading. Amounts in
 * different currencies have no winner.
 */
function bestOf(metric: Metric, cases: CaseFigures[], mixed: boolean): number | null {
  if (!metric.better || (metric.money && mixed)) return null;
  const known = cases.filter(fig => fig.fills > 0).map(metric.value).filter((v): v is number => v != null);
  return known.length > 1 ? (metric.better > 0 ? Math.max(...known) : Math.min(...known)) : null;
}

function MetricLabel({ metric }: { metric: Metric }) {
  return metric.info ? <span className="ds-term" data-tip={metric.info} tabIndex={0}>{metric.label}</span> : <>{metric.label}</>;
}

/** The figure itself: the best of a row in bold, not in a colour, since colour already names the case. */
function MetricValue({ metric, value, fig, best }: { metric: Metric; value: number | null; fig: CaseFigures; best: number | null }) {
  const text = metric.show(value, fig);
  const tone = metric.toned ? f.tone(value) : undefined;
  return best != null && value === best && fig.fills > 0
    ? <b className={tone} data-tip="Best of these">{text}<span className="sr-only"> (best)</span></b>
    : <span className={tone}>{text}</span>;
}

interface FiguresProps {
  cases: SimulationCase[];
  figures: Map<string, CaseFigures>;
  metrics: Metric[];
  /** The cases quote in more than one currency. */
  mixed: boolean;
  onFocus: (id: string | null) => void;
}

function FiguresTable({ cases, figures, metrics, mixed, onFocus }: FiguresProps) {
  const tableColumns: Column<Metric>[] = [
    { key: "metric", header: <span className="sr-only">Figure</span>, render: metric => <MetricLabel metric={metric} /> },
    ...cases.map(sim => ({
      key: sim.id,
      header: (
        <span className="sims__compare-head" onPointerEnter={() => onFocus(sim.id)} onPointerLeave={() => onFocus(null)}>
          <CaseSwatch id={sim.id} />
          {sim.name}
        </span>
      ),
      align: "right" as const,
      render: (metric: Metric) => {
        const fig = figures.get(sim.id)!;
        const best = bestOf(metric, cases.map(other => figures.get(other.id)!), mixed);
        return <MetricValue metric={metric} value={metric.value(fig)} fig={fig} best={best} />;
      },
    })),
  ];
  return <DataTable label="Figures of the compared cases" columns={tableColumns} rows={metrics} rowKey={metric => metric.label} dense className="sims__figures-table" />;
}

/**
 * The same figures as bars, a tile per figure: sizes read at a glance. A
 * figure with values on both sides of zero is drawn from a centre line.
 * Amounts in different currencies get no bars: one scale would compare them.
 */
function FiguresBars({ cases, figures, metrics, mixed, onFocus }: FiguresProps) {
  return (
    <div className="sims__bars" role="list" aria-label="Figures of the compared cases">
      {metrics.map(metric => {
        const values = cases.map(sim => metric.value(figures.get(sim.id)!));
        const unscaled = Boolean(metric.money && mixed);
        const scale = Math.max(0, ...values.map(v => Math.abs(v ?? 0)));
        const signed = values.some(v => v != null && v < 0);
        const best = bestOf(metric, cases.map(sim => figures.get(sim.id)!), mixed);
        return (
          <section key={metric.label} className="sims__bar-tile" role="listitem" aria-label={metric.label}>
            <h3 className="sims__bar-title"><MetricLabel metric={metric} /></h3>
            {cases.map((sim, i) => {
              const value = values[i];
              const share = scale && value != null ? Math.abs(value) / scale : 0;
              const style = {
                "--bar": compareColor(sim.id),
                "--bar-share": share,
              } as CSSProperties;
              return (
                <div
                  key={sim.id}
                  className={cx("sims__bar", signed && "sims__bar--signed", value != null && value < 0 && "sims__bar--neg", !value && "sims__bar--none", compareDashed(sim.id) && "sims__bar--hatched")}
                  style={style}
                  onPointerEnter={() => onFocus(sim.id)}
                  onPointerLeave={() => onFocus(null)}
                >
                  <span className="sims__bar-name">{sim.name}</span>
                  {unscaled
                    ? <span className="sims__bar-track sims__bar-track--none" aria-hidden="true" />
                    : <span className="sims__bar-track" aria-hidden="true"><span className="sims__bar-fill" /></span>}
                  <span className="sims__bar-value"><MetricValue metric={metric} value={value} fig={figures.get(sim.id)!} best={best} /></span>
                </div>
              );
            })}
          </section>
        );
      })}
    </div>
  );
}

/**
 * PnL curves on one clock: each case's own when they share a window. When
 * they do not, each is laid from its own start and the time is time since
 * then: a shifted clock would print times at which nothing happened.
 */
function compareSeries(cases: SimulationCase[], details: Map<string, SimulationDetail>, failed: Set<string>) {
  const fromStart = new Set(cases.map(sim => sim.start_ns)).size > 1;
  const series: Series[] = cases.map(sim => {
    const shift = fromStart ? -sim.start_ns * MS_PER_NS : 0;
    return {
      key: sim.id,
      label: failed.has(sim.id) ? `${sim.name} · could not load` : sim.name,
      color: compareColor(sim.id),
      dashed: compareDashed(sim.id),
      points: (details.get(sim.id)?.states ?? []).map(s => ({ t: s.timestamp_ns * MS_PER_NS + shift, v: s.pnl })),
    };
  });
  return { series, fromStart };
}

const FIGURE_VIEWS: { value: CompareView; label: string }[] = [
  { value: "table", label: "Table" },
  { value: "bars", label: "Bars" },
];

function CompareCard({ ids, runs, figuresView }: { ids: string[]; runs: SimulationRun[]; figuresView: CompareView }) {
  const [focus, setFocus] = useState<string | null>(null);
  const cases = ids.map(id => caseById(runs, id)).filter((sim): sim is SimulationCase => sim != null);
  const caseIds = cases.map(sim => sim.id);
  const loaded = useSimulations(caseIds);
  // Asked for once per case: a failure waits for its Retry, not for the next render.
  const idsKey = caseIds.join(",");
  useEffect(() => { for (const id of idsKey.split(",")) if (id) loadDetail(id); }, [idsKey]);
  const details = new Map<string, SimulationDetail>();
  const failed = new Set<string>();
  for (const [id, entry] of loaded) {
    if (entry.status === "ready") details.set(id, entry.data);
    else if (entry.status === "error") failed.add(id);
  }
  const figures = new Map(cases.map(sim => [sim.id, caseFigures(sim)]));
  const { series, fromStart } = compareSeries(cases, details, failed);
  const waiting = cases.some(sim => loaded.get(sim.id)?.status === "loading");
  const metrics = METRICS.filter(metric => cases.some(sim => metric.value(figures.get(sim.id)!) != null));
  const Figures = figuresView === "bars" ? FiguresBars : FiguresTable;
  const quotes = Array.from(new Set(cases.map(sim => figures.get(sim.id)!.quote).filter(Boolean)));
  const mixed = quotes.length > 1;
  // One currency: the readout carries it. Several: each amount stays bare, and the notice says why.
  const format = (v: number) => quoted(v, mixed ? "" : quotes[0] ?? "");
  const failedCases = cases.filter(sim => failed.has(sim.id));
  const retry = () => { for (const sim of failedCases) loadDetail(sim.id, true); };

  return (
    <Card flush className="sims__compare" id="sims-compare" tabIndex={-1} aria-labelledby="sims-compare-title">
      <CardHeader
        id="sims-compare-title"
        title="Compare"
        subtitle={`${cases.length} cases${fromStart ? " · each from its own start" : ""}`}
        actions={
          <>
            <Segmented label="Figures as" value={figuresView} onChange={setCompareView} options={FIGURE_VIEWS} />
            <Button size="sm" variant="ghost" onClick={() => setCompare([])}>Clear</Button>
          </>
        }
      />
      <div className="sims__compare-body">
        {mixed ? <Notice tone="warning">These cases quote in {listOf(quotes)}: amounts are not comparable.</Notice> : null}
        <div className="sims__compare-chart">
          <TimeChart
            label="PnL of the compared cases"
            height={240}
            format={format}
            formatTime={fromStart ? sinceStart : undefined}
            formatTipTime={fromStart ? t => `${sinceStart(t)} from the start` : undefined}
            baseline={0}
            series={series}
            emphasis={focus}
            empty={waiting ? "Loading the cases' PnL…"
              : failedCases.length === cases.length ? <span>Could not load these cases · <Button size="sm" variant="ghost" onClick={retry}>Retry</Button></span>
              : "No PnL in these cases"}
          />
          <Legend
            items={series.map(s => ({ key: s.key, label: s.label, color: s.color, kind: s.dashed ? "dashed" as const : "line" as const }))}
            active={focus}
            onHover={setFocus}
          />
          {failedCases.length && failedCases.length < cases.length ? (
            <p className="sims__failed">
              {listOf(failedCases.map(sim => sim.name))} could not load
              <span className="dot-sep" />
              <Button size="sm" variant="ghost" onClick={retry}>Retry</Button>
            </p>
          ) : null}
        </div>
        {/* Keyed by view: the other layout fades in rather than snapping. */}
        <div key={figuresView} className="motion-enter">
          <Figures cases={cases} figures={figures} metrics={metrics} mixed={mixed} onFocus={setFocus} />
        </div>
      </div>
    </Card>
  );
}

/**
 * Floats at the foot of the list: how to compare while nothing is picked,
 * then what is picked and the way to it.
 */
function CompareDock({ chosen }: { chosen: string[] }) {
  const count = chosen.length;
  const show = () => {
    const card = document.getElementById("sims-compare");
    card?.scrollIntoView({ behavior: prefersReducedMotion() ? "auto" : "smooth", block: "start" });
    card?.focus({ preventScroll: true });
  };
  return (
    <div className="sims__dock">
      <div className={cx("sims__dock-bar", count === 0 && "sims__dock-bar--hint")} role="status">
        {count === 0 ? (
          <>
            <Icon name="flask" size={16} />
            <span>Pick two or more cases to compare them</span>
          </>
        ) : (
          <>
            <span className="sims__dock-swatches" aria-hidden="true">{chosen.map(id => <CaseSwatch key={id} id={id} />)}</span>
            <span>
              {count === 1 ? "Pick one more to compare"
                : count >= COMPARE_LIMIT ? `Comparing ${count}, the most at once`
                : `Comparing ${count} cases`}
            </span>
            {count >= 2 ? <Button size="sm" variant="secondary" onClick={show}>Show</Button> : null}
            <Button size="sm" variant="ghost" onClick={() => setCompare([])}>Clear</Button>
          </>
        )}
      </div>
    </div>
  );
}

export function SimulationsPage() {
  const list = useSimulationList();
  const reload = useListReload();
  const { compare, compareView } = useSimView();
  // Asked again each time the page opens: a run may have finished since.
  useEffect(() => { void reloadList(); }, []);
  const runs = list.status === "ready" ? list.data.runs : [];
  const cases = runs.flatMap(run => run.cases);
  const chosen = compare.filter(id => caseById(runs, id));
  // While nothing is picked, the first boxes pulse a few times, one after another.
  const pulse = new Map<string, number>(chosen.length ? [] : cases.slice(0, PULSING).map((sim, i) => [sim.id, i]));
  // A comparison that appears is not scrolled to: the page stays where the
  // ticking happened, and the dock's Show goes to it.

  let body;
  if (list.status === "loading") {
    body = <EmptyState icon="flask" title="Reading simulations…" />;
  } else if (list.status === "unsupported") {
    body = (
      <EmptyState icon="flask" title="This backend serves no simulations">
        {backendLabel} does not read simulation results. Point it at the folder <code>strategy_simulation</code> writes to, and runs appear here.
      </EmptyState>
    );
  } else if (list.status === "error") {
    body = (
      <EmptyState icon="alert" title="Could not read the simulations" action={<Button busy={reload.busy} onClick={() => void reloadList()}>Try again</Button>}>
        {list.message}
      </EmptyState>
    );
  } else if (!runs.length) {
    body = (
      <EmptyState icon="flask" title="No simulations yet">
        Run <code>strategy_simulation &lt;spec&gt;</code> with summary and states outputs; each case appears here when it is written.
      </EmptyState>
    );
  } else {
    body = (
      <>
        {reload.staleError ? (
          <Notice tone="warning" live>
            Could not reload: {reload.staleError}.{reload.loadedAt != null ? ` Showing the list from ${f.clock(reload.loadedAt, false)} UTC.` : " Showing the list read before."}
          </Notice>
        ) : null}
        {chosen.length >= 2 ? <CompareCard ids={chosen} runs={runs} figuresView={compareView} /> : null}
        {runs.map(run => <RunCard key={run.id} run={run} chosen={chosen} pulse={pulse} />)}
        {cases.length >= 2 ? <CompareDock chosen={chosen} /> : null}
      </>
    );
  }

  return (
    <div className="page">
      <PageHeader
        title="Simulations"
        subtitle={
          <>
            <Tag outline>Not live</Tag>
            {list.status === "ready" ? (
              <>
                <span>{runs.length} {f.plural(runs.length, "run")}</span>
                <span className="dot-sep" />
                <span>{cases.length} {f.plural(cases.length, "case")}</span>
                {list.data.root ? <><span className="dot-sep" /><code className="sims__spec">{list.data.root}</code></> : null}
              </>
            ) : null}
          </>
        }
        actions={list.status === "ready" ? <Button variant="ghost" busy={reload.busy} onClick={() => void reloadList()}>Reload</Button> : null}
      />
      <div className="sims">{body}</div>
    </div>
  );
}
