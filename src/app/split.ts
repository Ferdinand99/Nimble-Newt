import { EditorView } from "@codemirror/view";
import { h } from "../lib/dom";
import { t } from "../lib/i18n";
import { clampRatio, dropSide, otherSide, type Orientation, type Side, type SplitMeta } from "../lib/sides";
import "../styles/split.css";
import { quickPick } from "../ui/palette";
import { toast } from "../ui/toast";
import { workspace } from "./workspace";

/**
 * Split view: two editors side by side (or stacked), each with its own tab, cursor and scroll position. The one that has the focus
 * is "the active tab" for the status bar and the commands (see `Workspace.focusSide`). Both sides can also show one tab: the second
 * editor is then a copy, and what is typed in either goes into the same text with one undo history.
 *
 * The large-file viewer and the Markdown reading views have the whole editor area to themselves, so they do not take part: a large
 * tab cannot be put on a side (showing it closes the split), and a Markdown tab on a side is shown as the editor.
 */
interface Pane {
  view: EditorView;
  wrap: HTMLElement;
  handle: HTMLElement;
  orientation: Orientation;
  /** The first side's share of the space, in percent. */
  ratio: number;
}
let pane: Pane | null = null;

export const isSplit = (): boolean => pane !== null;

const col = (): HTMLElement => document.getElementById("editor")!.parentElement!;

function applyLayout(): void {
  if (!pane) return;
  const c = col();
  const below = pane.orientation === "below";
  c.classList.toggle("split-below", below);
  c.style.setProperty("--split", `${pane.ratio}%`);
  pane.handle.setAttribute("aria-orientation", below ? "horizontal" : "vertical");
  pane.handle.setAttribute("aria-valuenow", String(Math.round(pane.ratio)));
  pane.handle.setAttribute("aria-valuetext", `${t(below ? "split.sideTop" : "split.sideLeft")} ${Math.round(pane.ratio)} %`);
  document.getElementById("editor")!.setAttribute("aria-label", t(below ? "split.sideTop" : "split.sideLeft"));
  pane.wrap.setAttribute("aria-label", t(below ? "split.sideBottom" : "split.sideRight"));
}

/** Marks which side has the focus, for the eye (the status bar and the commands already follow it). */
function markFocus(): void {
  if (!pane) return;
  document.getElementById("editor")!.classList.toggle("side-focused", workspace.focusSide === 0);
  pane.wrap.classList.toggle("side-focused", workspace.focusSide === 1);
}

function setRatio(r: number): void {
  if (!pane) return;
  pane.ratio = clampRatio(r);
  applyLayout();
  workspace.persist();
}

/**
 * Opens the split with a second editor. `second` is the tab for it: left out (or the first side's tab) for a copy of the first side's tab.
 * With a split already open it only changes how it is laid out. `false` when the tab cannot be shown there.
 */
export async function openSplit(orientation: Orientation = "right", opts: { second?: string | null; ratio?: number | null; quiet?: boolean } = {}): Promise<boolean> {
  const first = workspace.active;
  if (!first) return false;
  if (first.large) {
    toast(t("split.largeNotShown"), "info");
    return false;
  }
  // Two editors and the Markdown reading views share the space: a Markdown tab in its Split or Read view goes back to the editor first,
  // before the split exists (the Markdown view would close it again).
  if (first.mdView !== "edit") workspace.setMdView(first, "edit");
  if (pane) {
    pane.orientation = orientation;
    applyLayout();
    workspace.persist();
    return true;
  }
  // The comparison view and the editors share the space: one at a time (the comparison closes when it hears of this).
  workspace.emit("split");
  const wrap = h("div", { class: "split-pane", role: "group" });
  const handle = h("div", { class: "split-handle", role: "separator", tabIndex: 0, "aria-label": t("split.resize"), "aria-controls": "editor", "aria-valuemin": "15", "aria-valuemax": "85" });
  const view = new EditorView({
    state: workspace.placeholderState(),
    parent: wrap,
    // What is typed in the copy of a tab is applied to the real editor first, so history, dirty state and the session see it.
    dispatchTransactions: (trs, v) => workspace.dispatchSecondary(trs, v),
  });
  const c = col();
  pane = { view, wrap, handle, orientation, ratio: clampRatio(opts.ratio ?? 50) };
  c.classList.add("split");
  c.append(handle, wrap);
  document.getElementById("editor")!.setAttribute("role", "group");
  wireHandle(c, handle);
  applyLayout();
  workspace.attachSecondary(view);
  if (!(await workspace.fillSecondary(opts.second ?? null))) {
    teardown(workspace.activeId);
    if (!opts.quiet) toast(t("split.cannotShow"), "info");
    return false;
  }
  markFocus();
  workspace.persist();
  return true;
}

function wireHandle(c: HTMLElement, handle: HTMLElement): void {
  handle.addEventListener("pointerdown", (e) => {
    e.preventDefault();
    handle.setPointerCapture(e.pointerId);
    const move = (ev: PointerEvent) => {
      const r = c.getBoundingClientRect();
      const below = c.classList.contains("split-below");
      setRatio((below ? (ev.clientY - r.top) / r.height : (ev.clientX - r.left) / r.width) * 100);
    };
    const up = () => {
      handle.removeEventListener("pointermove", move);
      handle.removeEventListener("pointerup", up);
    };
    handle.addEventListener("pointermove", move);
    handle.addEventListener("pointerup", up);
  });
  // The keyboard moves the divider too: arrows by 5 %, Home and End to the ends, Enter back to the middle.
  handle.addEventListener("keydown", (e) => {
    if (!pane) return;
    const below = pane.orientation === "below";
    const back = below ? "ArrowUp" : "ArrowLeft";
    const forward = below ? "ArrowDown" : "ArrowRight";
    const next = e.key === back ? pane.ratio - 5 : e.key === forward ? pane.ratio + 5 : e.key === "Home" ? 0 : e.key === "End" ? 100 : e.key === "Enter" ? 50 : null;
    if (next === null) return;
    e.preventDefault();
    setRatio(next);
  });
}

/** Takes the second editor and its elements away, after the workspace has been told which tab stays (see `Workspace.endSplit`). */
function teardown(keepId: string | null): void {
  if (!pane) return;
  const p = pane;
  workspace.endSplit(keepId);
  p.view.destroy();
  p.wrap.remove();
  p.handle.remove();
  const c = col();
  c.classList.remove("split", "split-below");
  c.style.removeProperty("--split");
  const first = document.getElementById("editor")!;
  first.removeAttribute("aria-label");
  first.removeAttribute("role");
  first.classList.remove("side-focused");
  pane = null;
}

/** Closes the split. The tab of the side that has the focus stays; the other one stays open as a tab. */
export function closeSplit(): void {
  if (!pane) return;
  teardown(workspace.activeId);
  workspace.focus();
}

export const toggleSplit = (orientation: Orientation): Promise<boolean> | void => (pane && pane.orientation === orientation ? closeSplit() : openSplit(orientation));

/** Moves the keyboard focus to the other side. */
export function focusOtherSide(): void {
  if (!pane) {
    toast(t("split.none"), "info");
    return;
  }
  workspace.focusOtherSide();
}

/**
 * Puts a tab on a side; the other side keeps its tab. Without a split it opens one, and the tab that was shown goes to the side
 * that is left. A tab that is only open in the background takes the place of what the side shows.
 */
export async function placeTab(id: string, side: Side): Promise<void> {
  const doc = workspace.docs.find((d) => d.id === id);
  if (!doc) return;
  if (!(await workspace.ensureLoaded(doc))) {
    toast(t("split.cannotShow"), "info");
    return;
  }
  if (doc.large) {
    toast(t("split.largeNotShown"), "info");
    return;
  }
  if (!pane) {
    const shown = workspace.active;
    if (!shown || shown.large) {
      toast(t("split.largeNotShown"), "info");
      return;
    }
    let partner = id;
    if (shown.id === id) {
      // The tab that is shown moves to `side`, so something else has to take the other one: the next tab, or a new empty one when it is the only tab.
      const i = workspace.docs.indexOf(doc);
      const spare = workspace.docs[i + 1] ?? workspace.docs[i - 1] ?? null;
      partner = (spare && !spare.large ? spare : workspace.newDoc("", false)).id;
    }
    if (!(await openSplit("right", { second: partner }))) return;
    const moved = await workspace.moveToSide(id, side);
    if (moved !== true) {
      toast(t(moved === "busy" ? "split.stillLoading" : "split.cannotShow"), "info");
      return;
    }
  } else {
    const moved = await workspace.moveToSide(id, side);
    if (moved !== true) {
      toast(t(moved === "busy" ? "split.stillLoading" : "split.cannotShow"), "info");
      return;
    }
  }
  workspace.focus();
}

/** "Show Two Tabs Side by Side": a tab picked from a list is shown on the other side of the one that has the focus. */
export async function showTwoTabs(): Promise<void> {
  const a = workspace.active;
  if (!a) return;
  const others = workspace.docs.filter((d) => d.id !== a.id && !d.large);
  if (!others.length) return void toast(t("compare.needTwo"), "info");
  const id = await quickPick(others.map((d) => ({ label: d.title, detail: d.path ?? "", value: d.id })), t("split.pickTab"));
  if (id) await placeTab(id, pane ? otherSide(workspace.focusSide) : 1);
}

/** "Move to the Other Side": the active tab goes to the other side; without a split that makes one. */
export async function moveToOtherSide(): Promise<void> {
  const id = workspace.activeId;
  if (id) await placeTab(id, pane ? otherSide(workspace.focusSide) : 1);
}

/**
 * While a tab is dragged: shows the two halves of the editor area it can be dropped on, lights the one under the pointer, and says
 * which side that is. `update` is called with the pointer's place as it moves, `end` when it is released.
 */
export function tabDrag(): { update(x: number, y: number): Side | null; end(): Side | null } {
  const c = col();
  const orientation: Orientation = pane?.orientation ?? "right";
  const zone = (side: Side) =>
    h("div", { class: "split-drop-zone" }, t(orientation === "below" ? (side === 0 ? "split.sideTop" : "split.sideBottom") : side === 0 ? "split.sideLeft" : "split.sideRight"));
  const zones = [zone(0), zone(1)];
  const overlay = h("div", { class: `split-drop${orientation === "below" ? " split-drop-below" : ""}`, "aria-hidden": "true" }, ...zones);
  overlay.hidden = true;
  c.append(overlay);
  let over: Side | null = null;
  return {
    update(x, y) {
      over = dropSide(x, y, c.getBoundingClientRect(), orientation);
      overlay.hidden = over === null;
      zones.forEach((z, i) => z.classList.toggle("on", over === i));
      return over;
    },
    end() {
      overlay.remove();
      return over;
    },
  };
}

// ---- the workspace's hooks ----------------------------------------------------------------------------------------

workspace.splitHost = {
  layout: () => ({ orientation: pane?.orientation ?? "right", ratio: pane ? Math.round(pane.ratio * 10) / 10 : null }),
  close: (keepId) => teardown(keepId),
  async restore(meta: SplitMeta) {
    // A tab that turned out to be large, or one that cannot be shown: the single editor stays.
    await openSplit(meta.orientation, { second: meta.second, ratio: meta.ratio, quiet: true });
    if (pane && meta.focus === 1) workspace.setFocusSide(1);
  },
};

workspace.on((kind) => {
  if (pane && (kind === "active" || kind === "tabs" || kind === "selection")) markFocus();
});
