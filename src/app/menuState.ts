import { api } from "../lib/api";
import { commandAvailable, TAB_DEPENDENT } from "../lib/availability";
import { workspace } from "./workspace";

/**
 * Keeps the native menu in step with the active tab: an entry that does not apply to it (for example "Compare with Saved
 * Version" in an untitled tab) is greyed out. The palette leaves such commands out; a shortcut or a click that still
 * gets through gets an explanation from the command itself.
 */
export function initMenuState(): void {
  const sent = new Map<string, boolean>();
  const sync = () => {
    for (const id of Object.keys(TAB_DEPENDENT)) {
      const ok = commandAvailable(id, workspace.active);
      if (sent.get(id) === ok) continue;
      sent.set(id, ok);
      void api.setMenuItemEnabled(id, ok).catch(() => sent.delete(id));
    }
  };
  workspace.on((kind) => {
    if (kind === "active" || kind === "tabs") sync();
  });
  sync();
}
