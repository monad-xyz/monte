import { useRef } from "react";
import "./ResizeHandle.css";

/** Past the limits the edge follows the pointer less and less. */
function rubber(over: number): number {
  return Math.sign(over) * 6 * Math.sqrt(Math.abs(over));
}

/**
 * The edge of a panel on the right that can be dragged to resize it. A 1px
 * line in a wider grab area; its grip shows once the pointer rests on it.
 * Beyond the limits it resists, and pulled well past the minimum it folds the
 * panel. On release it settles at the nearest allowed width. Double click
 * restores the default; arrow keys step (Shift for bigger steps).
 *
 * While dragging it only calls `onLive`, which should write the width to the
 * page directly; `onCommit` gets the final width once.
 */
export function ResizeHandle({ value, min, max, initial, label, onLive, onCommit, onFold }: {
  value: number;
  min: number;
  max: number;
  initial: number;
  label: string;
  onLive: (width: number) => void;
  onCommit: (width: number) => void;
  onFold: () => void;
}) {
  const drag = useRef<{ x: number; start: number; width: number; moved: boolean } | null>(null);
  const handle = useRef<HTMLDivElement>(null);
  const FOLD_AT = 72;

  const clamp = (w: number) => Math.min(max, Math.max(min, w));
  // The page animates the width once the drag has ended.
  const settle = (width: number) => {
    onLive(width);
    onCommit(width);
  };

  return (
    <div
      ref={handle}
      className="ds-resize"
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      aria-valuemin={min}
      aria-valuemax={max}
      aria-valuenow={Math.round(value)}
      tabIndex={0}
      data-tip={`${label}. Double click to reset`}
      onPointerDown={event => {
        if (event.button !== 0) return;
        event.preventDefault();
        handle.current?.setPointerCapture?.(event.pointerId);
        drag.current = { x: event.clientX, start: value, width: value, moved: false };
        handle.current?.setAttribute("data-dragging", "true");
        document.documentElement.dataset.resizing = "true";
      }}
      onPointerMove={event => {
        const d = drag.current;
        if (!d) return;
        // The panel is on the right: moving left makes it wider.
        const raw = d.start + (d.x - event.clientX);
        if (!d.moved && Math.abs(d.x - event.clientX) < 3) return;
        d.moved = true;
        const shown = raw < min ? min + rubber(raw - min) : raw > max ? max + rubber(raw - max) : raw;
        d.width = raw;
        handle.current?.setAttribute("data-fold", String(raw < min - FOLD_AT));
        onLive(shown);
      }}
      onPointerUp={() => {
        const d = drag.current;
        drag.current = null;
        handle.current?.removeAttribute("data-dragging");
        handle.current?.removeAttribute("data-fold");
        delete document.documentElement.dataset.resizing;
        if (!d || !d.moved) return;
        if (d.width < min - FOLD_AT) {
          onLive(d.start);
          onFold();
          return;
        }
        settle(clamp(d.width));
      }}
      onPointerCancel={() => {
        const d = drag.current;
        drag.current = null;
        handle.current?.removeAttribute("data-dragging");
        handle.current?.removeAttribute("data-fold");
        delete document.documentElement.dataset.resizing;
        if (d) settle(d.start);
      }}
      onDoubleClick={() => settle(initial)}
      onKeyDown={event => {
        const step = event.shiftKey ? 64 : 16;
        const next = event.key === "ArrowLeft" ? value + step
          : event.key === "ArrowRight" ? value - step
            : event.key === "Home" ? min
              : event.key === "End" ? max
                : event.key === "Enter" ? initial : null;
        if (next == null) return;
        event.preventDefault();
        // From the keyboard the change is immediate.
        onLive(clamp(next));
        onCommit(clamp(next));
      }}
    />
  );
}
