// The operator's choices: what they are, their defaults, and how stored
// ones are read back and checked. The store holds and saves them.

import { DEFAULT_CUSTOM, resolveMode, type Density, type MarketColors, type PaletteId, type PnlColors, type ThemeMode } from "./appearance.ts";
import { readViews, type InstrumentViews } from "./instrumentViews.ts";
import { isDesktop } from "./desktop.ts";
import { TABLE_VIEWS, readColumns, validSort, type MetricKey, type TableView } from "./strategyColumns.ts";

export const PREFS_KEY = "monte.prefs.v2";

export { TABLE_VIEWS, type TableView };
export const STRATEGY_TABS = ["performance", "orders", "log", "controls"] as const;
export type StrategyTab = (typeof STRATEGY_TABS)[number];
/** Which strategies the table lists: reporting, actively running, or every one seen. */
export type StrategyView = "online" | "running" | "all";
export const STRATEGY_VIEWS: StrategyView[] = ["online", "running", "all"];

export interface Prefs {
  /** The mode in use: the one chosen, or the system's when `themeMode` follows it. */
  theme: "dark" | "light";
  themeMode: ThemeMode;
  palette: PaletteId;
  /** The custom palette's two choices, as hex. */
  customAccent: string;
  customChrome: string;
  marketColors: MarketColors;
  pnlColors: PnlColors;
  density: Density;
  selected: string | null;
  tableView: TableView;
  customColumns: MetricKey[] | null;
  sort: { key: string; dir: 1 | -1 };
  strategyTab: StrategyTab;
  chartRange: number;
  instrumentViews: InstrumentViews;
  instrumentViewTipSeen: boolean;
  levels: number;
  bookLevels: number;
  /**
   * The order cards were dragged into, by section (strategy sections, a
   * strategy's books, performance, orders, controls). Cards a section has
   * that are not listed go after those that are, in their own order.
   */
  layouts: Record<string, string[]>;
  /** The strategy side panel folded to a strip of icons. */
  railCollapsed: boolean;
  /** The navigation down the left folded to its icons and dots. */
  navCollapsed: boolean;
  /** Width of the open side panel, in CSS pixels. */
  railWidth: number;
  strategyView: StrategyView;
  /** Markets page: ladders, price charts, or ladders with their charts. */
  marketView: MarketView;
  /** Time shown by market charts, in ms. */
  marketWindow: number;
  /** Market charts draw our orders' lifetimes and fills. */
  marketOrders: boolean;
  /** Ladders shown with their chart, by instrument, outside the "both" view. */
  expanded: string[];
  /**
   * Each strategy's books, by strategy id, as changed from the default (its
   * traded books, no references): traded books taken off, references added.
   */
  strategyBooks: Record<string, BookChoice>;
  /** Desktop notifications for new critical alerts while the tab is in the background. */
  notify: boolean;
  /** Shortcuts of a single character ("j", "g o"); off for speech input and the like. */
  characterKeys: boolean;
  /** Overview: the selected strategy's traded books open under the table. */
  overviewBooks: boolean;
  /** Sounds for click trading's moments: arming, disarming, an order placed or not. */
  sounds: boolean;
  /** Keep the existing completion flag for direct connections, including the mock. */
  introDone: boolean;
  tunnelIntroDone: boolean;
}

export interface BookChoice {
  hidden: string[];
  shown: string[];
}

export type MarketView = "ladders" | "price" | "both";
export const MARKET_VIEWS: MarketView[] = ["ladders", "price", "both"];
export const MARKET_WINDOWS = [
  { value: 60_000, label: "1m" },
  { value: 5 * 60_000, label: "5m" },
  { value: 15 * 60_000, label: "15m" },
  { value: 30 * 60_000, label: "30m" },
] as const;
export const LEVELS = { min: 1, max: 200 } as const;

export const RAIL_WIDTH = { min: 280, max: 520, initial: 340 } as const;

export const DEFAULT_PREFS: Prefs = {
  theme: "dark",
  themeMode: "dark",
  palette: "monte",
  customAccent: DEFAULT_CUSTOM.accent,
  customChrome: DEFAULT_CUSTOM.chrome,
  marketColors: "blue-orange",
  pnlColors: "green-red",
  density: "comfortable",
  selected: null,
  tableView: "overview",
  customColumns: null,
  sort: { key: "severity", dir: 1 },
  strategyTab: "performance",
  chartRange: 60 * 60 * 1000,
  instrumentViews: readViews(null),
  instrumentViewTipSeen: false,
  levels: 12,
  bookLevels: 8,
  layouts: {},
  railCollapsed: true,
  navCollapsed: false,
  railWidth: RAIL_WIDTH.initial,
  strategyView: "online",
  marketView: "ladders",
  marketWindow: 5 * 60_000,
  marketOrders: true,
  expanded: [],
  strategyBooks: {},
  // The desktop app notifies from the start; macOS asks for permission once.
  notify: isDesktop,
  characterKeys: true,
  overviewBooks: true,
  sounds: true,
  introDone: false,
  tunnelIntroDone: false,
};

/** What is stored, over the defaults; not yet checked (see validPrefs). */
export function loadPrefs(): Prefs {
  try {
    const stored = JSON.parse(localStorage.getItem(PREFS_KEY) || "{}");
    // Older versions saved only theme. With a mode, theme is just the last resolved colour.
    const mode = stored.themeMode ?? stored.theme;
    const themeMode = mode === "light" || mode === "system" ? mode : "dark";
    const { workspace, ...rest } = stored;
    if (!rest.instrumentViews && workspace) rest.instrumentViews = readViews(null, workspace);
    return { ...DEFAULT_PREFS, ...rest, themeMode, theme: resolveMode(themeMode) };
  } catch {
    return { ...DEFAULT_PREFS };
  }
}

/** Drops stored values this version no longer understands. */
export function validPrefs(prefs: Prefs): Prefs {
  const out = { ...prefs };
  if (!(STRATEGY_TABS as readonly string[]).includes(out.strategyTab)) out.strategyTab = DEFAULT_PREFS.strategyTab;
  if (!(TABLE_VIEWS as readonly string[]).includes(out.tableView)) out.tableView = DEFAULT_PREFS.tableView;
  out.customColumns = readColumns(out.customColumns);
  if (out.tableView === "custom" && !out.customColumns) out.tableView = "overview";
  out.sort = validSort(out, out.sort);
  out.instrumentViews = readViews(out.instrumentViews);
  out.instrumentViewTipSeen = out.instrumentViewTipSeen === true;
  if (!out.layouts || typeof out.layouts !== "object" || Array.isArray(out.layouts)) out.layouts = {};
  out.layouts = Object.fromEntries(Object.entries(out.layouts).filter(([, ids]) => Array.isArray(ids) && ids.every(id => typeof id === "string")));
  delete (out as Partial<Prefs> & { booksLayout?: unknown }).booksLayout;
  if (!STRATEGY_VIEWS.includes(out.strategyView)) out.strategyView = DEFAULT_PREFS.strategyView;
  if (!MARKET_VIEWS.includes(out.marketView)) out.marketView = DEFAULT_PREFS.marketView;
  if (!MARKET_WINDOWS.some(w => w.value === out.marketWindow)) out.marketWindow = DEFAULT_PREFS.marketWindow;
  out.marketOrders = out.marketOrders !== false;
  if (!Array.isArray(out.expanded)) out.expanded = [];
  const strings = (list: unknown) => (Array.isArray(list) ? list.filter((item): item is string => typeof item === "string") : []);
  const books = out.strategyBooks && typeof out.strategyBooks === "object" && !Array.isArray(out.strategyBooks) ? out.strategyBooks : {};
  out.strategyBooks = Object.fromEntries(Object.entries(books)
    .map(([id, choice]) => [id, { hidden: strings(choice?.hidden), shown: strings(choice?.shown) }] as const)
    .filter(([, choice]) => choice.hidden.length || choice.shown.length));
  for (const key of ["levels", "bookLevels"] as const) {
    const value = Math.round(Number(out[key]));
    out[key] = Number.isFinite(value) ? Math.min(LEVELS.max, Math.max(LEVELS.min, value)) : DEFAULT_PREFS[key];
  }
  out.notify = out.notify === true;
  out.characterKeys = out.characterKeys !== false;
  out.overviewBooks = out.overviewBooks !== false;
  out.sounds = out.sounds !== false;
  out.introDone = out.introDone === true;
  out.tunnelIntroDone = out.tunnelIntroDone === true;
  const width = Number(out.railWidth);
  out.railWidth = Number.isFinite(width) ? Math.min(RAIL_WIDTH.max, Math.max(RAIL_WIDTH.min, width)) : RAIL_WIDTH.initial;
  return out;
}
