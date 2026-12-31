// The one place that knows how the backend writes a line of a strategy's log.
// It sends each part of an order in a field of its own and leaves the text to
// the console; before that, some were only in the text it had written for the
// line. Either way the rest of the console reads the fields, and shows the text.

import { parseMarket } from "./market.ts";
import type { LogLine } from "./types.ts";

/** How each thing that happens to an order is written. */
const VERB: Record<string, string> = {
  submit: "SUB", cancel: "CXL", modify: "MOD",
  ack: "ACK SUB", cancel_ack: "ACK CXL", modify_ack: "ACK MOD",
  reject: "REJ SUB", cancel_reject: "REJ CXL", modify_reject: "REJ MOD",
  fill: "FILL", expired: "EXP",
};

const isReject = (kind: string) => kind === "reject" || kind.endsWith("_reject");

const levelOf = (kind: string) => (kind === "error" || isReject(kind) ? "error" : kind === "warn" ? "warn" : "info");

// Kept: making one for each number takes longer than all the rest of a line.
const plain = new Intl.NumberFormat("en-US", { useGrouping: false, maximumFractionDigits: 20 });

/** All the digits a price has, and none of what binary fractions add to it. */
const number = (value: number | null | undefined) => (value != null && Number.isFinite(value) ? plain.format(Number(value.toPrecision(12))) : "?");

/** "ACK SUB Bid 120 MON @ 0.0341 USDC"; a refusal ends with its reason. */
function write(line: LogLine): string {
  const kind = line.kind ?? "";
  const verb = VERB[kind];
  if (!verb) return kind === "note" || !kind ? line.message ?? "" : `${kind.toUpperCase()} ${line.message ?? ""}`.trimEnd();
  let order = line.internal_order_id ?? "unknown order";
  if (line.instrument) {
    const { base, quote } = parseMarket(line.instrument);
    order = `${line.side === "buy" ? "Bid" : line.side === "sell" ? "Ask" : "?"} ${number(line.quantity)} ${base} @ ${number(line.price)} ${quote}`.trimEnd();
  }
  return `${verb} ${order}${isReject(kind) ? `: ${line.message ?? "no reason"}` : ""}`;
}

/** The parts of a line sent as text only. */
function parse(line: LogLine): Partial<LogLine> {
  const text = line.text ?? "";
  const kind = line.kind ?? "";
  if (!VERB[kind]) {
    const prefix = `${kind.toUpperCase()} `;
    return { message: text.startsWith(prefix) ? text.slice(prefix.length) : text };
  }
  const order = /(Bid|Ask) ([\d.]+) \S+ @ ([\d.]+)/.exec(text);
  const reason = isReject(kind) ? /: (.+)$/s.exec(text)?.[1] : undefined;
  return {
    ...(order ? { side: order[1] === "Bid" ? "buy" : "sell", quantity: Number(order[2]), price: Number(order[3]) } : null),
    message: reason === "no reason" ? null : reason ?? null,
  };
}

/** A line as the backend sent it, with every field the console reads. */
export function readLine(sent: LogLine): LogLine {
  const asText = Boolean(sent.text) && sent.price == null && sent.message == null;
  const line = asText ? { ...sent, ...parse(sent) } : { ...sent };
  line.level ??= levelOf(line.kind ?? "");
  // A strategy not restarted since says which order was replaced in its message.
  const replaces = line.kind === "modify_ack" ? /^replaces (.+)$/.exec(line.message ?? "")?.[1] : undefined;
  if (replaces) Object.assign(line, { replaces_order_id: line.replaces_order_id ?? replaces, message: null });
  line.text ||= write(line);
  line.new_session = line.kind === "new_session" || ((line.kind ?? "note") === "note" && /^new session\b/.test(line.text));
  return line;
}

/**
 * Whether `next` was numbered by another run of the backend than `last`: it
 * counts its lines from 1 each time it starts, so a later line has a lower
 * number. By more than a moment, as lines a moment apart can swap places.
 */
export function backendRestarted(last: LogLine | undefined, next: LogLine | undefined): boolean {
  return last?.id != null && next?.id != null && next.id < last.id
    && Number(next.timestamp_ns) - Number(last.timestamp_ns) > 1e9;
}
