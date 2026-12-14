import type { ReactNode } from "react";
import { cx } from "./cx.ts";
import "./UptimeBar.css";

export type UptimeTone = "ok" | "warning" | "critical" | "none";
export interface UptimeSegment { tone: UptimeTone; tip: string }

/**
 * A run of equal bars, oldest on the left, each coloured by how it went.
 * Healthy bars stay grey so a problem is the only colour; unknown ones are
 * hatched. Under them: where the run starts, a summary, and where it ends.
 */
export function UptimeBar({ title, status, segments, start, summary, end, label, compact }: {
  title?: ReactNode;
  status?: ReactNode;
  segments: UptimeSegment[];
  start: string;
  summary: string;
  end: string;
  /** What the bars say, for a screen reader. */
  label: string;
  compact?: boolean;
}) {
  return (
    <div className={cx("ds-uptime", compact && "ds-uptime--compact")}>
      {title != null || status != null ? (
        <div className="ds-uptime__head">
          <span className="ds-uptime__title">{title}</span>
          {status != null ? <span className="ds-uptime__status">{status}</span> : null}
        </div>
      ) : null}
      <div className="ds-uptime__bars" role="img" aria-label={label}>
        {segments.map((segment, i) => (
          <span key={i} className={`ds-uptime__bar ds-uptime__bar--${segment.tone}`} data-tip={segment.tip} />
        ))}
      </div>
      <div className="ds-uptime__foot" aria-hidden>
        <span>{start}</span>
        <span className="ds-uptime__rule" />
        <span>{summary}</span>
        <span className="ds-uptime__rule" />
        <span>{end}</span>
      </div>
    </div>
  );
}
