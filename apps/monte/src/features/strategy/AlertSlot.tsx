// A strategy's alerts in a slot of fixed height. Alerts come and go with the
// market; the slot does not, so nothing under it moves when one fires. It
// shows the worst alert, with the others a step away.

import { useEffect, useState } from "react";
import { Icon, IconButton, Popover, cx } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { setAcked, state } from "../../lib/store.ts";
import "./alertslot.css";

/** `flip` names the icon for the side panel's fold morph, which flies it to and from the folded strip. */
export function AlertSlot({ strategyId, className, flip }: { strategyId: string; className?: string; flip?: string }) {
  const all = state.alertsByStrategy.get(strategyId) ?? [];
  // Acknowledged alerts step aside; the slot shows what still needs a look.
  const alerts = all.filter(a => !a.acked);
  const acked = all.length - alerts.length;
  const [at, setAt] = useState(0);
  // Alerts are sorted worst first; when the list changes, show the worst again.
  const signature = alerts.map(a => a.key).join("|");
  useEffect(() => setAt(0), [signature]);
  const index = Math.min(at, Math.max(0, alerts.length - 1));
  const alert = alerts[index];
  const tone = !alert ? "ok" : alert.severity === "critical" ? "critical" : "warning";

  return (
    <div className={cx("alert-slot", `alert-slot--${tone}`, className)} role="group" aria-label="Alerts">
      {/* Only what the alert is gets announced; its detail holds numbers that change every second. */}
      <span className="sr-only" role="status" aria-live="polite">{alert ? `${alert.severity}: ${alert.title}` : "All clear"}</span>
      <span className="alert-slot__icon" data-flip={flip}>
        <Icon name={tone === "ok" ? "check" : tone === "critical" ? "critical" : "alert"} size={16} />
      </span>
      {/* Keyed by alert, so a change cross-fades instead of snapping. */}
      {/* Focusable when there is an alert, so its full text (cut to one line here) can be read from the keyboard. */}
      <div key={alert?.key ?? "clear"} className="alert-slot__text" data-tip={alert ? `${alert.title}\n${alert.detail}` : undefined} tabIndex={alert ? 0 : undefined}>
        <b>{alert ? alert.title : "All clear"}</b>
        <span>{alert ? alert.detail : acked ? `Nothing new; ${acked} acknowledged` : "Nothing needs attention"}</span>
      </div>
      {alert ? (
        <IconButton icon="check" size="sm" variant="ghost" label="Acknowledge: stop counting it until it changes" onClick={() => setAcked(alert, true)} />
      ) : null}
      {alerts.length > 1 ? (
        <div className="alert-slot__pager">
          <span className="alert-slot__count">{index + 1}/{alerts.length}</span>
          <IconButton icon="chevronLeft" size="sm" variant="ghost" label="Previous alert" onClick={() => setAt((index - 1 + alerts.length) % alerts.length)} />
          <IconButton icon="chevronRight" size="sm" variant="ghost" label="Next alert" onClick={() => setAt((index + 1) % alerts.length)} />
        </div>
      ) : null}
    </div>
  );
}

/**
 * The worst open alert, floating at the foot of the page while it scrolls:
 * one width whatever it says, so nothing jumps as alerts update. Nothing when
 * all is clear (the mark by the strategy's name says so). It opens every open
 * alert, each with its acknowledge button.
 */
export function AlertDock({ strategyId }: { strategyId: string }) {
  const [open, setOpen] = useState(false);
  const all = state.alertsByStrategy.get(strategyId) ?? [];
  const alerts = all.filter(a => !a.acked);
  const acked = all.length - alerts.length;
  useEffect(() => { if (!alerts.length) setOpen(false); }, [alerts.length]);
  const worst = alerts[0];
  if (!worst) return <span className="sr-only" role="status" aria-live="polite">All clear</span>;
  const tone = worst.severity === "critical" ? "critical" : "warning";
  return (
    <div className="alert-dock">
      <span className="sr-only" role="status" aria-live="polite">{`${worst.severity}: ${worst.title}`}</span>
      <Popover
        open={open}
        onClose={() => setOpen(false)}
        align="start"
        label="Alerts"
        trigger={
          <button
            type="button"
            className={cx("alert-dock__bar", `alert-dock__bar--${tone}`)}
            onClick={() => setOpen(o => !o)}
            aria-label={`${alerts.length} ${f.plural(alerts.length, "alert")}: ${worst.title}`}
          >
            <Icon name={tone === "critical" ? "critical" : "alert"} size={16} />
            <span className="alert-dock__text"><b>{worst.title}</b><span>{worst.detail}</span></span>
            {alerts.length > 1 ? <span className="alert-dock__more">+{alerts.length - 1}</span> : null}
            <Icon name={open ? "chevronDown" : "chevronUp"} size={14} className="alert-dock__chevron" />
          </button>
        }
      >
        <div className="alert-pop">
          {alerts.map(alert => {
            const itemTone = alert.severity === "critical" ? "critical" : "warning";
            return (
              <div key={alert.key} className={cx("alert-pop__item", `alert-pop__item--${itemTone}`)}>
                <span className="alert-pop__icon"><Icon name={itemTone === "critical" ? "critical" : "alert"} size={16} /></span>
                <span className="alert-pop__text"><b>{alert.title}</b><span>{alert.detail}</span></span>
                <IconButton icon="check" size="sm" variant="ghost" label="Acknowledge: stop counting it until it changes" onClick={() => setAcked(alert, true)} />
              </div>
            );
          })}
          {acked ? <div className="alert-pop__note">{acked} acknowledged</div> : null}
        </div>
      </Popover>
    </div>
  );
}
