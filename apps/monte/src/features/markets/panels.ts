import { state, setPref } from "../../lib/store.ts";

export function addPanels(instruments: string[]): number {
  const existing = new Set(state.prefs.workspace.map(panel => panel.instrument));
  const added = instruments.filter(i => !existing.has(i));
  if (added.length) setPref("workspace", state.prefs.workspace.concat(added.map(instrument => ({ instrument }))));
  return added.length;
}
