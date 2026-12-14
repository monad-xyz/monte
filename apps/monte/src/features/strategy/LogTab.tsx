import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { loadLog } from "../../lib/log.ts";
import { Button, useArrivals, Card, CardHeader, EmptyState, Icon, SearchField, Segmented, Switch, cx, useToast } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { countsAsError } from "../../lib/health.ts";
import { setReadingLog, state, useTopics } from "../../lib/store.ts";
import type { LogLine } from "../../lib/types.ts";

type Filter = "all" | "errors" | "fills" | "orders";

/** Block explorer for transaction hashes. */
const TX_EXPLORER = "https://monadvision.com/tx/";

const FILTERS: { value: Filter; label: string; title?: string }[] = [
  { value: "all", label: "All" },
  { value: "errors", label: "Problems", title: "Errors and warnings: feed repairs and dropped log batches are warnings" },
  { value: "fills", label: "Fills" },
  { value: "orders", label: "Orders" },
];

function visible(line: LogLine, filter: Filter, query: string) {
  if (filter === "errors" && line.level !== "error" && line.level !== "warn") return false;
  if (filter === "fills" && !/fill/.test(line.kind ?? "")) return false;
  if (filter === "orders" && !/submit|cancel|modify|ack|reject/.test(line.kind ?? "")) return false;
  if (query && !String(line.text ?? "").toLowerCase().includes(query.toLowerCase())) return false;
  return true;
}

/** A line's identity: its id, or when and what it said for a line without one. */
const lineKey = (line: LogLine) => String(line.id ?? `${line.timestamp_ns}|${line.text}`);

const LEVEL_WORD: Record<string, string> = { error: "Error", race: "Race", warn: "Warning" };

/** Re-renders when the log or its filters change, not on every tick of the page. */
export const LogTab = memo(function LogTab({ strategyId }: { strategyId: string }) {
  useTopics("log");
  const status = state.logStatus.get(strategyId);
  const toast = useToast();
  const [filter, setFilter] = useState<Filter>("all");
  const [query, setQuery] = useState("");
  const [follow, setFollow] = useState(true);
  const list = useRef<HTMLDivElement>(null);

  // Errors count as read only while this log is actually on screen: the tab
  // in front, and the log scrolled into view rather than below the books.
  useEffect(() => {
    let inView = typeof IntersectionObserver === "undefined";
    const sync = () => setReadingLog(document.visibilityState === "visible" && inView ? strategyId : null);
    const observer = typeof IntersectionObserver === "undefined" ? null : new IntersectionObserver(entries => {
      inView = entries.some(entry => entry.isIntersecting);
      sync();
    }, { threshold: 0.25 });
    if (observer && list.current) observer.observe(list.current);
    sync();
    document.addEventListener("visibilitychange", sync);
    return () => {
      observer?.disconnect();
      document.removeEventListener("visibilitychange", sync);
      setReadingLog(null);
    };
  }, [strategyId]);

  const log = state.logs.get(strategyId);
  const lines = useMemo(() => (log ?? []).filter(line => visible(line, filter, query)).slice(-600), [log, filter, query]);
  const keys = useMemo(() => lines.map(lineKey), [lines]);
  // New lines tint briefly; changing strategy or filter is a new list, not news.
  const fresh = useArrivals(keys, `${strategyId}|${filter}|${query}`);

  // Follow the newest line, scrolling only when the lines changed.
  const newest = keys[keys.length - 1];
  useLayoutEffect(() => {
    if (follow && list.current) list.current.scrollTop = list.current.scrollHeight;
  }, [newest, keys.length, follow]);

  const onScroll = () => {
    const el = list.current;
    if (!el) return;
    const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
    if (atBottom !== follow) setFollow(atBottom);
  };

  const copy = (hash: string) => {
    navigator.clipboard?.writeText(hash).then(
      () => toast("Transaction hash copied", "ok", 1800),
      () => toast("Could not copy", "error", 4000),
    );
  };

  return (
    <Card flush>
      <CardHeader
        title="Log"
        subtitle={`${lines.length} ${f.plural(lines.length, "line")}`}
        actions={
          <>
            <Segmented label="Log filter" value={filter} onChange={setFilter} options={FILTERS} />
            <SearchField value={query} onChange={setQuery} placeholder="Filter lines" aria-label="Filter log lines" className="log-search" />
            <Switch checked={follow} onChange={setFollow}>Follow</Switch>
          </>
        }
      />
      {status === "error" ? <div role="alert">Stored log unavailable. Live lines may be incomplete. <Button size="sm" onClick={() => void loadLog(strategyId)}>Retry</Button></div> : null}
      {/* A busy strategy writes several lines a second: not read out as they arrive. */}
      <div className="log" ref={list} onScroll={onScroll} role="log" aria-live="off" aria-label="Strategy log">
        {lines.length === 0 && status !== "error" ? <EmptyState size="inline" title={status !== "ready" ? "Loading log…" : query || filter !== "all" ? "No matching lines" : "No lines yet"} /> : null}
        {lines.map((line, index) => {
          const level = line.level === "error" ? (countsAsError(line) ? "error" : "race") : line.level ?? "info";
          // Order actions take the book's side colours; fills keep their own.
          const kind = line.kind ?? "";
          const tint = level !== "info" || !line.side ? null
            : kind === "fill" ? "fill" : /^(submit|cancel|modify|ack|cancel_ack|modify_ack)$/.test(kind) ? (line.side === "buy" ? "bid" : "ask") : null;
          const hash = line.transaction_hash && /^0x[0-9a-fA-F]{64}$/.test(line.transaction_hash) ? line.transaction_hash : null;
          const key = keys[index];
          return (
            <div
              key={key}
              className={cx("log__line", `log__line--${level}`, tint && `log__line--${tint}`, fresh.has(key) && "is-new")}
              data-tip={line.internal_order_id ? `Order ${line.internal_order_id}` : undefined}
            >
              <span className="log__time">{f.clockMs(Number(line.timestamp_ns) / 1e6)}</span>
              <span className="log__text">
                {LEVEL_WORD[level] ? <span className="sr-only">{LEVEL_WORD[level]}: </span> : null}
                {line.text}
                {line.reject_reason ? <em> {line.reject_reason}</em> : null}
              </span>
              {line.transaction_hash ? (
                <span className="log__tx">
                  {hash ? (
                    <a className="log__hash" href={`${TX_EXPLORER}${hash}`} target="_blank" rel="noopener noreferrer" data-tip="Open in the explorer">
                      {f.shortHash(hash)}
                    </a>
                  ) : <span className="log__hash">{f.shortHash(line.transaction_hash)}</span>}
                  <button type="button" className="log__hash log__hash--copy" aria-label="Copy transaction hash" data-tip="Copy transaction hash" onClick={() => copy(line.transaction_hash!)}>
                    <Icon name="copy" size={12} />
                  </button>
                </span>
              ) : null}
            </div>
          );
        })}
      </div>
    </Card>
  );
});
