// The fills and orders in a strategy's log, read back into their parts so they
// can be listed: what happened, on which side, how much, where.

import type { LogLine } from "./types.ts";

export interface OrderEvent {
  key: string;
  action: "Filled" | "Placed" | "Moved" | "Cancelled" | "Rejected";
  instrument: string | null;
  side: "buy" | "sell";
  quantity: number;
  price: number;
  atMs: number;
}

const ACTION: Record<string, OrderEvent["action"]> = {
  fill: "Filled", ack: "Placed", modify_ack: "Moved", cancel_ack: "Cancelled",
  reject: "Rejected", modify_reject: "Rejected", cancel_reject: "Rejected",
};

/** "ACK SUB Ask 70 LIT @ 2.4767 USDC" → placed, sell, 70 at 2.4767. Null for any other line. */
export function orderEvent(line: LogLine): OrderEvent | null {
  const action = ACTION[line.kind ?? ""];
  if (!action) return null;
  const parts = /(?:SUB|CXL|MOD|FILL) (Bid|Ask) ([\d.]+) \S+ @ ([\d.]+)/.exec(line.text ?? "");
  if (!parts) return null;
  return {
    key: String(line.id ?? `${line.timestamp_ns}|${line.text}`),
    action,
    instrument: line.instrument ?? null,
    side: parts[1] === "Bid" ? "buy" : "sell",
    quantity: Number(parts[2]),
    price: Number(parts[3]),
    atMs: Number(line.timestamp_ns) / 1e6,
  };
}

/** The latest `count` fills, or everything else that happened to orders, newest first. */
export function latest(lines: readonly LogLine[], what: "fills" | "orders", count: number): OrderEvent[] {
  const events: OrderEvent[] = [];
  for (let i = lines.length - 1; i >= 0 && events.length < count; i--) {
    if ((lines[i].kind === "fill") !== (what === "fills")) continue;
    const event = orderEvent(lines[i]);
    if (event) events.push(event);
  }
  return events;
}
