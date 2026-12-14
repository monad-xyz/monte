// The introduction: five steps on the first start of the desktop app, each
// leaving something done or known. It welcomes, connects (the one step that
// cannot be skipped until there is a connection), says what controls can do
// and how Stop is held, asks for notifications in context, and shows the keys
// that matter. Each step's picture is printed in the way the wordmark is.

import { createContext, useContext, useEffect, useId, useLayoutEffect, useRef, useState, type FormEvent, type ReactNode } from "react";
import { Button, Icon, KeyCombo, StatusDot, Switch, TextField, cx, reducedMotion, useToast, type StatusTone } from "../../ds/index.ts";
import { runReveal, type Painter } from "../../ds/dither.ts";
import { apiUrl, backendLabel, controlsEnabled } from "../../lib/api.ts";
import { isDesktop } from "../../lib/desktop.ts";
import { setPref, state, useStore } from "../../lib/store.ts";
import { preloadSounds } from "../../lib/sounds.ts";
import { recheckControls, refusalNote } from "../../app/controls.tsx";
import { toggleNotifications } from "../../app/notifications.ts";
import { desktopStatus, probeHost, sshHosts, type DesktopStatus, type Found, type SshHost } from "./intro.ts";
import { sshAdvice, silentBackendAdvice, type SshAdvice } from "../../lib/sshAdvice.ts";
import { SCENE, alerts, connection, controls, keys, type Link } from "./scenes.ts";
import { GLYPH_PATH, REST_PATH, printIn } from "../../app/BrandMark.tsx";
import type { IconName } from "../../ds/Icon.tsx";
import GradientASCII from "./Backdrop.tsx";
import { GLOW_COLORS } from "../../app/ShellGlow.tsx";
import "./onboarding.css";

const STEPS = ["Welcome", "Connect", "Controls", "Alerts", "Keys"] as const;

/**
 * How long a step's picture waits before it is printed in: on the step after
 * the welcome, until the wordmark has flown up out of its way.
 */
const SceneDelay = createContext(0);
const AFTER_FLIGHT_MS = 450;
/**
 * The backdrop: a glow rising from the floor, in the brand's colours from
 * near-black to light, low enough that the words and pictures stay on black.
 */
/**
 * How long opening monte takes: the floor's glow fills the page by about the
 * middle, when the page under it clears; by the end it has gone out of the top.
 */
const OPEN_MS = 1700;
const CLEAR_AT = 0.45;
/** How long a step takes to go out before the next comes in. */
const TURN_OUT_MS = 160;

/** The wordmark's width on the welcome step, and its height once it has flown to the top. */
const HERO_WIDTH = 150;
const TOP_HEIGHT = 18;
const MARK_RATIO = 1024 / 242;

export function Onboarding({ startAt = 0, onDone }: { startAt?: number; onDone: () => void }) {
  const [step, setStep] = useState(startAt);
  const [linked, setLinked] = useState(!isDesktop);
  const [leaving, setLeaving] = useState(false);
  const theme = useStore(() => state.prefs.theme);
  const [still] = useState(reducedMotion);
  const heading = useRef<HTMLHeadingElement>(null);
  const hero = useRef<HTMLDivElement>(null);
  const top = useRef<HTMLSpanElement>(null);
  const logo = useRef<HTMLDivElement>(null);
  const root = useRef<HTMLDivElement>(null);
  const last = STEPS.length - 1;
  // The connection step holds until there is one; every other can be passed.
  const blocked = step === 1 && !linked;

  // Turning a page: the step goes out towards where it came from, then the
  // next comes in from the side it lies on.
  const [dir, setDir] = useState(1);
  const [turning, setTurning] = useState(false);
  const turn = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(turn.current), []);
  const go = (to: number) => {
    const next = Math.max(0, Math.min(last, to));
    if (next === step) return;
    setDir(next > step ? 1 : -1);
    window.clearTimeout(turn.current);
    if (reducedMotion()) { setStep(next); return; }
    setTurning(true);
    turn.current = window.setTimeout(() => { setTurning(false); setStep(next); }, TURN_OUT_MS);
  };
  const finish = () => {
    if (!linked || leaving) return;
    setPref("introDone", true);
    if (reducedMotion()) onDone();
    else setLeaving(true);
  };

  // Already connected (a later start, or shown again from Settings): any
  // step can be passed from the first one.
  useEffect(() => {
    if (!isDesktop) return;
    void desktopStatus().then(desktop => {
      const phase = desktop?.status.phase.toLowerCase();
      if (phase === "up" || phase === "direct") setLinked(true);
    });
  }, []);

  const previous = useRef(startAt);
  const sceneDelay = previous.current === 0 && step !== 0 ? AFTER_FLIGHT_MS : 0;
  useEffect(() => { previous.current = step; }, [step]);

  // A new step: its heading takes the focus, for screen readers and the keys.
  useEffect(() => { heading.current?.focus({ preventScroll: true }); }, [step]);

  // ← → between steps (not while typing), Esc to the end.
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (leaving) return;
      const typing = event.target instanceof HTMLElement && event.target.matches("input, textarea, select");
      if (event.key === "Escape") {
        event.preventDefault();
        if (typing) (event.target as HTMLElement).blur();
        else finish();
      } else if (!typing && event.key === "ArrowRight" && !blocked) {
        event.preventDefault();
        if (step === last) finish();
        else go(step + 1);
      } else if (!typing && event.key === "ArrowLeft") {
        event.preventDefault();
        go(step - 1);
      }
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  });

  // The wordmark: large on the welcome step, then flown to the top centre for
  // the others. Placed by transform from its large size, so it stays one
  // object that moves; on the first placement and on a resize it jumps.
  const placed = useRef(false);
  useLayoutEffect(() => {
    const mark = logo.current;
    const slot = step === 0 ? hero.current : top.current;
    if (!mark || !slot || leaving) return;
    const place = (animate: boolean) => {
      const box = slot.getBoundingClientRect();
      mark.classList.toggle("is-flying", animate && !reducedMotion());
      mark.style.transform = `translate(${box.left}px, ${box.top}px) scale(${box.width / HERO_WIDTH})`;
    };
    place(placed.current);
    placed.current = true;
    const onResize = () => place(false);
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, [step, leaving]);

  // Printed in once, as the console's wordmark is.
  const letters = useRef<SVGGElement>(null);
  const svg = useRef<SVGSVGElement>(null);
  const maskId = `intro-mark-${useId().replace(/[^a-zA-Z0-9_-]/g, "")}`;
  useLayoutEffect(() => {
    if (!svg.current || !letters.current || reducedMotion()) return;
    const run = printIn(svg.current, letters.current, maskId, { delayMs: 200, durationMs: 1200 });
    return () => run.stop();
  }, [maskId]);

  // The end: the glow on the floor rises until it fills the page, the page
  // clears under it, and it goes on up and out, uncovering the console from the
  // bottom; meanwhile the wordmark flies to its place there and settles.
  useLayoutEffect(() => {
    if (!leaving) return;
    const mark = logo.current;

    const home = document.querySelector<SVGSVGElement>(".sidenav__brand .brand__mark");
    const homeBox = home?.getBoundingClientRect();
    const word = home?.closest<HTMLElement>(".brand__word") ?? null;
    if (mark && home && homeBox && homeBox.width > 0) {
      // Folded to its "m", the console's mark shows the first letter only.
      const rest = home.querySelector(".brand__rest");
      mark.classList.toggle("is-folded", rest ? getComputedStyle(rest).opacity === "0" : false);
      if (word) word.style.visibility = "hidden";
      mark.classList.add("is-landing");
      mark.style.transform = `translate(${homeBox.left}px, ${homeBox.top}px) scale(${homeBox.width / HERO_WIDTH})`;
    } else if (mark) {
      mark.classList.add("is-fading");
    }

    const timers = [
      window.setTimeout(() => root.current?.classList.add("is-open"), OPEN_MS * CLEAR_AT),
      window.setTimeout(() => {
        if (word) word.style.visibility = "";
        onDone();
      }, OPEN_MS + 40),
    ];
    return () => {
      timers.forEach(window.clearTimeout);
      if (word) word.style.visibility = "";
    };
  }, [leaving, onDone]);

  return (
    <div ref={root} className={cx("onboarding", isDesktop && "onboarding--desktop", leaving && "is-leaving")} role="dialog" aria-modal="true" aria-labelledby="onboarding-title">
      {still ? null : <Floor rising={leaving} light={theme === "light"} />}
      {/* The window moves by this bar, as by the console's title bar it covers. */}
      <header className="onboarding__top" data-tauri-drag-region="">
        <span className="onboarding__corner">
          {step < last && linked ? <Button variant="ghost" size="sm" onClick={finish}>Skip</Button> : null}
        </span>
        <span ref={top} className="onboarding__top-slot" style={{ width: TOP_HEIGHT * MARK_RATIO, height: TOP_HEIGHT }} aria-hidden="true" />
        <Progress step={step} />
      </header>
      <main className="onboarding__main">
        <div className={cx("onboarding__inner", turning && "is-turning")} style={{ "--dir": dir } as React.CSSProperties}>
          <SceneDelay.Provider value={sceneDelay}>
          {step === 0 ? <Welcome headingRef={heading} heroRef={hero} /> : null}
          {step === 1 ? <Connect headingRef={heading} onLinked={setLinked} /> : null}
          {step === 2 ? <Controls headingRef={heading} /> : null}
          {step === 3 ? <Alerts headingRef={heading} /> : null}
          {step === 4 ? <Keys headingRef={heading} /> : null}
          </SceneDelay.Provider>
        </div>
      </main>
      <footer className="onboarding__bottom">
        {step > 0 ? <Button variant="secondary" onClick={() => go(step - 1)}>Back</Button> : <span />}
        {step < last
          ? <Button variant="primary" disabled={blocked} onClick={() => go(step + 1)}>{step === 0 ? "Start" : "Next"}</Button>
          : <Button variant="primary" disabled={!linked} onClick={finish}>Open monte</Button>}
      </footer>
      <div ref={logo} className="onboarding__logo" style={{ width: HERO_WIDTH }} aria-hidden="true">
        <svg ref={svg} viewBox="0 0 1024 242" width={HERO_WIDTH} height={HERO_WIDTH / MARK_RATIO} fill="currentColor">
          <g ref={letters}>
            <path fillRule="evenodd" clipRule="evenodd" d={GLYPH_PATH} />
            <path className="onboarding__logo-rest" fillRule="evenodd" clipRule="evenodd" d={REST_PATH} />
          </g>
        </svg>
      </div>
    </div>
  );
}

/** Five lines that fill as the steps go by. */
function Progress({ step }: { step: number }) {
  return (
    <div className="onboarding__progress">
      <ol className="onboarding__cells" aria-label={`Step ${step + 1} of ${STEPS.length}: ${STEPS[step]}`}>
        {STEPS.map((name, i) => (
          <li key={name} className={cx("onboarding__cell", i < step && "is-done", i === step && "is-current")} aria-hidden="true" />
        ))}
      </ol>
    </div>
  );
}

/** A step's picture, printed in when the step opens. */
/** A share of the way from a to b, eased at both ends; 0 before a, 1 after b. */
function phase(p: number, a: number, b: number) {
  const x = Math.max(0, Math.min(1, (p - a) / (b - a)));
  return x < 0.5 ? 4 * x * x * x : 1 - (-2 * x + 2) ** 3 / 2;
}

/**
 * The glow on the floor, behind everything. When monte opens it rises in one
 * movement: it climbs, grows and brightens until it fills the page; the page
 * clears under it; and it goes on up and out of the top, its lower edge
 * uncovering the console from the bottom as it goes.
 */
function Floor({ rising, light }: { rising: boolean; light: boolean }) {
  const [p, setP] = useState(0);
  useEffect(() => {
    if (!rising) return;
    const begin = performance.now();
    let frame = 0;
    const tick = (now: number) => {
      const x = Math.min(1, (now - begin) / OPEN_MS);
      setP(x);
      if (x < 1) frame = requestAnimationFrame(tick);
    };
    frame = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(frame);
  }, [rising]);
  const up = phase(p, 0, 0.5);
  const away = phase(p, 0.42, 1);
  // The mask: clear below `tail`, full from 30% above it to 44% under `head`, clear above `head`.
  const head = 62 + up * 200;
  const tail = -40 + away * 170;
  const mask = `linear-gradient(to top, transparent ${tail}%, #000 ${tail + 30}%, #000 ${head - 44}%, transparent ${head}%)`;
  return (
    <GradientASCII
      className="onboarding__backdrop"
      aria-hidden="true"
      style={{ maskImage: mask, WebkitMaskImage: mask }}
      shape="rise"
      colors={GLOW_COLORS}
      cellSize={11}
      scale={1 + up * 1.5}
      lift={up * 0.75 + away * 0.75}
      gradientOpacity={0.55 + up * 0.45}
      glyphOpacity={0.5 + up * 0.35}
      glow={0.12}
      fontFamily={'"Roboto Mono", ui-monospace, monospace'}
      lightMode={light}
    />
  );
}

function Scene({ paint, tone, label }: { paint: Painter; tone?: "ok" | "critical" | "warning"; label: string }) {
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

function Step({ headingRef, title, subtitle, children, scene }: { headingRef: React.Ref<HTMLHeadingElement>; title: string; subtitle: ReactNode; children?: ReactNode; scene: ReactNode }) {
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

type HeadingRef = { headingRef: React.Ref<HTMLHeadingElement> };

/** The box every step after the welcome keeps its content in: sections, a line between each. */
function Card({ children }: { children: ReactNode }) {
  return <div className="onboarding__card">{children}</div>;
}

/** A line of a card: an icon, a name and what it means, and maybe a control at the end. */
function Item({ icon, title, children, aside }: { icon: IconName; title: ReactNode; children?: ReactNode; aside?: ReactNode }) {
  return (
    <div className="onboarding__item">
      <Icon name={icon} size={16} />
      <span className="onboarding__item-text"><b>{title}</b>{children}</span>
      {aside}
    </div>
  );
}

function Welcome({ headingRef, heroRef }: HeadingRef & { heroRef: React.Ref<HTMLDivElement> }) {
  // The wordmark itself is drawn over this place, so it can fly on from here.
  const scene = <div ref={heroRef} className="onboarding__hero" style={{ width: HERO_WIDTH, height: HERO_WIDTH / MARK_RATIO }} role="img" aria-label="monte" />;
  return (
    <Step headingRef={headingRef} title="The console for market making" subtitle="Watch your strategies live, and steer them." scene={scene} />
  );
}

const MAX_OFFERED = 6;

const PROBE_LABEL: Record<Found | "checking", string> = {
  checking: "asking…",
  backend: "backend here",
  noBackend: "no backend on this port",
  unreachable: "cannot log in",
};

const PHASE_LINK: Record<string, Link> = { unset: "unset", connecting: "connecting", up: "up", direct: "up", down: "down" };

/**
 * The server to connect to, and the connection coming up as it really does:
 * the tunnel, the viewer answering through it, the first data arriving.
 */
function Connect({ headingRef, onLinked }: HeadingRef & { onLinked: (linked: boolean) => void }) {
  const [desktop, setDesktop] = useState<DesktopStatus | null>(null);
  const [host, setHost] = useState("");
  const [port, setPort] = useState("8787");
  const [filled, setFilled] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const [answers, setAnswers] = useState(false);
  const [hosts, setHosts] = useState<SshHost[]>([]);
  // What each host answered when asked for the backend, by alias.
  const [probes, setProbes] = useState<Record<string, Found | "checking">>({});
  const [probeNotes, setProbeNotes] = useState<Record<string, string>>({});
  // When the tunnel came up, to tell a backend still starting from one not there.
  const [upSince, setUpSince] = useState<number | null>(null);
  const [now, setNow] = useState(() => Date.now());
  const data = useStore(() => state.connection.lastEventMs != null);

  useEffect(() => {
    let alive = true;
    const poll = async () => {
      const [status, health] = await Promise.all([
        isDesktop ? desktopStatus() : Promise.resolve(null),
        fetch(apiUrl("/healthz"), { cache: "no-store" }).then(r => r.ok, () => false),
      ]);
      if (!alive) return;
      setDesktop(status);
      setAnswers(health);
      setNow(Date.now());
    };
    void poll();
    const timer = window.setInterval(() => void poll(), 1000);
    return () => { alive = false; window.clearInterval(timer); };
  }, []);

  // The aliases in ~/.ssh/config, read once: the likeliest first.
  useEffect(() => {
    if (!isDesktop) return;
    let alive = true;
    void sshHosts(Number(port) || 8787).then(found => { if (alive) setHosts(found); });
    return () => { alive = false; };
    // Read once: the ranking by port is a hint, not a filter.
  }, []);

  // What was saved; with nothing saved, the one host that already forwards
  // the viewer, or the only host there is. Filled, never connected: Connect
  // stays the operator's.
  useEffect(() => {
    if (!desktop || filled) return;
    setFilled(true);
    if (desktop.settings.remotePort) setPort(String(desktop.settings.remotePort));
    if (desktop.settings.sshHost) setHost(desktop.settings.sshHost);
  }, [desktop, filled]);
  useEffect(() => {
    if (!filled || host || desktop?.settings.sshHost) return;
    const likely = hosts.filter(h => h.forwardsViewer);
    const guess = likely.length === 1 ? likely[0] : hosts.length === 1 ? hosts[0] : null;
    if (guess) setHost(guess.alias);
    // Only when the list arrives or the saved settings are known.
  }, [filled, hosts]);

  const realPhase = (desktop?.status.phase ?? (isDesktop ? "unset" : "direct")).toLowerCase();
  // A failure, or an attempt, for a host no longer in the field is no longer
  // the news: the field is what the operator is about to connect to.
  const tried = desktop?.status.host ?? "";
  const stale = isDesktop && !desktop?.direct && tried !== "" && host.trim() !== tried && (realPhase === "down" || realPhase === "connecting");
  const phase = stale ? "unset" : realPhase;
  const link: Link = PHASE_LINK[phase] ?? "unset";
  const tunnel = link === "up";
  const linked = tunnel && answers;
  useEffect(() => { onLinked(!isDesktop || linked); }, [linked, onLinked]);
  useEffect(() => { setUpSince(tunnel ? Date.now() : null); }, [tunnel]);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setSaving(true);
    setError("");
    try {
      const response = await fetch("/__desktop/connection", { method: "POST", body: new URLSearchParams({ host: host.trim(), port: port.trim() }) });
      if (!response.ok) setError(await response.text());
    } catch (failure) {
      setError((failure as Error).message);
    }
    setSaving(false);
  };

  const staleNote = stale && realPhase === "down" ? `${tried} did not connect` : "";
  const down = phase === "down" ? `${desktop?.status.detail || "ssh stopped"}${desktop?.status.retryIn ? ` · trying again in ${desktop.status.retryIn}s` : ""}` : "";
  // What to do about it: from what ssh said, or a backend silent behind an open tunnel.
  const advice: SshAdvice | null = phase === "down"
    ? sshAdvice(desktop?.status.detail ?? "", desktop?.status.host || host)
    : tunnel && !answers && upSince != null && now - upSince > 5000 ? silentBackendAdvice(port) : null;
  // While typing, the hosts that match; once the field holds one, all of them.
  const chosen = host.trim();
  const typed = hosts.some(h => h.alias === chosen) ? "" : chosen.toLowerCase();
  const offered = hosts.filter(h => !typed || h.alias.toLowerCase().includes(typed) || h.hostName?.toLowerCase().includes(typed)).slice(0, MAX_OFFERED);
  const probing = Object.values(probes).includes("checking");
  // What hosts answered was for the port asked about.
  useEffect(() => { setProbes({}); setProbeNotes({}); }, [port]);

  // Asked for: each host offered is asked, at once, whether the backend is
  // behind it on this port. The one that has it, if only one, is filled in.
  const findBackend = async () => {
    const asked = offered.map(h => h.alias);
    setProbes(Object.fromEntries(asked.map(alias => [alias, "checking" as const])));
    setProbeNotes({});
    const answers = await Promise.all(asked.map(async alias => {
      const probe = await probeHost(alias, port.trim() || "8787");
      setProbes(now => ({ ...now, [alias]: probe.found }));
      setProbeNotes(now => ({ ...now, [alias]: probe.detail }));
      return { alias, found: probe.found };
    }));
    const with_ = answers.filter(a => a.found === "backend");
    if (with_.length === 1) setHost(with_[0].alias);
  };
  // Red when it failed; otherwise the plain ink, success included.
  const tone = link === "down" ? "critical" : undefined;
  return (
    <Step
      headingRef={headingRef}
      title="Connect to the backend"
      subtitle={isDesktop && !desktop?.direct ? "Through an SSH tunnel, with your own keys." : "Where the strategies report."}
      scene={<Scene paint={connection(link, data)} tone={tone} label={`The link to the backend: ${link}`} />}
    >
      <Card>
      {isDesktop && !desktop?.direct ? (
        <div className="onboarding__section">
          <form className="onboarding__form" onSubmit={submit}>
            <TextField label="SSH host" placeholder="alias or user@machine" value={host} onChange={event => setHost(event.target.value)} autoComplete="off" spellCheck={false} autoCapitalize="off" required />
            <TextField label="Remote port" inputMode="numeric" pattern="[0-9]+" value={port} onChange={event => setPort(event.target.value)} required />
            <Button type="submit" variant={linked ? "secondary" : "primary"} disabled={saving || !host.trim()}>{saving ? "Saving…" : tunnel ? "Reconnect" : "Connect"}</Button>
          </form>
          {offered.length ? (
            <div className="onboarding__hosts" role="group" aria-label="Hosts from ~/.ssh/config">
              <span className="onboarding__hosts-label">
                From your ~/.ssh/config
                {offered.length > 1 ? (
                  <button type="button" className="onboarding__find" disabled={probing || !port.trim()} onClick={() => void findBackend()}>
                    <Icon name="search" size={11} />
                    {probing ? "Looking…" : `Find the backend on port ${port.trim() || 8787}`}
                  </button>
                ) : null}
              </span>
              <div className="onboarding__host-list">
                {offered.map(h => {
                  const probe = probes[h.alias];
                  const tag = probe ? PROBE_LABEL[probe] : h.forwardsViewer ? `forwards ${port || 8787}` : "";
                  return (
                    <button
                      key={h.alias}
                      type="button"
                      className={cx("onboarding__host", h.alias === chosen && "is-selected", probe && `is-${probe}`)}
                      aria-pressed={h.alias === chosen}
                      title={probeNotes[h.alias] || undefined}
                      onClick={() => setHost(h.alias)}
                    >
                      <span className="onboarding__host-alias">{h.alias}</span>
                      {tag ? <span className="onboarding__host-tag">{tag}</span> : null}
                      <span className="onboarding__host-meta">{h.hostName || h.user ? `${h.user ? `${h.user}@` : ""}${h.hostName ?? h.alias}` : ""}</span>
                      <span className="onboarding__host-mark" aria-hidden="true">{h.alias === chosen ? <Icon name="check" size={11} /> : null}</span>
                    </button>
                  );
                })}
              </div>
            </div>
          ) : hosts.length === 0 ? (
            <p className="onboarding__muted">No hosts in ~/.ssh/config: type <code>user@machine</code>, as you would after <code>ssh</code>.</p>
          ) : null}
        </div>
      ) : (
        <div className="onboarding__items">
          <Item icon="monitor" title={isDesktop ? "Started with a backend of its own" : "Served with its backend"}><code>{desktop?.status.detail || backendLabel}</code></Item>
        </div>
      )}
      <ul className="onboarding__checks onboarding__foot" aria-live="polite">
        {isDesktop ? <Check state={tunnel ? "done" : link === "down" ? "failed" : link === "connecting" ? "busy" : "idle"} label={desktop?.direct ? "Backend address set" : "SSH tunnel open"} detail={down} note={staleNote} /> : null}
        <Check state={answers ? "done" : tunnel || !isDesktop ? "busy" : "idle"} label="The backend answers" />
        <Check state={data ? "done" : answers ? "busy" : "idle"} label="Data arriving" />
      </ul>
      </Card>
      {advice ? <Advice advice={advice} /> : null}
      {error ? <p className="onboarding__error" role="alert">{error}</p> : null}
    </Step>
  );
}

/** What to do, with the command to run once offered to copy. */
function Advice({ advice }: { advice: SshAdvice }) {
  const [copied, setCopied] = useState(false);
  const copy = () => {
    if (!advice.command) return;
    void navigator.clipboard?.writeText(advice.command).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1500); }, () => {});
  };
  return (
    <div className="onboarding__advice" role="status">
      <p>{advice.text}</p>
      {advice.command ? (
        <div className="onboarding__command">
          <code>{advice.command}</code>
          <Button size="sm" variant="ghost" onClick={copy}>{copied ? "Copied" : "Copy"}</Button>
        </div>
      ) : null}
    </div>
  );
}

function Check({ state: now, label, detail, note }: { state: "idle" | "busy" | "done" | "failed"; label: string; detail?: string; note?: string }) {
  const icon = now === "done" ? "check" : now === "failed" ? "critical" : null;
  return (
    <li className={cx("onboarding__check", `is-${now}`)}>
      <span className="onboarding__check-mark" aria-hidden="true">{icon ? <Icon name={icon} size={14} /> : null}</span>
      <span>{label}<span className="sr-only">: {{ idle: "not yet", busy: "in progress", done: "done", failed: "failed" }[now]}</span>{detail ? <small>{detail}</small> : null}{note ? <small className="onboarding__check-note">{note}</small> : null}</span>
    </li>
  );
}

const RULES: { icon: IconName; title: string; text: string }[] = [
  { icon: "stop", title: "Confirm Stop", text: "Hold Stop in the side panel or confirm it in a dialog." },
  { icon: "sliders", title: "Changes ask first", text: "Modes and limits show what changes before they go." },
  { icon: "shield", title: "Check the reported mode", text: "With old data you can request Stop. Verify that it took effect." },
];

function Controls({ headingRef }: HeadingRef) {
  const access = useStore(() => state.access);
  const refused = useStore(() => state.controlsRefused);
  const [checking, setChecking] = useState(false);
  const verdict: { tone: StatusTone; label: string; text: ReactNode } = !controlsEnabled
    ? { tone: "neutral", label: "Read only", text: <>Start with <code>MONTE_CONTROLS=1</code> to send controls.</> }
    : refused
      ? { tone: "warning", label: "Refused", text: refusalNote(refused) }
      : access !== "available"
        ? { tone: "warning", label: access === "checking" ? "Checking" : "Unverified", text: "Waiting for backend verification." }
        : { tone: "ok", label: "Controls on", text: "This console can change modes and limits." };
  return (
    <Step headingRef={headingRef} title="Controls, and how Stop works" subtitle="What this console can change, and what asks first." scene={<Scene paint={controls} label="A pointer holding the Stop button until it stops" />}>
      <Card>
        <div className="onboarding__items">
          {RULES.map(rule => <Item key={rule.title} icon={rule.icon} title={rule.title}>{rule.text}</Item>)}
        </div>
        <div className="onboarding__foot onboarding__verdict">
          <StatusDot tone={verdict.tone} />
          <span className="onboarding__verdict-text"><b>{verdict.label}</b> {verdict.text}</span>
          {controlsEnabled && refused ? (
            <Button size="sm" variant="ghost" disabled={checking} onClick={async () => { setChecking(true); await recheckControls(); setChecking(false); }}>{checking ? "Checking…" : "Check again"}</Button>
          ) : null}
        </div>
      </Card>
    </Step>
  );
}

function Alerts({ headingRef }: HeadingRef) {
  const toast = useToast();
  const notify = useStore(() => state.prefs.notify);
  const sounds = useStore(() => state.prefs.sounds);
  return (
    <Step headingRef={headingRef} title="Alerts that reach you" subtitle="Critical alerts, even with monte in the background." scene={<Scene paint={alerts} label="A critical alert arriving as a system notification" />}>
      <Card>
        <div className="onboarding__items">
          <Item icon="bell" title="System notifications" aside={<Switch checked={notify} onChange={() => void toggleNotifications(toast)}><span className="sr-only">System notifications</span></Switch>}>
            The system asks for permission once.
          </Item>
          <Item icon="bolt" title="Sounds for click trading" aside={<Switch checked={sounds} onChange={on => { if (on) preloadSounds(); setPref("sounds", on); }}><span className="sr-only">Sounds for click trading</span></Switch>}>
            When it is armed or disarmed, and when an order is placed or not.
          </Item>
        </div>
        <p className="onboarding__foot onboarding__muted">Both stay in Settings → General.</p>
      </Card>
    </Step>
  );
}

const KEYS: { keys: string; label: string }[] = [
  { keys: "mod+k", label: "Search or run a command, from anywhere" },
  { keys: "g o", label: "Back to the overview" },
  { keys: "n", label: "The next strategy that needs attention" },
  { keys: "j", label: "Next strategy (k, the previous one)" },
  { keys: "c", label: "A strategy's controls" },
  { keys: "?", label: "Every shortcut" },
];

function Keys({ headingRef }: HeadingRef) {
  return (
    <Step headingRef={headingRef} title="The keys that matter" subtitle="Six to start with; ? shows every one." scene={<Scene paint={keys} label="Command K opening the command palette" />}>
      <Card>
      <dl className="onboarding__keys onboarding__section">
        {KEYS.map(key => (
          <div key={key.keys}>
            <dt><KeyCombo keys={key.keys} /></dt>
            <dd>{key.label}</dd>
          </div>
        ))}
      </dl>
      <p className="onboarding__foot onboarding__muted">This introduction stays in Settings → General.</p>
      </Card>
    </Step>
  );
}
