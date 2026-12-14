import { createContext, useContext, useEffect, useRef, type ReactNode } from "react";
import { Icon, cx, type IconName } from "../../ds/index.ts";
import { runReveal, type Painter } from "../../ds/dither.ts";
import { SCENE } from "./scenes.ts";

export const SceneDelay = createContext(0);

export function Scene({ paint, tone, label }: { paint: Painter; tone?: "ok" | "critical" | "warning"; label: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const painter = useRef(paint);
  painter.current = paint;
  const delayMs = useContext(SceneDelay);
  useEffect(() => {
    if (!canvas.current) return;
    return runReveal(canvas.current, (ctx, t) => painter.current(ctx, t), { ...SCENE, cell: 2, arriveMs: 1000, delayMs, animate: true });
  }, []);
  return <canvas ref={canvas} className={cx("onboarding__scene", tone && `onboarding__scene--${tone}`)} role="img" aria-label={label} />;
}

export function Step({ headingRef, title, subtitle, children, scene }: { headingRef: React.Ref<HTMLHeadingElement>; title: string; subtitle: ReactNode; children?: ReactNode; scene: ReactNode }) {
  return (
    <section className="onboarding__step">
      <div className="onboarding__plate">{scene}</div>
      <hgroup className="onboarding__heading">
        <h1 id="onboarding-title" ref={headingRef} tabIndex={-1} className="onboarding__title">{title}</h1>
        <p className="onboarding__subtitle">{subtitle}</p>
      </hgroup>
      <div className="onboarding__body">{children}</div>
    </section>
  );
}

export type HeadingRef = { headingRef: React.Ref<HTMLHeadingElement> };

/** The box every step after the welcome keeps its content in: sections, a line between each. */
export function Card({ children }: { children: ReactNode }) {
  return <div className="onboarding__card">{children}</div>;
}

/** A line of a card: an icon, a name and what it means, and maybe a control at the end. */
export function Item({ icon, title, children, aside }: { icon: IconName; title: ReactNode; children?: ReactNode; aside?: ReactNode }) {
  return (
    <div className="onboarding__item">
      <Icon name={icon} size={16} />
      <span className="onboarding__item-text"><b>{title}</b>{children}</span>
      {aside}
    </div>
  );
}
