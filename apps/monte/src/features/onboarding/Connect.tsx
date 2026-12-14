import { useEffect, useLayoutEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { Button, Icon, TextField, cx } from "../../ds/index.ts";
import { backendAnswers, backendLabel } from "../../lib/api.ts";
import { isDesktop } from "../../lib/desktop.ts";
import { dataLive, useStore } from "../../lib/store.ts";
import { desktopStatus, probeHost, sshHosts, type DesktopStatus, type Found, type SshHost } from "./intro.ts";
import { sshAdvice, silentBackendAdvice, type SshAdvice } from "../../lib/sshAdvice.ts";
import { connection, type Link } from "./scenes.ts";
import { Card, Item, Scene, Step, type HeadingRef } from "./Step.tsx";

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
export function Connect({ headingRef, onLinked }: HeadingRef & { onLinked: (linked: boolean) => void }) {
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
  const live = useStore(dataLive);
  const search = useRef(0);
  const edited = useRef(false);

  useEffect(() => {
    let alive = true;
    let timer: number;
    const poll = async () => {
      const [status, health] = await Promise.all([
        isDesktop ? desktopStatus() : Promise.resolve(null),
        backendAnswers(),
      ]);
      if (!alive) return;
      setDesktop(status);
      setAnswers(health);
      setNow(Date.now());
      timer = window.setTimeout(poll, 1500);
    };
    void poll();
    return () => { alive = false; window.clearTimeout(timer); };
  }, []);

  // The aliases in ~/.ssh/config, ranked by the port in the form.
  useEffect(() => {
    if (!isDesktop) return;
    setHosts([]);
    let alive = true;
    void sshHosts(Number(port) || 8787).then(found => { if (alive) setHosts(found); });
    return () => { alive = false; };
  }, [port]);

  // Populate only saved settings. Discovery never changes the destination.
  useEffect(() => {
    if (!desktop || filled || edited.current) return;
    setFilled(true);
    if (desktop.settings.remotePort) setPort(String(desktop.settings.remotePort));
    if (desktop.settings.sshHost) setHost(desktop.settings.sshHost);
  }, [desktop, filled]);

  const realPhase = (desktop?.status.phase ?? (isDesktop ? "unset" : "direct")).toLowerCase();
  // A failure, or an attempt, for a host no longer in the field is no longer
  // the news: the field is what the operator is about to connect to.
  const tried = desktop?.status.host ?? "";
  const stale = !!desktop && !desktop.direct && (host.trim() !== desktop.settings.sshHost
    || Number(port) !== desktop.settings.remotePort);
  const phase = stale ? "unset" : realPhase;
  const link: Link = PHASE_LINK[phase] ?? "unset";
  const tunnel = link === "up";
  const data = live && tunnel && !saving;
  const paint = useMemo(() => connection(link, data), [link, data]);
  const linked = data && answers;
  useLayoutEffect(() => { onLinked(!isDesktop || linked); }, [linked, onLinked]);
  useEffect(() => { setUpSince(tunnel ? Date.now() : null); }, [tunnel]);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setSaving(true);
    setError("");
    try {
      const response = await fetch("/__desktop/connection", { method: "POST", signal: AbortSignal.timeout(10000), body: new URLSearchParams({ host: host.trim(), port: port.trim() }) });
      if (!response.ok) setError(await response.text());
      else {
        try { sessionStorage.setItem("monte.connect", "1"); } catch { /* start from Welcome */ }
        location.reload();
        return;
      }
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
  useLayoutEffect(() => {
    setProbes({});
    setProbeNotes({});
    setError("");
    return () => { search.current++; };
  }, [host, port]);

  // Asked for: each host offered is asked, at once, whether the backend is
  // behind it on this port.
  const findBackend = async () => {
    const asked = offered.map(h => h.alias);
    setProbes(Object.fromEntries(asked.map(alias => [alias, "checking" as const])));
    setProbeNotes({});
    const request = ++search.current;
    await Promise.all(asked.map(async alias => {
      const probe = await probeHost(alias, port.trim() || "8787");
      if (request !== search.current) return;
      setProbes(now => ({ ...now, [alias]: probe.found }));
      setProbeNotes(now => ({ ...now, [alias]: probe.detail }));
    }));
  };
  // Red when it failed; otherwise the plain ink, success included.
  const tone = link === "down" ? "critical" : undefined;
  return (
    <Step
      headingRef={headingRef}
      title="Connect to the backend"
      subtitle={isDesktop && !desktop?.direct ? "Through an SSH tunnel, with your own keys." : "Where the strategies report."}
      scene={<Scene paint={paint} tone={tone} label={`The link to the backend: ${link}`} />}
    >
      <Card>
      {isDesktop && !desktop?.direct ? (
        <div className="onboarding__section">
          <form className="onboarding__form" onSubmit={submit}>
            <TextField label="SSH host" placeholder="alias or user@machine" value={host} disabled={saving} onChange={event => { edited.current = true; setHost(event.target.value); }} autoComplete="off" spellCheck={false} autoCapitalize="off" required />
            <TextField label="Remote port" inputMode="numeric" pattern="[0-9]+" value={port} disabled={saving} onChange={event => { edited.current = true; setPort(event.target.value); }} required />
            <Button type="submit" variant={linked ? "secondary" : "primary"} disabled={saving || !host.trim()}>{saving ? "Saving…" : tunnel ? "Reconnect" : "Connect"}</Button>
          </form>
          {offered.length ? (
            <div className="onboarding__hosts" role="group" aria-label="Hosts from ~/.ssh/config">
              <span className="onboarding__hosts-label">
                From your ~/.ssh/config
                {offered.length > 1 ? (
                  <button type="button" className="onboarding__find" disabled={saving || probing || !/^[0-9]+$/.test(port) || Number(port) < 1 || Number(port) > 65535} onClick={() => void findBackend()}>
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
                      disabled={saving} data-tip={probeNotes[h.alias] || undefined} aria-description={probeNotes[h.alias] || undefined}
                      onClick={() => { edited.current = true; setHost(h.alias); }}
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
        <Check state={tunnel && answers ? "done" : tunnel || !isDesktop ? "busy" : "idle"} label="The backend answers" />
        <Check state={data ? "done" : tunnel && answers ? "busy" : "idle"} label="Data arriving" />
      </ul>
      </Card>
      {advice ? <Advice advice={advice} /> : null}
      {error ? <p className="onboarding__error" role="alert">{error}</p> : null}
    </Step>
  );
}

/** What to do, with the command to run once offered to copy. */
function Advice({ advice }: { advice: SshAdvice }) {
  const [result, setResult] = useState("Copy");
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const copy = () => {
    if (!advice.command) return;
    const feedback = (label: string) => {
      window.clearTimeout(timer.current);
      setResult(label);
      timer.current = window.setTimeout(() => setResult("Copy"), 2000);
    };
    if (!navigator.clipboard) return feedback("Copy manually");
    void navigator.clipboard.writeText(advice.command).then(() => feedback("Copied"), () => feedback("Copy manually"));
  };
  return (
    <div className="onboarding__advice" role="status">
      <p>{advice.text}</p>
      {advice.command ? (
        <div className="onboarding__command">
          <code>{advice.command}</code>
          <Button size="sm" variant="ghost" onClick={copy}><span role="status">{result}</span></Button>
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
