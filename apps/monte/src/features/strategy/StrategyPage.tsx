// One strategy, to operate it: its books first (where its orders rest against
// the market), then its figures, charts, orders, log and controls.

import {
  Badge, Button, EmptyState, IconButton, PageHeader, Popover, SectionLabel, Stepper, Tabs, animateLayout, holdHeight, useAutoHeight, type TabItem,
} from "../../ds/index.ts";
import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { arrange, moved } from "../../lib/layout.ts";
import * as f from "../../lib/format.ts";
import { telemetry } from "../../lib/health.ts";
import {
  LEVELS, dataFrozen, dataNow, now, setBookShown, setPref, severityOf, shownBooks, state, strategyInstruments, tradedInstruments, useTopics, type StrategyTab,
} from "../../lib/store.ts";
import { parseMarket, venueName } from "../../lib/market.ts";
import { MarketName } from "../assets/MarketIdentity.tsx";
import type { Strategy } from "../../lib/types.ts";
import { navigate } from "../../app/router.ts";
import { canPopOut, popOut } from "../../app/popout.ts";
import { LadderCard, toggleExpanded } from "../books/Ladder.tsx";
import { ModeState, SeverityDot, TelemetryLabel, statusClock } from "../strategies/bits.tsx";
import { sortedStrategies } from "../strategies/model.tsx";
import { StatsStrip } from "./StrategyStats.tsx";
import { PerformanceTab } from "./PerformanceTab.tsx";
import { OrdersTab } from "./OrdersTab.tsx";
import { LogTab } from "./LogTab.tsx";
import { ControlsTab } from "./ControlsTab.tsx";
import { AlertDock } from "./AlertSlot.tsx";
import { MarketChart } from "./MarketChart.tsx";
import { openSection } from "./openSection.ts";
import { useSortable } from "../../app/sortable.tsx";
import "./strategy.css";

export const STRATEGY_TABS: { value: StrategyTab; label: string }[] = [
  { value: "performance", label: "Performance" },
  { value: "orders", label: "Orders" },
  { value: "log", label: "Log" },
  { value: "controls", label: "Controls" },
];


/** The strategies previous / next walks through: the table as the overview shows it. */
function walkOrder() {
  // The view the operator chose, not the overview's health filter, which is not on screen here.
  return sortedStrategies(null, state.prefs.strategyView);
}

/** The strategy `step` places away in table order, for previous / next. */
export function neighbour(id: string, step: number): string | null {
  const list = walkOrder();
  if (!list.length) return null;
  const index = list.findIndex(s => s.strategy_id === id);
  return list[Math.min(list.length - 1, Math.max(0, index < 0 ? 0 : index + step))].strategy_id;
}

/**
 * Which of the strategy's books are on screen: its traded ones, and any of
 * the references it values them from. Only books on screen are streamed.
 */
function BookChooser({ strategy, shown }: { strategy: Strategy; shown: string[] }) {
  const [open, setOpen] = useState(false);
  const traded = tradedInstruments(strategy);
  const references = strategyInstruments(strategy).filter(instrument => !traded.includes(instrument));
  const option = (instrument: string) => (
    <label key={instrument} className="book-chooser__option">
      <input type="checkbox" checked={shown.includes(instrument)} onChange={event => setBookShown(strategy, instrument, event.target.checked)} />
      <MarketName instrument={instrument} size="sm" />
      <span className="book-chooser__venue">{venueName(parseMarket(instrument).venue)}</span>
    </label>
  );
  const trigger = (
    <Button size="sm" variant="ghost" icon="book" data-tip="Choose the books shown here: only those are streamed" onClick={() => setOpen(!open)}>
      {shown.length} of {traded.length + references.length}
    </Button>
  );
  return (
    <Popover open={open} onClose={() => setOpen(false)} label="Books shown" trigger={trigger} align="end">
      <div className="book-chooser">
        <div role="group" aria-label="Traded">
          <SectionLabel>Traded</SectionLabel>
          {traded.map(option)}
        </div>
        {references.length ? (
          <div role="group" aria-label="References">
            <SectionLabel>References</SectionLabel>
            {references.map(option)}
          </div>
        ) : null}
      </div>
    </Popover>
  );
}

/** A strategy's books, every one the same width, in the order they were dragged into. */
function Books({ strategy, move }: { strategy: Strategy; move?: ReactNode }) {
  useTopics("books", "prefs", "tick");
  const traded = new Set(tradedInstruments(strategy));
  const all = strategyInstruments(strategy);
  const instruments = shownBooks(strategy);
  const references = instruments.filter(instrument => !traded.has(instrument)).length;
  const sortable = useSortable(`books:${strategy.strategy_id}`, instruments, { label: instrument => instrument });
  const subtitle = `${instruments.length - references} traded · ${references} ${references === 1 ? "reference" : "references"}`;
  const stepper = <Stepper label="Levels" value={state.prefs.bookLevels} min={LEVELS.min} max={LEVELS.max} onChange={value => setPref("bookLevels", value)} />;
  const stop = (event: { stopPropagation: () => void }) => event.stopPropagation();
  const grid = (
    <div ref={sortable.container} className="ladder-grid books">
      {all.length === 0 ? <EmptyState icon="book" title="This strategy reports no instruments" /> : null}
      {all.length > 0 && instruments.length === 0 ? (
        <EmptyState icon="book" title="No books shown">Choose the ones to show from {all.length} of this strategy's.</EmptyState>
      ) : null}
      {sortable.order.map(instrument => (
        <div key={instrument} {...sortable.slot()}>
          <LadderCard
            instrument={instrument}
            strategyId={strategy.strategy_id}
            levels={state.prefs.bookLevels}
            role={traded.has(instrument) ? "traded" : "reference"}
            expanded={state.prefs.expanded.includes(instrument)}
            onToggleChart={() => toggleExpanded(instrument)}
            reorder={instruments.length > 1 ? sortable.reorder(instrument) : undefined}
            actions={(
              <IconButton
                size="sm"
                variant="ghost"
                icon="close"
                label={`Hide ${parseMarket(instrument).pair || instrument}`}
                onClick={() => setBookShown(strategy, instrument, false)}
                onPointerDown={stop}
              />
            )}
          />
        </div>
      ))}
      {sortable.live}
    </div>
  );
  return (
    <section className="books-flat" aria-labelledby="books-title">
      <header className="books-flat__head">
        <h2 id="books-title">Books</h2>
        <span className="muted">{subtitle}</span>
        <span className="books-flat__actions">{all.length ? <BookChooser strategy={strategy} shown={instruments} /> : null}{stepper}{move}</span>
      </header>
      {grid}
    </section>
  );
}

/** The tabbed group: performance, orders, log and controls. */
function SectionTabs({ strategy, move }: { strategy: Strategy; move?: ReactNode }) {
  const id = strategy.strategy_id;
  const tab = state.prefs.strategyTab;
  const unread = state.unreadErrors.get(id) ?? 0;
  const panelBox = useAutoHeight();
  const tabs: TabItem<StrategyTab>[] = STRATEGY_TABS.map(item => ({
    ...item,
    badge: item.value === "log" && unread ? <Badge title={`${unread} unread errors`}>{unread}</Badge> : undefined,
  }));
  return (
    <section className="strategy__sections" aria-label="Strategy sections">
      <div className="strategy__tabs-bar">
        <Tabs label="Strategy sections" items={tabs} value={tab} onChange={value => { holdHeight(panelBox.current); setPref("strategyTab", value); }} />
        {move}
      </div>
      <div className="strategy__tab" role="tabpanel" id="strategy-section" tabIndex={-1} aria-label={STRATEGY_TABS.find(item => item.value === tab)?.label as string | undefined} ref={panelBox}>
        {/* Keyed by tab: the new section fades in while the box eases to its height. */}
        <div key={tab} className="motion-enter">
          {tab === "performance" ? <PerformanceTab strategyId={id} /> : null}
          {tab === "orders" ? <OrdersTab strategy={strategy} /> : null}
          {tab === "log" ? <LogTab strategyId={id} /> : null}
          {tab === "controls" ? <ControlsTab strategy={strategy} /> : null}
        </div>
      </div>
    </section>
  );
}

const SECTION_LABEL: Record<string, string> = { market: "Price chart", books: "Books", tabs: "Tabs" };

const SECTIONS = ["market", "books", "tabs"];

/**
 * The page's sections, in the order the operator put them. Whole sections
 * move with a pair of arrows in their headers rather than by dragging: three
 * tall blocks are awkward to drag past one another, and a step at a time is
 * all that three need.
 */
function Sections({ strategy }: { strategy: Strategy }) {
  const stack = useRef<HTMLDivElement>(null);
  const [message, setMessage] = useState("");
  /** The arrow to keep focus on once the sections have moved. */
  const refocus = useRef<{ id: string; dir: "up" | "down" } | null>(null);
  const order = arrange(state.prefs.layouts.strategy, SECTIONS);
  const move = (id: string, dir: "up" | "down") => {
    const from = order.indexOf(id);
    const to = dir === "up" ? from - 1 : from + 1;
    if (to < 0 || to >= order.length) return;
    refocus.current = { id, dir };
    animateLayout([stack.current]);
    setPref("layouts", { ...state.prefs.layouts, strategy: moved(order, from, to, false) });
    setMessage(`${SECTION_LABEL[id]} moved to ${to + 1} of ${order.length}`);
  };
  useLayoutEffect(() => {
    const want = refocus.current;
    if (!want) return;
    refocus.current = null;
    const button = (dir: string) => stack.current?.querySelector<HTMLButtonElement>(`[data-move="${want.id}:${dir}"]`);
    // At the top or the bottom the arrow just pressed is off: its twin takes focus.
    const target = button(want.dir);
    (target && !target.disabled ? target : button(want.dir === "up" ? "down" : "up"))?.focus();
  });
  const arrows = (id: string) => {
    const index = order.indexOf(id);
    const name = SECTION_LABEL[id] ?? id;
    return (
      <span className="section-move">
        <IconButton variant="ghost" size="sm" icon="chevronUp" label={`Move ${name.toLowerCase()} up`} data-move={`${id}:up`} disabled={index === 0} onClick={() => move(id, "up")} />
        <IconButton variant="ghost" size="sm" icon="chevronDown" label={`Move ${name.toLowerCase()} down`} data-move={`${id}:down`} disabled={index === order.length - 1} onClick={() => move(id, "down")} />
      </span>
    );
  };
  return (
    <div ref={stack} className="strategy__stack">
      {order.map(id => (
        <div key={id} className="ds-slot" data-section={id}>
          {id === "market" ? <MarketChart strategy={strategy} move={arrows(id)} /> : null}
          {id === "books" ? <Books strategy={strategy} move={arrows(id)} /> : null}
          {id === "tabs" ? <SectionTabs strategy={strategy} move={arrows(id)} /> : null}
        </div>
      ))}
      <div className="sr-only" aria-live="polite">{message}</div>
    </div>
  );
}

/**
 * When the run started, if known. The console knows it exactly only when it
 * saw the new session start; otherwise the backend's history begins when the
 * backend first saw the run, so the run is at least that old.
 */
function runStart(strategyId: string): { at: number; exact: boolean } | null {
  const restarted = state.restarts.get(strategyId);
  if (restarted != null) return { at: restarted, exact: true };
  const first = state.history.get(strategyId)?.points?.[0];
  return first ? { at: Number(first.timestamp_ns) / 1e6, exact: false } : null;
}

export function StrategyPage({ id }: { id: string }) {
  useTopics("strategies", "alerts", "tick", "prefs", "history");
  const strategy = state.strategies.get(id);
  if (!strategy) {
    return (
      <div className="page">
        <EmptyState
          icon="strategy"
          title={state.strategies.size ? `No strategy called ${f.strategyName(id)}` : "Waiting for strategies…"}
          action={<Button onClick={() => navigate({ page: "overview" })}>Back to overview</Button>}
        >
          {state.strategies.size ? "It may have stopped publishing its status." : null}
        </EmptyState>
      </div>
    );
  }
  const tele = telemetry(strategy, dataNow());
  const start = runStart(id);
  const prev = neighbour(id, -1);
  const next = neighbour(id, 1);
  const goPrev = () => prev && navigate({ page: "strategy", id: prev });
  const goNext = () => next && navigate({ page: "strategy", id: next });
  // With the side panel open, risk and position live there; the strip keeps the rest.
  const railOpen = !state.prefs.railCollapsed;
  const omit = railOpen ? ["drawdown", "position"] : [];

  // With the side panel folded, the worst alert floats at the foot of the
  // page, over the content: nothing in the page moves when one fires.
  const alertsInline = state.prefs.railCollapsed;
  return (
    <div className="page page--strategy">
      <PageHeader
        compact
        title={
          <>
            <SeverityDot severity={severityOf(id)} />
            {f.strategyName(id)}
          </>
        }
        subtitle={
          <>
            <TelemetryLabel strategy={strategy} />
            <ModeState strategy={strategy} />
            {/* Frozen, the age would stop at the last update and look current: the time says what it is. */}
            <span>{tele.ageMs == null ? "Status never received" : dataFrozen() ? `Status as of ${statusClock(strategy) ?? "—"}` : `Status ${f.age(tele.ageMs)}`}</span>
            {start ? <span data-tip={start.exact ? undefined : "Counted from when the backend first saw this run"} tabIndex={start.exact ? undefined : 0}>{start.exact ? "Running for" : "Up for at least"} {f.duration(now() - start.at)}</span> : null}
          </>
        }
        actions={
          <>
            <IconButton morph icon="chevronUp" label="Previous strategy" shortcut="k" disabled={!prev || prev === id} onClick={goPrev} />
            <IconButton morph icon="chevronDown" label="Next strategy" shortcut="j" disabled={!next || next === id} onClick={goNext} />
            {canPopOut ? <IconButton variant="ghost" icon="popout" label="Open in a new window" shortcut="mod+n" onClick={() => popOut({ page: "strategy", id })} /> : null}
            <Button variant="ghost" icon="sliders" data-tip="Mode, limits and high water" data-kbd="c" onClick={() => openSection("controls")}>Controls</Button>
          </>
        }
      />
      <StatsStrip strategy={strategy} omit={omit} />
      <div className="strategy-layout">
        <div className="strategy">
          <Sections strategy={strategy} />
        </div>
      </div>
      {alertsInline ? <AlertDock strategyId={id} /> : null}
    </div>
  );
}
