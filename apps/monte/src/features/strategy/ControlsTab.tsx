import { useEffect, useState, type FormEvent, type ReactNode } from "react";
import { Button, Card, CardHeader, HoldButton, Notice, RadioCards, TextField, cx } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { controlsEnabled } from "../../lib/api.ts";
import type { Strategy } from "../../lib/types.ts";
import { MODE_CHOICES, controlState, pendingLabel, settableMode, useStrategyControl } from "../../app/controls.tsx";
import { state, tradedInstruments, type ControlAction } from "../../lib/store.ts";
import { quoteOf } from "../../lib/market.ts";
import { useSortable } from "../../app/sortable.tsx";

const CONTROL_CARDS = ["mode", "limits", "hwm", "sent"];
const CONTROL_LABEL: Record<string, string> = { mode: "Mode", limits: "Drawdown limits", hwm: "High water mark", sent: "Sent from this console" };

const OUTCOME_LABEL: Record<ControlAction["outcome"], string> = {
  sending: "Sending…",
  waiting: "Waiting for the strategy",
  applied: "Applied",
  refused: "Refused",
  unconfirmed: "Not confirmed",
  "no reply": "No reply",
};
const OUTCOME_TONE: Partial<Record<ControlAction["outcome"], string>> = {
  applied: "ok", refused: "critical", unconfirmed: "critical", "no reply": "warning",
};

export function ControlsTab({ strategy }: { strategy: Strategy }) {
  const control = useStrategyControl();
  const current = settableMode(strategy.mode);
  const pending = state.pending.get(strategy.strategy_id);
  const { busy, reason, allows } = controlState(strategy);
  const actions = state.actions.get(strategy.strategy_id) ?? [];
  const locked = !allows();
  const [reduce, setReduce] = useState(String(strategy.drawdown_reduce ?? ""));
  const [shutdown, setShutdown] = useState(String(strategy.drawdown_shutdown ?? ""));
  const [errors, setErrors] = useState<{ reduce?: string; shutdown?: string }>({});
  const unit = quoteOf(tradedInstruments(strategy));
  const inUnit = (label: string) => (unit ? `${label} (${unit})` : label);
  const refused = controlsEnabled && state.controlsRefused;

  // A new strategy, or limits changed elsewhere, refill the form.
  useEffect(() => {
    setReduce(String(strategy.drawdown_reduce ?? ""));
    setShutdown(String(strategy.drawdown_shutdown ?? ""));
    setErrors({});
  }, [strategy.strategy_id, strategy.session_id, strategy.drawdown_reduce, strategy.drawdown_shutdown]);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    const r = Number(reduce);
    const s = Number(shutdown);
    // As the bot checks them: 0 turns a limit off, and the order only matters when both are on.
    const bad = (text: string, value: number) => (text.trim() === "" || !(Number.isFinite(value) && value >= 0) ? "A number of 0 or more; 0 turns it off" : undefined);
    const found = { reduce: bad(reduce, r), shutdown: bad(shutdown, s) };
    if (!found.reduce && !found.shutdown && r > 0 && s > 0 && r > s) found.reduce = "Must not be above shutdown";
    setErrors(found);
    if (found.reduce || found.shutdown) return;
    control.setLimits(strategy, r, s);
  };
  const unchanged = Number(reduce) === Number(strategy.drawdown_reduce) && Number(shutdown) === Number(strategy.drawdown_shutdown)
    && reduce.trim() !== "" && shutdown.trim() !== "";

  const hwm = f.finite(strategy.high_water_mark);
  const drawdownNow = f.finite(strategy.drawdown);

  // Slots: one full width, two side by side, one full width. A card dropped
  // on another trades places with it and takes that slot's width.
  const sortable = useSortable("controls", actions.length ? CONTROL_CARDS : CONTROL_CARDS.filter(id => id !== "sent"), { label: id => CONTROL_LABEL[id], swap: true });
  const cards: Record<string, ReactNode> = {
    mode: (
      <Card flush>
        <CardHeader reorder={sortable.reorder("mode")} title="Mode" subtitle={pending ? `Now ${f.modeLabel(strategy.mode)} · ${pendingLabel(pending)}` : `Now ${f.modeLabel(strategy.mode)}`} />
        {current === "Stopped" && busy && allows("Stopped") ? (
          <Button variant="danger" onClick={() => void control.setMode(strategy, "Stopped")}>Stop during pending change</Button>
        ) : null}
        <RadioCards
          className="mode-options"
          label="Mode"
          value={current}
          // Each change asks for confirmation: arrows move, Enter or Space chooses.
          followFocus={false}
          onChange={mode => { if (allows(mode)) control.setMode(strategy, mode); }}
          options={MODE_CHOICES.map(choice => {
            const blocked = current !== choice.mode && !allows(choice.mode);
            return {
              value: choice.mode,
              label: choice.label,
              badge: current === choice.mode ? "Now" : undefined,
              description: choice.text,
              danger: choice.mode === "Stopped",
              disabled: blocked,
              reason: blocked && reason && controlsEnabled ? reason : undefined,
            };
          })}
        />
      </Card>
    ),
    limits: (
      <Card flush>
        <CardHeader reorder={sortable.reorder("limits")} title="Drawdown limits" subtitle={`Drawdown now ${strategy.drawdown == null ? "unknown (mark invalid)" : f.fixed(strategy.drawdown, 2)} · 0 turns a limit off`} />
        <form className="limits" onSubmit={submit}>
          <TextField label={inUnit("Reduce at")} type="number" step="any" min="0" value={reduce} error={errors.reduce} onChange={e => { setReduce(e.target.value); setErrors({}); }} disabled={locked} />
          <TextField label={inUnit("Stop at")} type="number" step="any" min="0" value={shutdown} error={errors.shutdown} onChange={e => { setShutdown(e.target.value); setErrors({}); }} disabled={locked} />
          <Button type="submit" variant="primary" disabled={locked || unchanged} data-tip={unchanged ? "These are the limits in effect" : undefined}>
            {pending?.kind === "limits" ? "Applying…" : "Apply limits"}
          </Button>
        </form>
      </Card>
    ),
    hwm: (
      <Card flush>
        <CardHeader reorder={sortable.reorder("hwm")} title="High water mark" subtitle={inUnit(f.fixed(strategy.high_water_mark, 2))} />
        <div className="hwm">
          {/* Holding skips the dialog, so what the reset does is spelled out here. */}
          <p className="muted">
            Resetting moves it from {hwm == null ? "—" : f.fixed(hwm, 2)} to the current PnL, {f.signed(strategy.pnl, 2)},
            so drawdown goes from {drawdownNow == null ? "—" : f.fixed(drawdownNow, 2)} to 0. That loosens the limits in effect.
          </p>
          <HoldButton
            disabled={locked || strategy.pnl_mark_valid === false || f.finite(strategy.pnl) == null}
            doneLabel="Sent"
            onConfirm={() => control.resetHighWaterMark(strategy, true)}
            onKeyboard={() => control.resetHighWaterMark(strategy)}
          >
            Hold to reset high water mark
          </HoldButton>
        </div>
      </Card>
    ),
    sent: (
      <Card flush>
        <CardHeader reorder={sortable.reorder("sent")} title="Sent from this console" subtitle="This session only · times in UTC" />
        <ol className="actions-log">
          {actions.map(action => (
            <li key={`${action.at}-${action.what}`} className="actions-log__item">
              <span className="actions-log__time">{f.clock(action.at)}</span>
              <span className="actions-log__what">{action.what}</span>
              <span className={cx("actions-log__outcome", OUTCOME_TONE[action.outcome] && `actions-log__outcome--${OUTCOME_TONE[action.outcome]}`)}>
                {OUTCOME_LABEL[action.outcome]}{action.detail ? `: ${action.detail}` : ""}
              </span>
            </li>
          ))}
        </ol>
      </Card>
    ),
  };
  return (
    <div className="controls">
      {refused === "token"
        ? <Notice>The backend refuses controls: it wants a control token this console was not given. Start the console with <code>MONTE_CONTROL_TOKEN</code> set to the backend's token.</Notice>
        : refused
          ? <Notice>The backend refuses controls: it was started read-only. Modes and limits can only be changed through a backend that accepts them.</Notice>
          : controlsEnabled
            ? <Notice tone="warning">Changes go to the selected strategy. Confirm each change and check the reported status.</Notice>
            : <Notice>This console is read-only. Start it with <code>MONTE_CONTROLS=1</code>, against a backend that accepts controls, to change modes and limits.</Notice>}
      {controlsEnabled && !refused && reason ? <Notice live tone={busy ? "info" : "warning"}>{reason}.</Notice> : null}
      <div ref={sortable.container} className="card-slots">
        {sortable.order.map((id, index) => <div key={id} {...sortable.slot((index === 1 || index === 2) && "card-slots__half")}>{cards[id]}</div>)}
        {sortable.live}
      </div>
    </div>
  );
}
