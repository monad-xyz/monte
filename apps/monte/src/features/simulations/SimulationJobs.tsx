import { useCallback, useEffect, useRef, useState } from "react";
import { Button, Card, Modal, NativeSelect, Notice, Tag, useConfirm, useToast } from "../../ds/index.ts";
import { duration, plural } from "../../lib/format.ts";
import { setCompare, setHistory, setSimulationSource } from "../../lib/simulations.ts";
import { dataLive, state, useStore } from "../../lib/store.ts";
import { navigate } from "../../app/router.ts";
import { comparisonIds, fetchRunner, readReport, running, stages, type Job, type Plan, type Runner } from "./jobs.ts";
import { saveRun } from "./library.ts";
import { PHASES, replayUtc } from "./research.ts";
import "./jobs.css";

function Launch({ plans, warning, onStart, onClose }: {
  plans: Plan[]; warning: string; onStart: (plan: Plan) => void; onClose: () => void;
}) {
  const [id, setId] = useState(plans[0].id);
  const plan = plans.find(item => item.id === id)!;
  return (
    <Modal label="Run simulation" onClose={onClose} className="sim-launch">
      <div className="ds-modal__body">
        <h2 className="ds-modal__title">Run simulation</h2>
        <p className="ds-modal__text">Runs locally, without placing live orders. Keep the local mock running until you save the results.</p>
        {warning && <Notice tone="warning">{warning}</Notice>}
        {plans.length > 1 && <NativeSelect label="Simulation plan" value={id} onChange={setId}
          options={plans.map(item => ({ value: item.id, label: item.available ? item.title : `${item.title} · Preview only` }))} />}
        <div className="sim-launch__plan" aria-live="polite">
          <div className="sim-jobs__line">
            <Tag outline>{plan.demo ? "Synthetic demo" : "Recorded data"}</Tag>
            {plan.phase !== "unspecified" && <Tag outline>{PHASES[plan.phase]}</Tag>}
          </div>
          {plans.length === 1 && <strong>{plan.title}</strong>}
          <p>{plan.hypothesis}</p>
          <dl className="sim__notes">
            {plan.dataset && <div><dt>Dataset</dt><dd>{plan.dataset}</dd></div>}
            <div><dt>Window (UTC)</dt><dd>{replayUtc(plan.start)} → {replayUtc(plan.end)}</dd></div>
            {plan.cutoff && <div><dt>Training end (UTC)</dt><dd>{replayUtc(plan.cutoff)}</dd></div>}
            {plan.parameters && <div><dt>Parameters</dt><dd>{plan.parameters}</dd></div>}
            {plan.revision && <div><dt>Revision</dt><dd>{plan.revision}</dd></div>}
            <div><dt>Instruments</dt><dd>{plan.instruments.join(", ")}</dd></div>
            <div><dt>Cases ({plan.cases.length})</dt><dd>{plan.cases.join(", ")}</dd></div>
            {plan.baseline && <div><dt>Baseline</dt><dd>{plan.baseline}</dd></div>}
            {plan.limitations && <div><dt>Limitations</dt><dd>{plan.limitations}</dd></div>}
          </dl>
          {!plan.available && <Notice tone="warning">Preview only. Reopen this dialog when the local simulator is available. You can still run the synthetic demo.</Notice>}
        </div>
      </div>
      <div className="ds-modal__footer">
        <Button variant="ghost" onClick={onClose}>Cancel</Button>
        <Button variant="primary" icon="play" disabled={!plan.available} onClick={() => onStart(plan)}>{plan.demo ? "Start demo" : "Start simulation"}</Button>
      </div>
    </Modal>
  );
}

function JobRow({ job, busy, onCancel, onOpen }: {
  job: Job; busy: string; onCancel: () => void; onOpen: () => void;
}) {
  const active = running(job);
  const tone = job.status === "completed" ? "ok" : job.status === "failed" ? "critical" : active ? "accent" : "neutral";
  const elapsed = duration((job.ended ?? Date.now()) - job.started);
  return (
    <div className="sim-jobs__row">
      <div className="sim-jobs__copy">
        <div className="sim-jobs__line">
          <span role="status"><Tag tone={tone}>{stages[job.status]}</Tag></span>
          <strong>{job.plan.title}</strong>
        </div>
        <div className="sim-jobs__meta">
          {job.plan.demo ? "Synthetic demo" : "Offline replay"} · {job.plan.cases.length} {plural(job.plan.cases.length, "case")}
          {" · "}{new Date(job.started).toISOString().slice(11, 19)} UTC · {elapsed}
          {job.fills != null && ` · ${job.fills} of 24 fills`}
        </div>
        {job.error && <p role="alert">{job.error}</p>}
      </div>
      {active && <Button size="sm" disabled={!!busy || job.status === "cancelling"} onClick={onCancel}>Cancel run</Button>}
      {job.status === "completed" && <Button size="sm" iconRight="arrowRight" disabled={!!busy}
        data-tip={job.plan.cases.length > 1 ? "Save all cases and replace the current comparison." : "Save to Imported and open the case."}
        busy={busy === job.id} onClick={onOpen}>Save &amp; review</Button>}
    </div>
  );
}

type JobProps = { onCompare: (ids: string[]) => void };

export function SimulationJobs({ onCompare }: JobProps) {
  const mock = useStore(() => state.environment === "Mock");
  const live = useStore(dataLive);
  if (!mock) return null;
  return live ? <LocalRunner onCompare={onCompare} /> : <Notice tone="warning">Local runner disconnected. Reconnect to check the latest run.</Notice>;
}

function LocalRunner({ onCompare }: JobProps) {
  const [runner, setRunner] = useState<Runner>();
  const [launch, setLaunch] = useState<Runner>();
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [offline, setOffline] = useState("");
  const [refresh, setRefresh] = useState(0);
  const confirm = useConfirm();
  const toast = useToast();
  const operation = useRef<AbortController | null>(null);
  const panel = useRef<HTMLDivElement>(null);
  const close = useCallback(() => setLaunch(undefined), []);
  const latest = runner?.jobs[0];
  const active = running(latest);

  // Only watch while this page is visible. The mock owns the process and
  // returns its current state when the operator comes back or reloads.
  useEffect(() => {
    if (busy) return;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    let pending = false;
    const poll = async () => {
      if (pending || document.hidden || operation.current) return;
      clearTimeout(timer);
      pending = true;
      let delay = 5000;
      try {
        const next = await fetchRunner(controller.signal);
        if (controller.signal.aborted || operation.current) return;
        setRunner(next);
        setOffline("");
        delay = running(next.jobs[0]) ? 1000 : 15000;
        if (launch && next.ticket !== launch.ticket) {
          close();
          setError("The run list changed. Check the latest run before starting again.");
        }
      } catch (reason) {
        if (controller.signal.aborted || operation.current) return;
        close();
        setOffline(reason instanceof Error ? reason.message : "Could not reach the simulation runner.");
      } finally {
        pending = false;
        if (!controller.signal.aborted) timer = setTimeout(poll, delay);
      }
    };
    void poll();
    document.addEventListener("visibilitychange", poll);
    return () => {
      controller.abort();
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", poll);
    };
  }, [busy, refresh, launch, close]);

  useEffect(() => () => operation.current?.abort(), []);

  const perform = async (label: string, command: string | Job) => {
    if (operation.current || !dataLive() || state.environment !== "Mock") return;
    const controller = new AbortController();
    operation.current = controller;
    setBusy(label);
    setError("");
    close();
    try {
      if (typeof command === "string") {
        const next = await fetchRunner(controller.signal, command);
        if (!controller.signal.aborted) {
          setRunner(next);
          if (command === "/plans" && !running(next.jobs[0])) setLaunch(next);
          else panel.current?.focus({ preventScroll: true });
        }
      } else {
        const run = await readReport(command, controller.signal);
        if (controller.signal.aborted) return;
        await saveRun(run);
        if (controller.signal.aborted) return;
        setHistory();
        setSimulationSource("local");
        const ids = comparisonIds(run);
        setCompare(ids.length > 1 ? ids : []);
        if (ids.length === 1) navigate({ page: "simulations", id: ids[0] });
        else {
          toast(`Saved ${run.cases.length} cases · Comparing ${ids.length}`, "ok");
          onCompare(ids);
        }
      }
    } catch (reason) {
      if (!controller.signal.aborted) {
        setError(command === "/plans" ? "Could not reload simulation plans. Try again." : typeof command === "string"
          ? "Request not confirmed. Check the latest run before trying again."
          : reason instanceof Error ? reason.message : "Could not save this report.");
      }
    } finally {
      operation.current = null;
      if (!controller.signal.aborted) setBusy("");
    }
  };

  const cancel = async (job: Job) => {
    if (await confirm({ title: "Stop this simulation?", confirmLabel: "Stop simulation", danger: true,
      body: `Stop “${job.plan.title}”? This run will have no report. Earlier results will stay available.` })) {
      void perform("cancel", `/${job.id}/cancel`);
    }
  };
  const row = (job: Job) => <JobRow key={job.id} job={job} busy={busy || offline}
    onCancel={() => void cancel(job)} onOpen={() => void perform(job.id, job)} />;

  if (!runner && !offline) return null;
  return (
    <>
      {offline && <Notice tone="warning" live>Runner unavailable. {offline}{" "}
        <Button size="sm" variant="ghost" onClick={() => setRefresh(n => n + 1)}>Retry</Button></Notice>}
      {error && <Notice tone="warning" live>{error}{" "}
        <Button size="sm" variant="ghost" onClick={() => setError("")}>Dismiss</Button></Notice>}
      {runner && !offline && <Card flush className="sim-jobs" aria-label="Local simulations">
        <div className="sim-jobs__row" ref={panel} tabIndex={-1} role="group" aria-label="Local simulations">
          <div className="sim-jobs__copy">
            <h2>Local simulations</h2>
            <span className="sim-jobs__meta">{active ? "You can leave this page while the simulation runs."
              : latest ? "The mock keeps the last five runs. Save results to keep them locally."
              : runner.plans.length === 1 ? "Try the full workflow with synthetic fills."
              : runner.plans.some(plan => !plan.demo && plan.available) ? "Replay a prepared plan against recorded data."
              : "Preview a recorded plan or run the synthetic demo."}</span>
          </div>
          {!active && <Button icon="play" disabled={!!busy} busy={busy === "start" || busy === "plans"}
            onClick={() => void perform("plans", "/plans")}>Run simulation</Button>}
        </div>
        {latest && row(latest)}
        {runner.jobs.length > 1 && <details>
          <summary>Previous runs ({runner.jobs.length - 1})</summary>
          {runner.jobs.slice(1).map(row)}
        </details>}
      </Card>}
      {launch && <Launch plans={launch.plans} warning={launch.warning} onClose={close}
        onStart={plan => void perform("start", `/${launch.ticket}/start/${plan.id}`)} />}
    </>
  );
}
