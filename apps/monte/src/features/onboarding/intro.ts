// When the introduction opens, kept apart from it so the console loads the
// introduction itself only when it is shown.

import { isDesktop, generation } from "../../lib/desktop.ts";
import { state } from "../../lib/store.ts";

/** What the desktop app says of its tunnel (`/__desktop/status`). */
export interface DesktopStatus {
  generation: number;
  status: { phase: string; host: string; detail: string; retryIn?: number | null };
  settings: { sshHost: string; remotePort: number };
  direct: boolean;
}

export async function desktopStatus(): Promise<DesktopStatus | null> {
  try {
    const response = await fetch("/__desktop/status", { cache: "no-store", signal: AbortSignal.timeout(5000) });
    return response.ok ? await response.json() : null;
  } catch {
    return null;
  }
}

/**
 * Whether the introduction opens by itself at this start, and at which step:
 * the desktop app's first start from the top, and any later start with no
 * server chosen at the connection step. The browser console opens it only
 * from Settings.
 */
export async function introNeeded(): Promise<number | null> {
  if (!isDesktop) return null;
  if (resumeConnection) return 1;
  if (!state.prefs.introDone) return 0;
  const desktop = await desktopStatus();
  return desktop?.status.phase.toLowerCase() === "unset" ? 1 : null;
}

/** A host from ~/.ssh/config, as the desktop app reads it. */
export interface SshHost {
  alias: string;
  hostName: string | null;
  user: string | null;
  /** Its block already forwards a local port to the viewer's port. */
  forwardsViewer: boolean;
}

/** The aliases of ~/.ssh/config, the likeliest first; none outside the desktop app. */
export async function sshHosts(port: number): Promise<SshHost[]> {
  try {
    const response = await fetch(`/__desktop/ssh-hosts?port=${port}`, { cache: "no-store", signal: AbortSignal.timeout(5000) });
    return response.ok ? await response.json() : [];
  } catch {
    return [];
  }
}

export type Found = "backend" | "noBackend" | "unreachable";

/** Asks one host whether the backend answers behind it on `port` (ssh logs in). */
export async function probeHost(host: string, port: string): Promise<{ found: Found; detail: string }> {
  try {
    const response = await fetch("/__desktop/ssh-probe", { method: "POST", body: new URLSearchParams({ host, port }) });
    if (!response.ok) return { found: "unreachable", detail: await response.text() };
    return await response.json();
  } catch (failure) {
    return { found: "unreachable", detail: (failure as Error).message };
  }
}

export const INTRO_EVENT = "monte:intro";

/** Asks the console to show the introduction again (from Settings). */
export function showIntro() {
  window.dispatchEvent(new Event(INTRO_EVENT));
}

// Consume once per document, including a double mount in development.
const resumeConnection = (() => {
  if (!isDesktop) return false;
  try {
    const resume = sessionStorage.getItem("monte.connect") === "1";
    sessionStorage.removeItem("monte.connect");
    return resume;
  } catch { return false; }
})();

export function watchConnection() {
  if (!isDesktop) return;
  let alive = true;
  let timer: number;
  async function check() {
    const current = await desktopStatus();
    if (!alive) return;
    if (current && Number.isInteger(current.generation) && String(current.generation) !== generation) location.reload();
    else timer = window.setTimeout(check, 3000);
  }
  void check();
  return () => { alive = false; window.clearTimeout(timer); };
}
