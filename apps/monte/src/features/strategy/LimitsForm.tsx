import { useEffect, useState, type FormEvent } from "react";
import { Button, TextField } from "../../ds/index.ts";
import type { Strategy } from "../../lib/types.ts";
import { controlState, useStrategyControl } from "../../app/controls.tsx";
import { state, tradedInstruments } from "../../lib/store.ts";
import { quoteOf } from "../../lib/market.ts";

/** The drawdown limits, to change: in the Controls tab, and by the drawdown figure itself. */
export function LimitsForm({ strategy }: { strategy: Strategy }) {
  const control = useStrategyControl();
  const pending = state.pending.get(strategy.strategy_id);
  const locked = !controlState(strategy).allows();
  const [reduce, setReduce] = useState(String(strategy.drawdown_reduce ?? ""));
  const [shutdown, setShutdown] = useState(String(strategy.drawdown_shutdown ?? ""));
  const [errors, setErrors] = useState<{ reduce?: string; shutdown?: string }>({});
  const unit = quoteOf(tradedInstruments(strategy));
  const inUnit = (label: string) => (unit ? `${label} (${unit})` : label);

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
  return (
    <form className="limits" onSubmit={submit}>
      <TextField label={inUnit("Reduce at")} type="number" step="any" min="0" value={reduce} error={errors.reduce} onChange={e => { setReduce(e.target.value); setErrors({}); }} disabled={locked} />
      <TextField label={inUnit("Stop at")} type="number" step="any" min="0" value={shutdown} error={errors.shutdown} onChange={e => { setShutdown(e.target.value); setErrors({}); }} disabled={locked} />
      <Button type="submit" variant="primary" disabled={locked || unchanged} data-tip={unchanged ? "These are the limits in effect" : undefined}>
        {pending?.kind === "limits" ? "Applying…" : "Apply limits"}
      </Button>
    </form>
  );
}
