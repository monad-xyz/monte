import { useEffect, useLayoutEffect, useRef, type HTMLAttributes, type ReactNode, type Ref } from "react";
import { cx } from "./cx.ts";
import { markFade } from "./scrollFade.ts";
import "./ScrollArea.css";

/**
 * A box that scrolls down when it holds too much, and fades at the end where
 * there is more, so a list cut by its card reads as going on.
 */
export function ScrollArea({ as: Tag = "div", className, children, outerRef, ...rest }: HTMLAttributes<HTMLElement> & {
  as?: "div" | "ul";
  children: ReactNode;
  outerRef?: Ref<HTMLDivElement>;
}) {
  const ref = useRef<HTMLElement | null>(null);
  // Content changes with every render, so the fade is measured after each.
  useLayoutEffect(() => markFade(ref.current, "y"));
  useEffect(() => {
    const el = ref.current;
    if (!el || typeof ResizeObserver !== "function") return;
    // Up to its limit the box grows with its content; past it, the content alone does.
    const observer = new ResizeObserver(() => markFade(el, "y"));
    observer.observe(el);
    for (const child of el.children) observer.observe(child);
    return () => observer.disconnect();
  }, []);
  return (
    <Tag
      ref={(el: HTMLElement | null) => {
        ref.current = el;
        if (typeof outerRef === "function") outerRef(el as HTMLDivElement | null);
        else if (outerRef) (outerRef as { current: HTMLElement | null }).current = el;
      }}
      className={cx("ds-scroll-area", className)}
      onScroll={event => markFade(event.currentTarget, "y")}
      {...rest}
    >
      {children}
    </Tag>
  );
}
