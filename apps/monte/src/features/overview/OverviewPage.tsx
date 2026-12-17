// The fleet at a glance: totals, what needs attention, and every strategy.
// Triage happens here; operating one strategy happens on its own page.

import { useState, type ReactNode } from "react";
import {
  useArrivals, Button, Card, CardHeader, DataTable, NativeSelect, EmptyState, FilterPill, Icon, IconButton, PageHeader, Popover, SearchField, Segmented, Select, Stat, StatGroup, StatusDot, Tag, cx, useAutoHeight, SectionLabel, moveRadioFocus,
  type Column,
} from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { feedProblems, telemetry } from "../../lib/health.ts";
import {
  countBySeverity, dataFrozen, dataNow, notConnected, now, setAcked, setHealthFilter, setInstrumentFilter, workspace, setPref, severityOf, shownBooks, state, strategyInstruments, tradedInstruments, ui, useTopics,
  STRATEGY_VIEWS, type StrategyView, type TableView,
} from "../../lib/store.ts";
import { parseMarket, quoteOf, sumByCurrency, venueName } from "../../lib/market.ts";
import type { Alert, Severity, Strategy } from "../../lib/types.ts";
import { backendLabel, checkStrategyCount, controlsEnabled } from "../../lib/api.ts";
import { connectionActions } from "../../app/connection.ts";
import { navigate, routeHref } from "../../app/router.ts";
import { LadderCard } from "../books/Ladder.tsx";
import { COLUMNS, VIEWS, VIEW_KEYS, VIEW_LABEL, firstDirection, strategiesIn, onChosenMarkets, sortedStrategies } from "../strategies/model.tsx";
import { MarketName } from "../assets/MarketIdentity.tsx";
import { ModeState, SEVERITY_ICON, SEVERITY_LABEL, SeverityDot, StrategyTitle, TelemetryLabel } from "../strategies/bits.tsx";
import { MODE_CHOICES, controlState, settableMode, useStrategyControl } from "../../app/controls.tsx";
import { addPanels } from "../markets/panels.ts";
import "./overview.css";

function fleetTotals() {
  const counts: Record<Severity, number> = { critical: 0, warning: 0, ok: 0 };
  let fills = 0;
  const pnl: { currency: string; amount: number | null }[] = [];
  const volume: { currency: string; amount: number | null }[] = [];
  const feeds = new Map<string, boolean>();
  let offline = 0;
  const at = dataNow();
  for (const s of state.strategies.values()) {
    counts[severityOf(s.strategy_id)] += 1;
    // The backend keeps a strategy that stopped reporting: its last numbers are
    // history, not part of the fleet now. Its alert still counts above.
    if (telemetry(s, at).state === "offline") {
      offline += 1;
      continue;
    }
    // Strategies quote in different currencies; amounts are only added up within one.
    const currency = quoteOf(tradedInstruments(s));
    pnl.push({ currency, amount: f.finite(s.pnl) });
    volume.push({ currency, amount: f.finite(s.fill_volume_quote) });
    fills += Number(s.fills) || 0;
    for (const feed of s.feeds ?? []) feeds.set(feed.instrument, (feeds.get(feed.instrument) ?? false) || feedProblems(feed).length > 0);
  }
  const badFeeds = Array.from(feeds.values()).filter(Boolean).length;
  return { counts, pnl: sumByCurrency(pnl), volume: sumByCurrency(volume), fills, feeds: feeds.size, badFeeds, offline, reporting: state.strategies.size - offline };
}

/** One amount per currency: a single figure when there is one, a short list when there are several. */
function PerCurrency({ totals, format, toned }: { totals: Map<string, number>; format: (v: number, currency: string) => string; toned?: boolean }) {
  if (totals.size === 0) return <>—</>;
  const entries = Array.from(totals);
  if (entries.length === 1) {
    const [currency, amount] = entries[0];
    return <span className={toned ? f.tone(amount) : undefined}>{format(amount, "")}{currency ? <span className="fleet-stats__unit"> {currency}</span> : null}</span>;
  }
  return (
    <span className="fleet-stats__multi">
      {entries.map(([currency, amount]) => (
        <span key={currency} className={toned ? f.tone(amount) : undefined}>
          {format(amount, "")}<span className="fleet-stats__unit"> {currency || "?"}</span>
        </span>
      ))}
    </span>
  );
}

function FleetStats() {
  const t = fleetTotals();
  const attention = t.counts.critical + t.counts.warning;
  // An empty snapshot cannot establish that the fleet has no alerts.
  const waiting = state.strategies.size === 0;
  const single = t.pnl.size === 1 ? Array.from(t.pnl.values())[0] : null;
  return (
    <Card className="fleet-stats">
      <StatGroup label="Fleet totals" min={160}>
        <Stat
          label="Net PnL"
          info="Each strategy's PnL, net of fees, added up per quote currency"
          value={<PerCurrency totals={t.pnl} format={v => f.signed(v, 2)} toned />}
          tone={single != null ? f.tone(single) : ""}
          sub={t.offline ? `${t.reporting} reporting · ${t.offline} offline not counted` : `${t.reporting} strategies`}
        />
        <Stat
          label="Needs attention"
          info="Strategies with at least one critical or warning alert not yet acknowledged"
          value={waiting ? "—" : attention}
          tone={waiting ? "" : t.counts.critical ? "critical" : attention ? "warning" : ""}
          sub={waiting ? state.connection.state === "live" ? "Waiting for strategies" : "Waiting for the backend"
            : <>{t.counts.critical} critical · {t.counts.warning} warning</>}
        />
        <Stat
          label="Feeds valid"
          info="Market data feeds the strategies read, counted once each"
          value={t.feeds ? <>{t.feeds - t.badFeeds}<span className="muted fleet-stats__of"> / {t.feeds}</span></> : "—"}
          tone={t.badFeeds ? "critical" : ""}
          sub={t.badFeeds ? `${t.badFeeds} invalid` : t.feeds ? "All books trusted" : "No feeds reported yet"}
        />
        <Stat label="Fills" value={t.reporting ? t.fills.toLocaleString("en-US") : "—"} sub={t.offline ? `This run · ${t.offline} offline not counted` : "This run"} />
        <Stat
          label="Volume"
          info="Quote amount filled this run, per quote currency"
          value={<PerCurrency totals={t.volume} format={v => f.compact(v)} />}
          sub={t.offline ? `Quote filled · ${t.offline} offline not counted` : "Quote filled"}
        />
      </StatGroup>
    </Card>
  );
}

/**
 * The mode, and with controls on, a menu to change it from the fleet view:
 * the same confirmation, and the same rules on old data, as anywhere else.
 */
function ModeCell({ strategy }: { strategy: Strategy }) {
  const control = useStrategyControl();
  if (!controlsEnabled) return <ModeState strategy={strategy} />;
  const gate = controlState(strategy);
  const current = settableMode(strategy.mode);
  const name = f.strategyName(strategy.strategy_id);
  return (
    <span className="mode-cell" onClick={event => event.stopPropagation()} onKeyDown={event => event.stopPropagation()}>
      <ModeState strategy={strategy} />
      {current === "Stopped" && gate.busy && gate.allows("Stopped")
        ? <Button size="sm" variant="danger" onClick={() => void control.setMode(strategy, "Stopped")}>Stop</Button>
        : <NativeSelect
        className="mode-cell__select"
        label={`Change mode of ${name}`}
        tip={gate.reason || undefined}
        value={current}
        disabled={!gate.allows("Stopped") && !gate.allows("Normal")}
        onChange={mode => { void control.setMode(strategy, mode); }}
        options={MODE_CHOICES.map(choice => ({ value: choice.mode, label: choice.label, disabled: choice.mode !== current && !gate.allows(choice.mode) }))}
      />}
    </span>
  );
}

/** Opens the markets a strategy trades and reads on the Markets page. */
function LadderButton({ strategy }: { strategy: Strategy }) {
  const instruments = strategyInstruments(strategy);
  if (!instruments.length) return null;
  const open = instruments.every(i => workspace().some(panel => panel.instrument === i));
  const name = f.strategyName(strategy.strategy_id);
  return (
    <IconButton
      icon="markets"
      size="sm"
      variant="ghost"
      className={cx("ladder-button", open && "is-open")}
      label={open ? `Show the instruments of ${name}` : `Open the ${instruments.length} ${f.plural(instruments.length, "instrument")} of ${name}`}
      onClick={event => {
        event.stopPropagation();
        addPanels(instruments);
        navigate({ page: "markets" });
      }}
    />
  );
}

function AlertRow({ alert, fresh }: { alert: Alert; fresh: boolean }) {
  return (
    <li className={cx("alert-item", fresh && "is-new", alert.acked && "alert-item--acked")}>
      <button type="button" className={`alert-row alert-row--${alert.severity}`} onClick={() => navigate({ page: "strategy", id: alert.strategyId })}>
        {/* Acknowledged keeps its severity's shape, in grey: a check would read as healthy. */}
        <span className="alert-row__icon"><Icon name={SEVERITY_ICON[alert.severity]} size={16} /></span>
        <span className="alert-row__title">{alert.title}</span>
        <span className="alert-row__source">{f.strategyName(alert.strategyId)}</span>
        <span className="alert-row__detail" data-tip={alert.detail}>{alert.detail}</span>
        <span className="alert-row__age">{[alert.acked ? "Acknowledged" : "", alert.since ? `for ${f.duration(now() - alert.since)}` : ""].filter(Boolean).join(" · ")}</span>
        <Icon name="chevronRight" size={14} className="alert-row__go" />
      </button>
      <IconButton
        icon={alert.acked ? "undo" : "check"}
        size="sm"
        variant="ghost"
        className="alert-item__ack"
        label={alert.acked ? "Count this alert again" : "Acknowledge: stop counting it until it changes"}
        onClick={() => setAcked(alert, !alert.acked)}
      />
    </li>
  );
}

function AlertsCard() {
  useTopics("alerts");
  const fresh = useArrivals(state.alerts.map(a => a.key));
  const [showAcked, setShowAcked] = useState(false);
  // The card eases to its new height, so the table below glides when alerts come and go.
  const listBox = useAutoHeight();
  const alerts = state.alerts;
  const open = alerts.filter(a => !a.acked);
  const acked = alerts.length - open.length;
  // Acknowledged alerts fold into one line, so open ones get the room.
  const listed = showAcked ? alerts : open;
  // No data is not the same as nothing wrong: say which it is.
  const noData = state.connection.lastEventMs == null || state.strategies.size === 0;
  const frozen = dataFrozen();
  const critical = open.filter(a => a.severity === "critical").length;
  const summary: ReactNode[] = [];
  if (open.length) summary.push(`${open.length} ${f.plural(open.length, "alert")}${critical ? `, ${critical} critical` : ""}`);
  if (acked) summary.push(`${acked} acknowledged`);
  return (
    <Card flush className="alerts-card" aria-labelledby="alerts-title">
      <CardHeader
        id="alerts-title"
        title="Alerts"
        subtitle={summary.length ? summary.join(" · ") : noData ? "Waiting for strategy data" : frozen ? "None when the data froze" : "All clear"}
      />
      <div ref={listBox}>
      <ul className="alert-list">
        {open.length === 0 ? (
          noData ? (
            <EmptyState as="li" size="inline" tone="unknown" icon="info" className="alert-list__clear" title="Waiting for strategy data to evaluate alerts" />
          ) : (
            <EmptyState
              as="li"
              size="inline"
              tone={frozen || acked ? "unknown" : "ok"}
              icon={frozen || acked ? "info" : "check"}
              className={cx("alert-list__clear", acked > 0 && "alert-list__clear--short")}
              title={acked ? "All current alerts acknowledged" : frozen ? "No open alerts when data froze" : "Nothing needs attention"}
            />
          )
        ) : null}
        {listed.map(alert => <AlertRow key={alert.key} alert={alert} fresh={fresh.has(alert.key)} />)}
        {acked ? (
          <li className="alert-list__fold">
            <Button size="sm" variant="ghost" icon={showAcked ? "chevronUp" : "chevronDown"} aria-expanded={showAcked} onClick={() => setShowAcked(!showAcked)}>
              {showAcked ? "Hide acknowledged" : `${acked} acknowledged`}
            </Button>
          </li>
        ) : null}
      </ul>
      </div>
    </Card>
  );
}

/**
 * One "Filter" control for the table: health and instruments. The button
 * counts the filters that are on and a cross clears them all; inside, health
 * is one choice and instruments are a checklist, each instrument counting the
 * strategies in the current view that trade it.
 */
function StrategyFilter({ shown, counts, total }: { shown: StrategyView; counts: Record<Severity, number>; total: number }) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const chosen = ui.instrumentFilter;
  const health = ui.healthFilter;
  const strategies = strategiesIn(shown);
  const all = Array.from(new Set([
    ...Array.from(state.strategies.values()).flatMap(s => tradedInstruments(s)),
    ...(chosen ?? []),
  ])).sort((a, b) => a.localeCompare(b, undefined, { numeric: true }));
  const needle = query.trim().toLowerCase();
  const options = all.filter(instrument => !needle || instrument.toLowerCase().includes(needle));
  const active = (health ? 1 : 0) + (chosen ? 1 : 0);
  const summary = [
    health ? SEVERITY_LABEL[health] : null,
    chosen == null ? null : chosen.size === 1 ? parseMarket([...chosen][0]).pair : `${chosen.size} instruments`,
  ].filter(Boolean).join(" · ");
  const toggle = (instrument: string, on: boolean) => {
    const next = new Set(chosen ?? all);
    if (on) next.add(instrument);
    else next.delete(instrument);
    setInstrumentFilter(next.size === all.length && all.every(i => next.has(i)) ? null : next);
  };
  const clear = () => { setHealthFilter(null); setInstrumentFilter(null); };
  const trigger = (
    <span className="strategy-filter__trigger">
      <FilterPill pressed={active > 0} onClick={() => setOpen(!open)} title={summary || "Filter by health or instrument"} count={active || undefined}>
        <Icon name="sliders" size={14} />
        {summary || "Filter"}
      </FilterPill>
      {active ? <IconButton icon="close" size="sm" variant="ghost" label="Clear filters" onClick={clear} /> : null}
    </span>
  );
  const healths: (Severity | null)[] = [null, "critical", "warning", "ok"];
  return (
    <Popover open={open} onClose={() => { setOpen(false); setQuery(""); }} label="Filter strategies" trigger={trigger} align="end">
      <div className="instrument-filter strategy-filter">
        <div className="strategy-filter__section">
          <SectionLabel>Health</SectionLabel>
          <div className="strategy-filter__health" role="radiogroup" aria-label="Health" onKeyDown={event => { const radio = moveRadioFocus(event); radio?.click(); }}>
            {healths.map(key => (
              <button
                key={key ?? "all"}
                type="button"
                className="strategy-filter__choice"
                role="radio"
                aria-checked={health === key}
                tabIndex={health === key ? 0 : -1}
                onClick={() => setHealthFilter(key)}
              >
                {key ? <StatusDot tone={key} /> : null}
                <span className="strategy-filter__label">{key ? SEVERITY_LABEL[key] : "Any"}</span>
                <span className="instrument-filter__count">{key ? counts[key] : total}</span>
              </button>
            ))}
          </div>
        </div>
        <div className="strategy-filter__section" role="group" aria-label="Instruments">
          <SectionLabel>Instruments</SectionLabel>
          <SearchField value={query} onChange={setQuery} placeholder="Search instruments" aria-label="Search instruments" />
          <div className="instrument-filter__bulk">
            <Button size="sm" variant="ghost" onClick={() => setInstrumentFilter(new Set())}>Deselect all</Button>
            <Button size="sm" variant="ghost" onClick={() => setInstrumentFilter(null)}>Select all</Button>
          </div>
          <div className="instrument-filter__list">
            {options.length === 0 ? <EmptyState size="inline" title="No instruments match" /> : null}
            {options.map(instrument => {
              const count = strategies.filter(s => tradedInstruments(s).includes(instrument)).length;
              return (
                <div key={instrument} className="instrument-filter__option">
                  <label>
                    <input type="checkbox" checked={chosen == null || chosen.has(instrument)} onChange={event => toggle(instrument, event.target.checked)} />
                    <MarketName instrument={instrument} size="sm" />
                    <span className="instrument-filter__venue">{venueName(parseMarket(instrument).venue)}</span>
                    <span className="instrument-filter__count">{count}</span>
                  </label>
                  <Button size="sm" variant="ghost" className="instrument-filter__only" aria-label={`Only ${instrument}`} onClick={() => setInstrumentFilter(new Set([instrument]))}>Only</Button>
                </div>
              );
            })}
          </div>
        </div>
      </div>
    </Popover>
  );
}

function EmptyStream() {
  const [result, setResult] = useState<number | "idle" | "checking" | null>("idle");
  const mismatch = typeof result === "number" && result > 0;
  const check = async () => {
    if (mismatch) {
      connectionActions.retryNow();
      setResult("idle");
      return;
    }
    setResult("checking");
    setResult(await checkStrategyCount());
  };
  return (
    <EmptyState icon="pulse" title="No strategies in the stream" action={
      <Button size="sm" variant="secondary" disabled={result === "checking"} onClick={check}>
        {mismatch ? "Reconnect stream" : result === "checking" ? "Checking…" : "Check backend"}
      </Button>
    }>
      <span role="status">
        {result === null ? "Could not read a valid snapshot. Check the connection and try again."
          : result === 0 ? "The backend also returned zero strategies. Verify the destination, strategy publishers and viewer subscriptions."
          : mismatch ? `The backend returned ${result} ${f.plural(result, "strategy", "strategies")}. Reconnect to request a fresh snapshot.`
          : "The backend is connected. Check its current strategy count against this stream."}
      </span>
    </EmptyState>
  );
}

function StrategiesCard() {
  useTopics("status", state.prefs.tableView === "risk" ? "books" : "strategies");
  const { prefs } = state;
  // A filter or another list changes the row count: the table eases to it.
  const tableBox = useAutoHeight();
  const filter = ui.healthFilter;
  const view = VIEWS[prefs.tableView] ?? VIEWS.overview;
  const shown = prefs.strategyView;
  const rows = sortedStrategies(filter, shown, ui.instrumentFilter);
  const mixedQuotes = new Set(Array.from(state.strategies.values()).map(s => quoteOf(tradedInstruments(s)))).size > 1;
  const listed = strategiesIn(shown).filter(s => onChosenMarkets(s));
  const counts = countBySeverity(listed);
  const viewCounts = Object.fromEntries(STRATEGY_VIEWS.map(v => [v, ui.instrumentFilter
    ? strategiesIn(v).filter(s => onChosenMarkets(s)).length : strategiesIn(v).length])) as Record<StrategyView, number>;
  const hidden = state.strategies.size - listed.length;

  const columns: Column<Strategy>[] = [
    { key: "severity", header: <span className="sr-only">Severity</span>, sortable: true, restingDir: 1, title: "Sort by severity", width: 20, render: s => <SeverityDot severity={severityOf(s.strategy_id)} /> },
    { key: "name", header: "Strategy", sortable: true, render: s => <StrategyTitle strategy={s} markets={tradedInstruments(s)} link /> },
    { key: "telemetry", header: "Status", sortable: true, render: s => <TelemetryLabel strategy={s} /> },
    { key: "mode", header: "Mode", sortable: true, render: s => <ModeCell strategy={s} /> },
    {
      key: "pnl", header: "PnL", title: "Net of fees, in the strategy's quote currency", sortable: true, align: "right",
      // With several quote currencies in the fleet, each figure says which it is in.
      render: s => {
        const unit = mixedQuotes ? quoteOf(tradedInstruments(s)) : "";
        return <span className={`pnl-cell ${f.tone(s.pnl)}`}>{f.signed(s.pnl, 2)}{unit ? <span className="pnl-cell__unit"> {unit}</span> : null}</span>;
      },
    },
    ...view.columns.map(key => {
      const column = COLUMNS[key];
      return { key, header: column.label, title: column.title, sortable: true, align: column.align ?? "left", render: column.render } satisfies Column<Strategy>;
    }),
    { key: "ladder", header: <span className="sr-only">Ladders</span>, width: 40, align: "right", render: s => <LadderButton strategy={s} /> },
  ];

  const onSort = (key: string) => {
    const sort = prefs.sort;
    setPref("sort", { key, dir: sort.key === key ? (sort.dir === 1 ? -1 : 1) : firstDirection(key) });
  };

  return (
    <Card flush aria-labelledby="strategies-title">
      <CardHeader
        id="strategies-title"
        title="Strategies"
        actions={
          <>
            <Segmented<StrategyView>
              label="Show strategies"
              value={shown}
              onChange={value => setPref("strategyView", value)}
              options={STRATEGY_VIEWS.map(v => ({ value: v, label: <>{VIEW_LABEL[v].label} <span className="subtle">{viewCounts[v]}</span></>, title: VIEW_LABEL[v].hint }))}
            />
            <StrategyFilter shown={shown} counts={counts} total={listed.length} />
            <Select<TableView>
              label="Columns"
              value={prefs.tableView}
              onChange={value => setPref("tableView", value)}
              options={VIEW_KEYS.map((key, i) => ({ value: key, label: VIEWS[key].label, hint: VIEWS[key].hint, shortcut: String(i + 1) }))}
            />
          </>
        }
      />
      <div ref={tableBox}>
      <DataTable
        label="Strategies"
        columns={columns}
        rows={rows}
        rowKey={s => s.strategy_id}
        sort={prefs.sort}
        onSort={onSort}
        selectedKey={prefs.selected}
        onRowClick={s => navigate({ page: "strategy", id: s.strategy_id })}
        className="strategies-table"
        empty={
          state.strategies.size === 0
            ? notConnected()
              ? <EmptyState icon="pulse" title="Cannot reach the backend">Nothing has arrived from {backendLabel} yet. The console keeps trying; strategies appear as soon as it answers.</EmptyState>
              : state.connection.lastEventMs == null
                ? <EmptyState icon="pulse" title={`Connecting to ${backendLabel}…`}>Strategies appear as soon as it answers.</EmptyState>
                : state.connection.state === "live" ? <EmptyStream key={state.connectionEpoch} />
                  : <EmptyState icon="pulse" title="Waiting for the backend to reconnect" />
            : shown !== "all" && state.connection.state !== "live"
              ? <EmptyState icon="pulse" title="Waiting for live data" action={<Button size="sm" onClick={() => setPref("strategyView", "all")}>Show all</Button>}>
                  Open All to see the last reported status of each strategy.
                </EmptyState>
            : <EmptyState icon="check" title={`No ${filter ? SEVERITY_LABEL[filter].toLowerCase() : ""} strategies ${shown === "all" ? "" : VIEW_LABEL[shown].label.toLowerCase()}`.replace(/\s+/g, " ").trim()}>
                {ui.instrumentFilter ? "Other instruments are filtered out. " : null}
                {hidden ? `${hidden} more under All${ui.instrumentFilter ? " instruments" : ""}.` : null}
              </EmptyState>
        }
      />
      </div>
    </Card>
  );
}

/** Levels per side in the overview's books: enough to read the touch and our quotes. */
const OVERVIEW_LEVELS = 6;

/**
 * The selected strategy's traded books under the table, so the fleet and one
 * strategy's market are on one screen. Folds away to its header.
 */
function SelectedBooks() {
  useTopics("prefs", "strategies", "books", "tick");
  const box = useAutoHeight();
  const open = state.prefs.overviewBooks;
  const id = state.prefs.selected;
  const strategy = id ? state.strategies.get(id) : undefined;
  // The books chosen on the strategy's page: by default its traded ones.
  const instruments = shownBooks(strategy);
  const traded = new Set(tradedInstruments(strategy));
  const choices = sortedStrategies(null);
  const picker = choices.length ? (
    <Select<string>
      label="Strategy"
      value={strategy?.strategy_id ?? ""}
      onChange={value => setPref("selected", value)}
      options={choices.map(s => ({ value: s.strategy_id, label: f.strategyName(s.strategy_id) }))}
    />
  ) : null;
  const toggle = (
    <IconButton
      icon={open ? "chevronUp" : "chevronDown"}
      label={open ? "Hide books" : "Show books"}
      shortcut="b"
      aria-expanded={open}
      aria-controls="overview-books-body"
      onClick={() => setPref("overviewBooks", !open)}
    />
  );
  return (
    <Card flush className="overview-books" aria-labelledby="overview-books-title">
      <CardHeader
        id="overview-books-title"
        title="Books"
        subtitle={strategy ? <a href={routeHref({ page: "strategy", id: strategy.strategy_id })}>Open strategy</a> : "No strategy selected"}
        actions={<>{open ? picker : null}{toggle}</>}
      />
      <div ref={box} id="overview-books-body">
        {open ? (
          <div key={id ?? "none"} className="motion-enter overview-books__body">
            {!strategy ? (
              <EmptyState icon="book" title="Pick a strategy">Choose one above, or move through the table with j and k: its books open here.</EmptyState>
            ) : instruments.length ? (
              <div className="ladder-grid overview-books__grid">
                {instruments.map(instrument => (
                  <LadderCard key={instrument} instrument={instrument} strategyId={strategy.strategy_id} levels={OVERVIEW_LEVELS} role={traded.has(instrument) ? "traded" : "reference"} />
                ))}
              </div>
            ) : (
              <EmptyState icon="book" title={tradedInstruments(strategy).length ? "No books shown" : "This strategy reports no traded instrument"}>{tradedInstruments(strategy).length ? "Choose them on the strategy's page." : null}</EmptyState>
            )}
          </div>
        ) : <div />}
      </div>
    </Card>
  );
}

export function OverviewPage() {
  useTopics("strategies", "alerts", "tick", "prefs");
  const instruments = new Set(Array.from(state.strategies.values()).flatMap(s => strategyInstruments(s)));
  return (
    <div className="page">
      <PageHeader
        title="Overview"
        subtitle={
          <>
            <span>{state.strategies.size} strateg{state.strategies.size === 1 ? "y" : "ies"}</span>
            <span className="dot-sep" />
            <span>{instruments.size} {f.plural(instruments.size, "instrument")}</span>
            <span className="dot-sep" />
            <Tag outline>{backendLabel}</Tag>
          </>
        }
      />
      <div className="overview">
        <FleetStats />
        <AlertsCard />
        <StrategiesCard />
        <SelectedBooks />
      </div>
    </div>
  );
}
