// What a strategy's log says its orders did, as the stretches and fills a
// price chart draws: it reaches minutes further back than the moment the
// console started watching. The log has no market prices, only our orders.

import type { LogLine } from "./types.ts";
import type { FillEvent, OrderSpan } from "./marketHistory.ts";

export interface OrderPast {
  /** Oldest first. The ones still open at the end of the log have no `end`. */
  spans: (OrderSpan & { instrument: string })[];
  fills: (FillEvent & { instrument: string })[];
}

const ORDER = /(Bid|Ask) ([\d.]+) \S+ @ ([\d.]+)/;

/**
 * Follows each order of the current run through its lines. `market` is where
 * a line that does not name its market belongs; with null such a line is left
 * out rather than guessed. `timeOf` puts the bot's nanoseconds on the chart's
 * clock.
 */
export function orderPast(
  strategy: string,
  lines: readonly LogLine[],
  market: string | null,
  timeOf: (timestampNs: unknown) => number,
): OrderPast {
  const past: OrderPast = { spans: [], fills: [] };
  /** What is left to fill of each order, and the stretch it is resting in. */
  const orders = new Map<string, { left: number | null; span: OrderSpan | null }>();
  const run = lines.findLastIndex(line => /new session/.test(line.text ?? ""));
  for (let i = run + 1; i < lines.length; i++) {
    const line = lines[i];
    const id = line.internal_order_id;
    const instrument = line.instrument ?? market;
    if (!id || !instrument) continue;
    const t = timeOf(line.timestamp_ns);
    if (!Number.isFinite(t)) continue;
    const parts = ORDER.exec(line.text ?? "");
    const quantity = parts ? Number(parts[2]) : NaN;
    const price = parts ? Number(parts[3]) : NaN;
    const side = parts?.[1] === "Bid" ? "buy" : "sell";
    const order = orders.get(id);
    const end = (outcome: OrderSpan["outcome"]) => {
      if (order?.span) Object.assign(order.span, { end: t, outcome });
    };
    switch (line.kind) {
      case "submit":
        if (parts) orders.set(id, { left: quantity, span: null });
        break;
      case "ack":
      case "modify_ack": {
        if (!parts) break;
        if (line.kind === "modify_ack") end("moved");
        const span = { id, strategy, instrument, side, price, remaining: quantity, filled: 0, start: t, end: null, outcome: "active" } as const;
        past.spans.push({ ...span });
        // An immediate order can fill before it is confirmed: keep what that left.
        const left = line.kind === "ack" ? order?.left ?? quantity : quantity;
        orders.set(id, { left, span: past.spans[past.spans.length - 1] });
        break;
      }
      case "fill": {
        if (!parts) break;
        const left = order?.left == null ? null : order.left - quantity;
        const partial = left != null && left > quantity * 1e-6;
        past.fills.push({ t, strategy, instrument, side, price, quantity, orderId: id, partial });
        if (partial) order!.left = left;
        else {
          end("filled");
          orders.delete(id);
        }
        break;
      }
      case "cancel_ack":
        end("canceled");
        orders.delete(id);
        break;
      case "reject":
        orders.delete(id);
        break;
    }
  }
  return past;
}
