// When the introduction opens, kept apart from it so the console loads the
// introduction itself only when it is shown.

import { isDesktop } from "../../lib/desktop.ts";
import type { DesktopStatus } from "../connection/desktop.ts";
import type { Prefs } from "../../lib/prefs.ts";

export type IntroKey = "introDone" | "tunnelIntroDone";

/** Direct and SSH launches share preferences, but each has its own first start. */
export function desktopIntro(
  desktop: DesktopStatus, prefs: Pick<Prefs, IntroKey>, resume = resumeConnection,
) {
  const key: IntroKey = desktop.direct ? "introDone" : "tunnelIntroDone";
  if (resume && !desktop.direct) return { key, step: 1 };
  if (!prefs[key]) return { key, step: 0 };
  return { key, step: desktop.status.phase.toLowerCase() === "unset" ? 1 : null };
}

const INTRO_EVENT = "monte:intro";

/** The native Connection menu still sends the original Connect step number.
 * Only the explicit introduction action in General should replay the tour. */
export function listenForSetup(open: (target: "connection" | "introduction") => void) {
  const receive = (event: Event) => open((event as CustomEvent).detail === 1 ? "connection" : "introduction");
  window.addEventListener(INTRO_EVENT, receive);
  return () => window.removeEventListener(INTRO_EVENT, receive);
}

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
