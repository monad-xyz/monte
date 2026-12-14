// The side panel: what an operator glances at while reading the books.
// Alerts, risk against the limits, position by market, mode, our latest fills.

import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { clamp01, riskInk } from "../strategies/riskInk.ts";
import { Badge, Button, FeedList, HoldButton, Icon, IconButton, Meter, ResizeHandle, RollingText, Segmented, StatusDot, Tag, cx, reducedMotion, type IconName, EmptyState } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { drawdownLevel, gasBalance, gasLevel, gasRunwayMs, isStopped, modeTone, wallets } from "../../lib/health.ts";
import { controlsEnabled } from "../../lib/api.ts";
import { RAIL_WIDTH, botAgeMs, gasRate, onlyPosition, setPref, state, useTopics } from "../../lib/store.ts";
import type { Strategy } from "../../lib/types.ts";
import { openSection } from "./openSection.ts";
import { HealthStrip } from "../health/Health.tsx";
import { MODE_CHOICES, controlState, pendingLabel, recheckControls, refusalNote, settableMode, useStrategyControl } from "../../app/controls.tsx";
import { MarketName } from "../assets/MarketIdentity.tsx";
import { parseMarket } from "../../lib/market.ts";
import { AlertSlot } from "./AlertSlot.tsx";
import { statusAsOf } from "../strategies/bits.tsx";
import { FundsSummary } from "./Funds.tsx";
import "./rail.css";

/**
 * A section of the open panel. Its header stays at the top while the
 * section scrolls under it, and its icon is the one the folded strip shows
 * for it: folding and opening fly that icon between the two.
 */
function Section({ id, icon, title, aside, children }: { id: string; icon: IconName; title: string; aside?: ReactNode; children: ReactNode }) {
  return (
    <section className="rail__section" aria-label={title} id={id} data-title={title}>
      <header className="rail__head">
        <span className="rail__icon" data-flip={id} aria-hidden><Icon name={icon} size={15} /></span>
        <h3>{title}</h3>
        {aside}
      </header>
      {children}
    </section>
  );
}

function Risk({ strategy }: { strategy: Strategy }) {
  // The bot sends no drawdown while its PnL mark is invalid, and a limit of 0 is off.
  const known = f.finite(strategy.drawdown);
  const drawdown = known == null ? null : Math.max(0, known);
  const reduce = f.finite(strategy.drawdown_reduce);
  const shutdown = f.finite(strategy.drawdown_shutdown);
  const limited = shutdown != null && shutdown > 0;
  const room = limited && drawdown != null ? shutdown - drawdown : null;
  // Risk must reflect the current status even while other figures animate.
  const share = limited && drawdown != null ? drawdown / shutdown : null;
  const reduceShare = limited && reduce != null && reduce > 0 ? clamp01(reduce / shutdown) : null;
  const level = drawdownLevel(strategy);
  const stale = statusAsOf(strategy);
  return (
    <Section id="rail-risk" icon="shield" title="Risk" aside={strategy.pnl_mark_valid === false ? <Tag tone="warning">Mark invalid</Tag> : null}>
      <div
        className={cx("risk", `risk--${level}`, stale && "rail--stale")}
        style={{
          ["--risk-fill" as string]: riskInk(share, reduceShare, "var(--color-ok)"),
          ["--risk-ink" as string]: riskInk(share, reduceShare, "var(--color-text)"),
          ["--risk-share" as string]: share == null ? 0 : clamp01(share),
        }}
      >
        <div className="risk__figure">
          <span className="risk__value">{f.fixed(drawdown, 2)}</span>
          <span className="risk__of">{limited ? <>of {f.limit(shutdown)}</> : "no stop limit"}</span>
        </div>
        <div
          className="risk__track"
          role={limited && drawdown != null ? "meter" : undefined}
          aria-hidden={!limited || drawdown == null}
          aria-label="Drawdown against the shutdown limit"
          aria-valuemin={limited ? 0 : undefined}
          aria-valuemax={limited ? shutdown : undefined}
          aria-valuenow={limited && drawdown != null ? Math.min(drawdown, shutdown) : undefined}
          aria-valuetext={limited && drawdown != null ? [f.fixed(drawdown, 2), "of", f.limit(shutdown)].join(" ") : undefined}
        >
          <span className="risk__fill" />
          {reduceShare != null ? <span className="risk__tick" style={{ left: `${reduceShare * 100}%` }} /> : null}
        </div>
        <div className="risk__scale">
          <span>0</span>
          {reduceShare != null ? (
            <span className="risk__scale-mark" style={{ left: `${Math.min(78, Math.max(22, reduceShare * 100))}%` }}>Reduce {f.limit(reduce)}</span>
          ) : null}
          <span className="risk__scale-end">{limited ? `Stop ${f.limit(shutdown)}` : "No stop limit"}</span>
        </div>
        <dl className="risk__facts">
          <div><dt>Room to shutdown</dt><dd>{limited ? f.fixed(room, 2) : "no limit"}</dd></div>
          <div><dt>High water</dt><dd>{f.fixed(strategy.high_water_mark, 2)}</dd></div>
        </dl>
        {stale ? <p className="rail__note">{stale}</p> : null}
      </div>
    </Section>
  );
}

/**
 * Keys whose value changed since the last render, and which way: what a
 * row needs to pulse once when its number moves. Nothing on the first
 * render, nor when the scope (the strategy) changes.
 */
function useChanges(values: Map<string, number>, scope: unknown): Map<string, number> {
  const last = useRef<{ scope: unknown; values: Map<string, number> } | null>(null);
  const changed = useRef(new Map<string, number>());
  const prior = last.current;
  if (prior && prior.scope === scope) {
    for (const [key, value] of values) {
      const before = prior.values.get(key);
      if (before != null && before !== value) changed.current.set(key, value > before ? 1 : -1);
    }
  } else {
    changed.current = new Map();
  }
  useLayoutEffect(() => { last.current = { scope, values }; });
  return changed.current;
}

function Positions({ strategy }: { strategy: Strategy }) {
  const positions = strategy.positions ?? [];
  const changes = useChanges(new Map(positions.map(p => [p.instrument, Number(p.position) || 0])), strategy.strategy_id);
  const stale = statusAsOf(strategy);
  return (
    <Section id="rail-position" icon="layers" title="Position" aside={onlyPosition(strategy) != null ? <span className="muted">{f.compact(onlyPosition(strategy))}</span> : undefined}>
      {positions.length === 0 ? <EmptyState size="inline" title="No positions" /> : null}
      <ul className={cx("rail__list", stale && "rail--stale")}>
        {positions.map(p => {
          const change = (Number(p.position) || 0) - (Number(p.starting_position) || 0);
          const moved = changes.get(p.instrument);
          return (
            <li key={p.instrument} className="rail__position">
              <MarketName instrument={p.instrument} size="sm" />
              <span className="rail__position-value">
                {/* Keyed by the value, so each move pulses once, tinted the way it went. */}
                <b key={String(p.position)} className={cx(moved != null && "rail__pulse", moved === 1 && "rail__pulse--up", moved === -1 && "rail__pulse--down")}>
                  {f.compact(p.position)} {parseMarket(p.instrument).base}
                </b>
                {/* A position moving is neither good nor bad: no profit or loss colour. */}
                <span className="muted">{change > 0 ? "+" : ""}{f.quantity(change)} this run</span>
              </span>
            </li>
          );
        })}
      </ul>
      {stale && positions.length ? <p className="rail__note">{stale}</p> : null}
    </Section>
  );
}

function PendingNote({ strategy }: { strategy: Strategy }) {
  const pending = state.pending.get(strategy.strategy_id);
  return pending ? <p className="rail__note rail__note--pending"><Icon name="info" size={12} /> {pendingLabel(pending)} waiting for the strategy</p> : null;
}

function Funds({ strategy }: { strategy: Strategy }) {
  return (
    <Section id="rail-funds" icon="wallet" title="Funds" aside={<Button size="sm" variant="ghost" iconRight="chevronRight" onClick={() => openSection("orders")}>Wallets</Button>}>
      <FundsSummary strategy={strategy} />
    </Section>
  );
}

/**
 * Asks the backend again after the operator fixed what it refused for (a
 * token set, a restart without --read-only), instead of reloading the page.
 */
function RecheckButton() {
  const [checking, setChecking] = useState(false);
  const check = () => {
    setChecking(true);
    void recheckControls().finally(() => setChecking(false));
  };
  return (
    <button type="button" className="rail__note-action" disabled={checking} aria-busy={checking} onClick={check}>
      {checking ? "Checking…" : "Check again"}
    </button>
  );
}

function Mode({ strategy }: { strategy: Strategy }) {
  const control = useStrategyControl();
  const current = settableMode(strategy.mode);
  const gate = controlState(strategy);
  // Off in this console, or refused by the backend: either way nothing can be sent.
  const readOnly = !controlsEnabled || state.controlsRefused;
  if (readOnly) {
    const tone = modeTone(strategy.mode);
    return (
      <Section id="rail-mode" icon="sliders" title="Mode" aside={<Button size="sm" variant="ghost" iconRight="chevronRight" onClick={() => openSection("controls")}>Limits</Button>}>
        <div className="rail__mode-text"><StatusDot tone={tone} /> {f.modeLabel(strategy.mode)}</div>
        <PendingNote strategy={strategy} />
        {controlsEnabled && state.controlsRefused ? (
          <p className="rail__note">
            <Icon name="shield" size={12} /> {refusalNote(state.controlsRefused)}
            <RecheckButton />
          </p>
        ) : <p className="rail__note"><Icon name="shield" size={12} /> Read-only console</p>}
      </Section>
    );
  }
  return (
    <Section id="rail-mode" icon="sliders" title="Mode" aside={<Button size="sm" variant="ghost" iconRight="chevronRight" onClick={() => openSection("controls")}>Limits</Button>}>
      <Segmented
        pills
        label="Mode"
        value={current}
        options={MODE_CHOICES.map(choice => ({
          value: choice.mode,
          label: choice.label,
          title: choice.mode !== current && !gate.allows(choice.mode) ? gate.reason : choice.text,
          disabled: choice.mode !== current && !gate.allows(choice.mode),
        }))}
        onChange={mode => {
          if (mode !== current && gate.allows(mode)) control.setMode(strategy, mode);
        }}
      />
      <PendingNote strategy={strategy} />
      {gate.stale ? <p className="rail__note rail__note--warning">{gate.reason}.</p> : null}
      <div className="rail__stop">
        {isStopped(strategy.mode) && !gate.busy ? null : (
          <HoldButton
            icon="stop"
            disabled={!gate.allows("Stopped")}
            doneLabel="Stopping"
            onConfirm={() => control.setMode(strategy, "Stopped", true)}
            onKeyboard={() => control.setMode(strategy, "Stopped")}
          >
            Hold to stop
          </HoldButton>
        )}
        <p className="rail__note">Other changes ask for confirmation.</p>
      </div>
    </Section>
  );
}

function Fills({ strategy }: { strategy: Strategy }) {
  const fills = (state.fillTape.get(strategy.strategy_id) ?? []).slice(-11).reverse();
  return (
    <Section id="rail-fills" icon="orders" title="Our fills" aside={<span className="muted">{(Number(strategy.fills) || 0).toLocaleString("en-US")} total</span>}>
      <FeedList
        label="Our latest fills"
        items={fills}
        rows={10}
        rowHeight={30}
        scope={strategy.strategy_id}
        keyOf={order => `${order.side}|${order.price}|${order.created_timestamp}|${order.updated_timestamp}|${order.filled_quantity}`}
        empty="No recent fills"
        render={order => (
          <div className="rail__fill">
            <Tag tone={order.side === "buy" ? "bid" : "ask"}>{order.side === "buy" ? "Buy" : "Sell"}</Tag>
            <span className="rail__fill-main">
              {f.quantity(order.filled_quantity)} <span className="muted">@</span> {f.price(order.price)}
            </span>
            <span className="subtle">{f.age(botAgeMs(strategy, order.updated_timestamp)).replace(" ago", "")}</span>
          </div>
        )}
      />
    </Section>
  );
}

/**
 * The open panel. Reports which section is at the top as it scrolls, so the
 * panel's header can say where in the panel the reader is.
 */
function StrategyRail({ strategy, onWhere }: { strategy: Strategy; onWhere: (title: string | null) => void }) {
  const scroller = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    let frame = 0;
    const spy = () => {
      frame = 0;
      let current: string | null = null;
      // The last section whose top has gone under the header line.
      for (const section of el.querySelectorAll<HTMLElement>(".rail__section")) {
        if (section.offsetTop - el.scrollTop <= 1) current = section.dataset.title ?? null;
      }
      onWhere(current);
    };
    const onScroll = () => { if (!frame) frame = requestAnimationFrame(spy); };
    el.addEventListener("scroll", onScroll, { passive: true });
    spy();
    return () => {
      el.removeEventListener("scroll", onScroll);
      cancelAnimationFrame(frame);
    };
  }, [onWhere]);
  return (
    <div className="rail" ref={scroller}>
      <div className="rail__alerts" id="rail-alerts"><AlertSlot strategyId={strategy.strategy_id} flip="rail-alerts" /></div>
      <Risk strategy={strategy} />
      <Section id="rail-health" icon="pulse" title="Last hour">
        <HealthStrip id={strategy.strategy_id} compact />
      </Section>
      <Mode strategy={strategy} />
      <Positions strategy={strategy} />
      {wallets(strategy).length ? <Funds strategy={strategy} /> : null}
      <Fills strategy={strategy} />
    </div>
  );
}

/** What a section of the folded strip says when the pointer rests on it. */
function peekBody(strategy: Strategy, id: string): ReactNode {
  const alerts = (state.alertsByStrategy.get(strategy.strategy_id) ?? []).filter(a => !a.acked);
  if (id === "rail-alerts") {
    if (!alerts.length) return <span className="muted">Nothing needs attention</span>;
    return (
      <ul className="rail-peek__list">
        {alerts.slice(0, 3).map(alert => (
          <li key={alert.key}><StatusDot tone={alert.severity === "critical" ? "critical" : "warning"} /> {alert.title}</li>
        ))}
        {alerts.length > 3 ? <li className="muted">{alerts.length - 3} more</li> : null}
      </ul>
    );
  }
  if (id === "rail-risk") {
    const shutdown = f.finite(strategy.drawdown_shutdown);
    const reduce = f.finite(strategy.drawdown_reduce);
    const known = f.finite(strategy.drawdown);
    const drawdown = known == null ? null : Math.max(0, known);
    const level = drawdownLevel(strategy);
    return (
      <>
        <div className="rail-peek__value">{drawdown == null ? "—" : f.fixed(drawdown, 2)} <span className="muted">{shutdown ? `of ${f.limit(shutdown)}` : "no stop limit"}</span></div>
        <Meter value={shutdown && drawdown != null ? drawdown / shutdown : null} mark={shutdown && reduce ? reduce / shutdown : null} tone={level === "ok" ? "" : level} label="Drawdown against the limits" />
      </>
    );
  }
  if (id === "rail-mode") return <div className="rail-peek__value">{f.modeLabel(strategy.mode)}</div>;
  if (id === "rail-funds") return <FundsSummary strategy={strategy} />;
  if (id === "rail-position") {
    const positions = strategy.positions ?? [];
    if (!positions.length) return <span className="muted">No positions</span>;
    return (
      <ul className="rail-peek__list">
        {positions.slice(0, 4).map(p => (
          <li key={p.instrument}><span className="muted">{parseMarket(p.instrument).pair}</span> <b>{f.compact(p.position)}</b></li>
        ))}
      </ul>
    );
  }
  const fills = (state.fillTape.get(strategy.strategy_id) ?? []).slice(-3).reverse();
  if (!fills.length) return <span className="muted">No recent fills</span>;
  return (
    <ul className="rail-peek__list">
      {fills.map((order, i) => (
        <li key={`${order.updated_timestamp}|${i}`}>
          <span className={order.side === "buy" ? "bid-text" : "ask-text"}>{order.side === "buy" ? "Buy" : "Sell"}</span>{" "}
          {f.quantity(order.filled_quantity)} <span className="muted">@</span> {f.price(order.price)}
        </li>
      ))}
    </ul>
  );
}

/**
 * The folded panel: one icon per section, still showing whether it needs a
 * look. Resting on an icon opens one preview card beside the strip; moving
 * along the strip slides that same card to the next icon instead of opening
 * a new one.
 */
function RailStrip({ strategy, onOpen }: { strategy: Strategy; onOpen: (section: string) => void }) {
  const alerts = (state.alertsByStrategy.get(strategy.strategy_id) ?? []).filter(a => !a.acked);
  const level = drawdownLevel(strategy);
  const worst = alerts.some(a => a.severity === "critical") ? "critical" : alerts.length ? "warning" : null;
  const [peek, setPeek] = useState<{ index: number; top: number } | null>(null);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const items: { id: string; icon: IconName; title: string; label: string; mark?: ReactNode }[] = [
    { id: "rail-alerts", title: "Alerts", icon: "bell", label: `${alerts.length} ${f.plural(alerts.length, "alert")}`, mark: alerts.length ? <Badge className="rail-strip__badge" tone={worst ?? "neutral"}>{alerts.length}</Badge> : null },
    { id: "rail-risk", title: "Risk", icon: "shield", label: "Drawdown", mark: level !== "ok" ? <span className="rail-strip__dot"><StatusDot tone={level} /></span> : null },
    { id: "rail-health", title: "Last hour", icon: "pulse", label: "Health, last hour" },
    { id: "rail-mode", title: "Mode", icon: "sliders", label: "Mode", mark: strategy.mode !== "Normal" ? <span className="rail-strip__dot"><StatusDot tone={modeTone(strategy.mode)} /></span> : null },
    { id: "rail-position", title: "Position", icon: "layers", label: onlyPosition(strategy) != null ? `Position ${f.compact(onlyPosition(strategy))}` : "Positions" },
    { id: "rail-fills", title: "Our fills", icon: "orders", label: "Our fills" },
  ];
  if (wallets(strategy).length) {
    const runway = gasRunwayMs(gasBalance(strategy), gasRate(strategy.strategy_id));
    const level = gasLevel(runway);
    const gasTone = level === "ok" ? null : level;
    items.splice(4, 0, { id: "rail-funds", title: "Funds", icon: "wallet", label: "Funds and gas", mark: gasTone ? <span className="rail-strip__dot"><StatusDot tone={gasTone} /></span> : null });
  }
  const show = (index: number, el: HTMLElement, wait: boolean) => {
    window.clearTimeout(timer.current);
    const top = el.offsetTop;
    if (peek || !wait) setPeek({ index, top });
    else timer.current = window.setTimeout(() => setPeek({ index, top }), 200);
  };
  const hide = () => {
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setPeek(null), 120);
  };
  const shown = peek ? items[peek.index] : null;
  return (
    <div className="rail-strip" onPointerLeave={hide}>
      {items.map((item, index) => (
        <button
          key={item.id}
          type="button"
          className="rail-strip__item"
          aria-label={item.label}
          aria-describedby={peek?.index === index ? "rail-peek" : undefined}
          onPointerEnter={event => { if (event.pointerType === "mouse") show(index, event.currentTarget, true); }}
          onFocus={event => { if (event.currentTarget.matches(":focus-visible")) show(index, event.currentTarget, false); }}
          onBlur={hide}
          onClick={() => onOpen(item.id)}
        >
          {/* The icon and its mark move as one when the panel folds or opens. */}
          <span className="rail-strip__glyph" data-flip={item.id}>
            <Icon name={item.icon} size={18} />
            {item.mark}
          </span>
        </button>
      ))}
      {shown && peek ? (
        <div id="rail-peek" className="rail-peek" role="tooltip" style={{ transform: `translateY(${peek.top}px)` }}>
          <div className="rail-peek__title">{shown.title}</div>
          <div key={shown.id} className="rail-peek__body">{peekBody(strategy, shown.id)}</div>
        </div>
      ) : null}
    </div>
  );
}

// ---------- folding and opening ----------

const FOLD_MS = 420;
const FOLD_EASE = "cubic-bezier(0.32, 0.72, 0, 1)";

interface FoldSnapshot {
  /** Where each section's icon was, before the change. */
  icons: Map<string, DOMRect>;
  /** The open panel as it last looked, kept on screen while it folds away. */
  ghost: HTMLElement | null;
  scrollTop: number;
}

function snapshot(panel: HTMLElement | null, folding: boolean): FoldSnapshot | null {
  if (!panel) return null;
  const icons = new Map<string, DOMRect>();
  for (const el of panel.querySelectorAll<HTMLElement>("[data-flip]")) icons.set(el.dataset.flip as string, el.getBoundingClientRect());
  const rail = folding ? panel.querySelector<HTMLElement>(".rail") : null;
  return { icons, ghost: rail ? (rail.cloneNode(true) as HTMLElement) : null, scrollTop: rail?.scrollTop ?? 0 };
}

/**
 * One movement, not a swap. Opening, each icon of the strip flies to its
 * section's header while the sections arrive behind it, one after another.
 * Folding, the open panel stays as a picture that fades while each section's
 * icon flies back to its place in the strip. The panel's width moves at the
 * same time and on the same curve (the frame's own transition).
 */
function playFold(panel: HTMLElement, before: FoldSnapshot, folded: boolean) {
  const options = { duration: FOLD_MS, easing: FOLD_EASE };
  const body = panel.querySelector<HTMLElement>(".right-panel__body");
  body?.classList.add("is-moving");
  window.setTimeout(() => body?.classList.remove("is-moving"), FOLD_MS + 40);
  for (const el of panel.querySelectorAll<HTMLElement>("[data-flip]")) {
    const from = before.icons.get(el.dataset.flip as string);
    if (!from) continue;
    const to = el.getBoundingClientRect();
    if (!to.width || !from.width) continue;
    const dx = from.left + from.width / 2 - (to.left + to.width / 2);
    const dy = from.top + from.height / 2 - (to.top + to.height / 2);
    const scale = from.width / to.width;
    if (Math.abs(dx) < 0.5 && Math.abs(dy) < 0.5) continue;
    el.animate([{ transform: `translate(${dx}px, ${dy}px) scale(${scale})` }, { transform: "none" }], options);
  }
  if (folded) {
    const ghost = before.ghost;
    if (!body || !ghost) return;
    ghost.classList.add("rail--ghost");
    ghost.removeAttribute("id");
    ghost.setAttribute("aria-hidden", "true");
    ghost.setAttribute("inert", "");
    // Its icons are the ones flying; the picture keeps only the rest.
    for (const icon of ghost.querySelectorAll<HTMLElement>("[data-flip]")) icon.style.visibility = "hidden";
    body.appendChild(ghost);
    ghost.scrollTop = before.scrollTop;
    ghost.animate([{ opacity: 1, filter: "blur(0)" }, { opacity: 0, filter: "blur(3px)" }], { duration: FOLD_MS * 0.6, easing: "ease-out", fill: "forwards" })
      .finished.finally(() => ghost.remove());
    return;
  }
  // Opening: the header's title and each section after its icon, in order.
  const parts = [
    ...panel.querySelectorAll<HTMLElement>(".right-panel__title"),
    ...panel.querySelectorAll<HTMLElement>(".rail__alerts .alert-slot__text, .rail__alerts .alert-slot > .ds-button, .rail__head > :not([data-flip]), .rail__section > :not(.rail__head)"),
  ];
  const order = new Map<Element, number>();
  let index = 0;
  for (const part of parts) {
    const group = part.closest(".rail__section, .rail__alerts, .right-panel__head") ?? part;
    if (!order.has(group)) order.set(group, index++);
    part.animate(
      [{ opacity: 0, transform: "translateX(14px)" }, { opacity: 1, transform: "none" }],
      { duration: FOLD_MS * 0.8, easing: FOLD_EASE, delay: 60 + (order.get(group) as number) * 40, fill: "backwards" },
    );
  }
}

/** The right-hand panel for the strategy on screen, full height, foldable. */
export function RightPanel({ id }: { id: string }) {
  useTopics("strategies", "alerts", "status", "tick", "prefs", "history");
  const strategy = state.strategies.get(id);
  const collapsed = state.prefs.railCollapsed;
  const panel = useRef<HTMLElement>(null);
  const [where, setWhere] = useState<string | null>(null);
  // Folding can be asked for from several places (the button, P, the resize
  // handle, a narrow window): noticed here, while the old panel is still on
  // screen, so it can be measured before it changes.
  const was = useRef(collapsed);
  const pending = useRef<FoldSnapshot | null>(null);
  if (was.current !== collapsed) {
    was.current = collapsed;
    pending.current = reducedMotion() ? null : snapshot(panel.current, collapsed);
  }
  useLayoutEffect(() => {
    const before = pending.current;
    pending.current = null;
    if (before && panel.current) playFold(panel.current, before, collapsed);
    if (collapsed) setWhere(null);
  }, [collapsed]);
  const open = (section: string) => {
    setPref("railCollapsed", false);
    requestAnimationFrame(() => document.getElementById(section)?.scrollIntoView?.({ block: "start", behavior: reducedMotion() ? "auto" : "smooth" }));
  };
  const shell = () => document.querySelector<HTMLElement>(".shell");
  if (!strategy) return null;
  return (
    <aside ref={panel} className={cx("right-panel", collapsed && "right-panel--collapsed")} aria-label="Strategy at a glance">
      {collapsed ? null : (
        <ResizeHandle
          label="Resize side panel"
          value={state.prefs.railWidth}
          min={RAIL_WIDTH.min}
          max={RAIL_WIDTH.max}
          initial={RAIL_WIDTH.initial}
          onLive={width => shell()?.style.setProperty("--rail-width", `${width}px`)}
          onCommit={width => setPref("railWidth", Math.round(width))}
          onFold={() => setPref("railCollapsed", true)}
        />
      )}
      <header className="right-panel__head">
        {collapsed ? null : (
          <div className="right-panel__title">
            {/* Which section is at the top; changes cross-fade. */}
            <RollingText className="ds-section-label right-panel__where">{where ?? "At a glance"}</RollingText>
          </div>
        )}
        <div className="right-panel__actions">
          <IconButton
            icon="panelRight"
            size="sm"
            variant="ghost"
            label={collapsed ? "Open side panel" : "Fold side panel"}
            shortcut="p"
            aria-pressed={!collapsed}
            data-flip="fold"
            onClick={() => setPref("railCollapsed", !collapsed)}
          />
        </div>
      </header>
      {/* Laid out at the open width and held to the right, so opening uncovers it rather than squeezing it. */}
      <div className="right-panel__body">
        {collapsed ? <RailStrip strategy={strategy} onOpen={open} /> : <StrategyRail strategy={strategy} onWhere={setWhere} />}
      </div>
    </aside>
  );
}
