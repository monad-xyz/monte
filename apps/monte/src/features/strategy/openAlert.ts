import { navigate, parseRoute, routeHref } from "../../app/router.ts";
import { ui, setLogFilter, showLogBurst, type StrategyTab } from "../../lib/store.ts";
import type { Alert } from "../../lib/types.ts";
import { openSection } from "./openSection.ts";

/**
 * Where each kind of alert is explained or dealt with, by the end of its key
 * ("<strategy>|errors", or "<strategy>|refused:<which>"). One not listed is answered at the top of the page:
 * its mode, its book and its figures.
 */
const CAUSE: Record<string, StrategyTab> = { errors: "log", refused: "log", restart: "log", drawdown: "controls", gas: "orders" };

const ruleOf = (alert: Alert) => alert.key.slice(alert.key.lastIndexOf("|") + 1).split(":")[0];

const sectionOf = (alert: Alert): StrategyTab | undefined => CAUSE[ruleOf(alert)];

/** The link another window opens for an alert: its strategy, on the section that explains it. */
export function alertHref(alert: Alert): string {
  const section = sectionOf(alert);
  const href = routeHref({ page: "strategy", id: alert.strategyId });
  if (!section) return href;
  return `${href}?tab=${section}${["errors", "refused"].includes(ruleOf(alert)) ? "&log=errors" : ""}`;
}

/** Opens an alert at its cause: an error burst at its lines in the log, a limit at the limits. */
export function openAlert(alert: Alert) {
  const id = alert.strategyId;
  const section = sectionOf(alert);
  if (ruleOf(alert) === "errors") showLogBurst(id);
  if (ruleOf(alert) === "refused") setLogFilter("errors");
  const route = parseRoute(window.location.hash);
  if (route.page === "strategy" && route.id === id) {
    if (section) openSection(section);
    return;
  }
  // The page opens the section itself, once it is there to scroll to.
  ui.arriveAt = section ? { id, section } : null;
  navigate({ page: "strategy", id });
}
