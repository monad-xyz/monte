// Refusals that are normal one at a time and a problem when they persist.
// Each warning is set to come before the strategy acts by itself (see
// docs/concepts/order-management.md#rejects), so there is time to look.

import { lineMs } from "./logActivity.ts";
import { tierOf } from "./health.ts";
import type { LogLine, Severity, Strategy } from "./types.ts";

export interface Refusal {
  /** Ends the alert's key; has no "|". */
  key: string;
  severity: Severity;
  title: string;
  detail: string;
  /** When it began, in Unix ms on the strategy's clock. */
  since: number;
}

/** Refusals in a row on one side, with nothing accepted: a strategy stops at 50. */
export const ROUTINE_RUN = 10;
/** Requests in a row not known to have arrived: it stops at 10, or 6 in 10 s. */
export const NOT_SENT_RUN = 3;
/** Separate bursts of rate limiting in a minute, each a longer wait: it stops at the sixth. */
export const RATE_LIMIT_BURSTS = 3;
/** How long a venue may be reconnecting: most adapters give up after 60 s. */
export const RECONNECTING_MS = 20_000;
/** How long a filled order may wait for its fill: it shuts down at 60 s. */
export const FILL_WAIT_MS = 30_000;
/** Refused cancels of one order: it shuts down at 3. */
export const CANCEL_REFUSALS = 2;
/** The share of submits refused, once there are enough of them to say. */
export const REFUSED_SHARE = 0.2;
export const REFUSED_SHARE_MIN = 20;

const MINUTE_MS = 60_000;
/** A run nothing was added to for this long has ended, whatever ended it. */
const RECENT_MS = 5 * MINUTE_MS;
/** Refusals this close together answer one burst of requests. */
const BURST_MS = 1_000;
/** A side is blocked for 30 s after a burst, so attempts while reconnecting can be that far apart. */
const RECONNECT_GAP_MS = 45_000;

/** What the strategy counts as one kind: a run of these in a row stops it. */
const EXPECTED = new Set([
  "post_only_would_cross", "post_only_mode", "order_not_live", "no_free_slot", "replaced_order_gone", "batch_rolled_back",
]);
/** Refused cancels that do not count toward its shutdown. */
const CANCEL_NOT_COUNTED = new Set([
  "batch_rolled_back", "modify_overtaken", "rate_limited", "reconnecting", "order_already_filled", "modify_fill_pending",
]);

interface Run { count: number; first: number; last: number; reason: string; where: string }

const venueOf = (line: LogLine) => (line.instrument ?? "").split(".")[0] || "the venue";

/** The actor's side an order is on: its id without the number, "Strategy:s|Quoter:q1|buy|1". */
const sideOf = (line: LogLine) =>
  `${(line.internal_order_id ?? line.side ?? "").replace(/\|[^|]*$/, "").replaceAll("|", "/")}@${line.instrument ?? ""}`;

function extend(runs: Map<string, Run>, key: string, line: LogLine, where: string) {
  const at = lineMs(line);
  const run = runs.get(key);
  if (run) Object.assign(run, { count: run.count + 1, last: at, reason: line.reject_reason });
  else runs.set(key, { count: 1, first: at, last: at, reason: line.reject_reason!, where });
}

/** What persists in a log, oldest line first. `nowMs` is on the strategy's clock. */
export function logRefusals(lines: readonly LogLine[], nowMs: number): Refusal[] {
  const expected = new Map<string, Run>();
  const notSent = new Map<string, Run>();
  const reconnecting = new Map<string, Run>();
  const cancels = new Map<string, Run>();
  const limited = new Map<string, number[]>();
  let submits = 0;
  let refused = 0;
  let firstRefused = 0;

  for (const line of lines.slice(lines.findLastIndex(line => line.new_session) + 1)) {
    const kind = line.kind ?? "";
    const at = lineMs(line);
    const accepted = kind === "ack" || kind === "modify_ack";
    const submitRefused = kind === "reject" || kind === "modify_reject";
    if (accepted || submitRefused || kind === "cancel_ack" || kind === "expired") cancels.delete(line.internal_order_id ?? "");
    if ((accepted || submitRefused) && nowMs - at <= RECENT_MS) {
      submits += 1;
      if (submitRefused && tierOf(line) !== "routine") {
        refused += 1;
        firstRefused ||= at;
      }
    }
    if (accepted) {
      expected.delete(sideOf(line));
      notSent.delete(sideOf(line));
      reconnecting.delete(venueOf(line));
    }
    const reason = line.reject_reason;
    if (!reason || !(submitRefused || kind === "cancel_reject")) continue;

    const where = `${line.side === "sell" ? "asks" : "bids"} on ${line.instrument ?? "an unknown market"}`;
    if (submitRefused && EXPECTED.has(reason)) extend(expected, sideOf(line), line, where);
    if (submitRefused && reason === "not_sent") extend(notSent, sideOf(line), line, where);
    if (kind === "cancel_reject" && line.internal_order_id && !CANCEL_NOT_COUNTED.has(reason)) extend(cancels, line.internal_order_id, line, where);
    if (reason === "reconnecting") {
      const run = reconnecting.get(venueOf(line));
      if (run && at - run.last > RECONNECT_GAP_MS) reconnecting.delete(venueOf(line));
      extend(reconnecting, venueOf(line), line, venueOf(line));
    }
    if (reason === "rate_limited") {
      // Submits and cancels wait separately.
      const key = `${venueOf(line)} ${submitRefused ? "submits" : "cancels"}`;
      const bursts = limited.get(key) ?? [];
      if (!bursts.length || at - bursts[bursts.length - 1] >= BURST_MS) bursts.push(at);
      limited.set(key, bursts);
    }
  }

  const found: Refusal[] = [];
  const add = (key: string, severity: Severity, title: string, detail: string, since: number) =>
    found.push({ key: `refused:${key}`, severity, title, detail, since });

  for (const [id, run] of cancels) {
    if (run.count >= CANCEL_REFUSALS && nowMs - run.last <= RECENT_MS) {
      add(`cancel:${id.replaceAll("|", "/")}`, "critical", "Cancel refused again",
        `${run.count} refused cancels of one order in ${run.where} (${run.reason}); the strategy shuts down at 3`, run.first);
    }
  }
  for (const [side, run] of notSent) {
    if (run.count >= NOT_SENT_RUN && nowMs - run.last <= RECENT_MS) {
      add(`unsent:${side}`, "warning", "Orders not reaching the venue",
        `${run.count} in a row for ${run.where}; the strategy stops at 10, or 6 in 10 s`, run.first);
    }
  }
  for (const [side, run] of expected) {
    if (run.count >= ROUTINE_RUN && nowMs - run.last <= RECENT_MS) {
      add(`run:${side}`, "warning", "Orders keep being refused",
        `${run.count} in a row for ${run.where}, the last ${run.reason}; the strategy stops at 50`, run.first);
    }
  }
  for (const [venue, run] of reconnecting) {
    if (run.last - run.first >= RECONNECTING_MS && nowMs - run.last <= RECONNECT_GAP_MS) {
      add(`reconnecting:${venue}`, "warning", "Venue still reconnecting", `${venue} refuses requests until its connection is back`, run.first);
    }
  }
  for (const [what, bursts] of limited) {
    const recent = bursts.filter(at => nowMs - at <= MINUTE_MS);
    if (recent.length >= RATE_LIMIT_BURSTS) {
      add(`limited:${what}`, "warning", "Rate limited repeatedly",
        `${what} refused ${recent.length} times in the last minute, each a longer wait; the strategy stops at the sixth in a row`, recent[0]);
    }
  }
  if (submits >= REFUSED_SHARE_MIN && refused / submits > REFUSED_SHARE) {
    add("share", "warning", "Many orders refused", `${refused} of ${submits} submits and modifies in the last 5 min`, firstRefused);
  }
  return found;
}

/** Orders off the book whose fill has not come: one that never does leaves the position wrong. */
export function missingFills(strategy: Strategy, nowMs: number): Refusal[] {
  const waiting = (strategy.active_orders ?? [])
    .filter(order => order.status === "pending_fill")
    .map(order => Number(order.updated_timestamp) / 1e6)
    .filter(at => at > 0 && nowMs - at >= FILL_WAIT_MS);
  if (!waiting.length) return [];
  return [{
    key: "refused:fill", severity: "warning", title: "Fill not received",
    detail: `${waiting.length === 1 ? "An order" : `${waiting.length} orders`} filled at the venue, but the fill has not arrived; the strategy shuts down after 60 s`,
    since: Math.min(...waiting),
  }];
}
