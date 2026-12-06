import { moveToOtherSide, placeTab, tabDrag } from "../app/split";
import { workspace, type Doc } from "../app/workspace";
import { h, icon } from "../lib/dom";
import { t } from "../lib/i18n";
import { basename, dirname, dropIndex } from "../lib/logic";
import { showMenu } from "./menu";
import { toast } from "./toast";

const DRAG_THRESHOLD = 5;
/** How far below the tab strip the pointer must be before the halves of the editor area light up: a click that drifts a little never opens a split. */
const DROP_MARGIN = 24;

export function initTabbar(): void {
  const host = document.getElementById("tabs")!;
  const newBtn = document.getElementById("new-tab")!;
  newBtn.setAttribute("aria-label", t("cmd.file.new"));
  newBtn.title = t("cmd.file.new");
  newBtn.addEventListener("click", () => workspace.newDoc());

  const render = () => {
    const dupes = new Map<string, number>();
    for (const d of workspace.docs) dupes.set(d.title, (dupes.get(d.title) ?? 0) + 1);
    host.replaceChildren(...workspace.docs.map((d) => tabEl(d, (dupes.get(d.title) ?? 0) > 1)));
    host.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest", inline: "nearest" });
  };

  const tabEl = (d: Doc, dup: boolean): HTMLElement => {
    const dirty = workspace.isDirty(d);
    const selected = d.id === workspace.activeId;
    // The tab the other side of a split shows: marked, so that the two sides can be told apart in the strip.
    const onOtherSide = !selected && d.id === workspace.otherSideDocId();
    const name = dup && d.path ? `${d.title} — ${basename(dirname(d.path))}` : d.title;
    const el = h("div", {
      class: `tab${dirty ? " dirty" : ""}${d.missing ? " missing" : ""}${onOtherSide ? " other-side" : ""}`,
      role: "tab",
      id: `tab-${d.id}`,
      tabIndex: selected ? 0 : -1,
      "aria-selected": String(selected),
      title: d.path ?? d.title,
      dataset: { id: d.id },
    },
      h("span", { class: `tab-title${d.path ? "" : " untitled"}` }, name),
      dirty ? h("span", { class: "tab-dirty", "aria-label": t("tab.modified") }) : null,
      onOtherSide ? h("span", { class: "sr-only" }, t("split.otherSideTab")) : null,
      h("button", { class: "tab-close", type: "button", tabIndex: -1, "aria-label": t("tab.close"), onclick: (e: Event) => { e.stopPropagation(); void workspace.close(d.id); } }, icon("x")),
    );
    el.addEventListener("pointerdown", (e) => onPointerDown(e, el, d));
    el.addEventListener("auxclick", (e) => {
      if (e.button === 1) void workspace.close(d.id);
    });
    el.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      showMenu(
        [
          { label: t("cmd.file.close"), run: () => void workspace.close(d.id) },
          { label: t("cmd.file.closeOthers"), run: () => void workspace.closeOthers(d.id) },
          { label: t("tab.closeRight"), run: () => void workspace.closeRightOf(d.id) },
          { separator: true, label: "" },
          { label: t("cmd.view.moveToOtherSide"), disabled: !!d.large, run: () => void workspace.activate(d.id).then(() => moveToOtherSide()) },
          { label: t("tab.copyPath"), run: () => d.path && void navigator.clipboard.writeText(d.path).then(() => toast(t("toast.pathCopied"), "success")) },
        ],
        { x: e.clientX, y: e.clientY },
      );
    });
    el.addEventListener("keydown", (e) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        void workspace.activate(d.id).then(() => workspace.focus());
      } else if (e.key === "ArrowRight" || e.key === "ArrowLeft") {
        e.preventDefault();
        const tabs = [...host.children] as HTMLElement[];
        const n = tabs[(tabs.indexOf(el) + (e.key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length];
        n.focus();
      }
    });
    return el;
  };

  /** Pointer-based reordering (HTML5 drag-and-drop is unavailable while native file drops are enabled). */
  const onPointerDown = (e: PointerEvent, el: HTMLElement, d: Doc) => {
    if (e.button !== 0 || (e.target as HTMLElement).closest(".tab-close")) return;
    const startX = e.clientX;
    const tabs = [...host.children] as HTMLElement[];
    const from = tabs.indexOf(el);
    const rects = tabs.map((t) => t.getBoundingClientRect());
    let dragging = false;
    let target = from;
    // Dragged down out of the strip, a tab can be dropped on the left or right half of the editor area (see app/split.ts).
    let drop: ReturnType<typeof tabDrag> | null = null;
    const stripBottom = (host.parentElement ?? host).getBoundingClientRect().bottom;
    // The tab gets the pointer from the start, so a drag straight down out of the strip is seen too.
    el.setPointerCapture(e.pointerId);

    const move = (ev: PointerEvent) => {
      const dx = ev.clientX - startX;
      if (!dragging) {
        if (Math.abs(dx) < DRAG_THRESHOLD && ev.clientY < stripBottom + DROP_MARGIN) return;
        dragging = true;
        el.classList.add("dragging");
        tabs.forEach((t) => t !== el && t.classList.add("shifting"));
      }
      el.style.transform = `translateX(${dx}px)`;
      const inArea = ev.clientY > stripBottom + DROP_MARGIN;
      if (inArea) drop ??= tabDrag();
      drop?.update(inArea ? ev.clientX : -1, ev.clientY);
      const others = rects.filter((_, i) => i !== from).map((r) => r.left + r.width / 2);
      const x = rects[from].left + rects[from].width / 2 + dx;
      target = dropIndex(others, x);
      const w = rects[from].width + 2;
      tabs.forEach((t, i) => {
        if (t === el) return;
        const idx = i < from ? i : i - 1; // index among the others
        t.style.transform = idx >= target && i < from ? `translateX(${w}px)` : idx < target && i > from ? `translateX(${-w}px)` : "";
      });
    };
    const up = (ev: PointerEvent) => {
      el.removeEventListener("pointermove", move);
      el.removeEventListener("pointerup", up);
      el.removeEventListener("pointercancel", up);
      // A cancelled gesture drops nothing.
      const cancelled = ev.type === "pointercancel";
      const side = drop?.end() ?? null;
      if (!dragging) {
        if (d.id !== workspace.activeId) void workspace.activate(d.id);
      } else {
        el.classList.remove("dragging");
        tabs.forEach((t) => {
          t.style.transform = "";
          t.classList.remove("shifting");
        });
        if (side !== null && !cancelled) {
          // Dropped on a half of the editor area: the tab goes there, and keeps its place in the strip.
          render();
          void placeTab(d.id, side);
        } else if (target !== from && !cancelled) {
          workspace.moveTab(from, target);
          workspace.focus();
        } else {
          // Not moved anywhere: it was a click.
          render();
          if (!cancelled && d.id !== workspace.activeId) void workspace.activate(d.id).then(() => workspace.focus());
          else workspace.focus();
        }
      }
    };
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerup", up);
    el.addEventListener("pointercancel", up);
  };

  host.addEventListener("wheel", (e) => {
    if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) host.scrollLeft += e.deltaY;
  }, { passive: true });

  workspace.on((kind) => {
    if (kind === "tabs" || kind === "active" || kind === "doc") {
      // Cheap path: only refresh the dirty marker while typing.
      if (kind === "doc") {
        const a = workspace.active;
        const el = a && host.querySelector<HTMLElement>(`[data-id="${a.id}"]`);
        if (el && el.classList.contains("dirty") === workspace.isDirty(a)) {
          workspace.updateWindowTitle();
          return;
        }
      }
      render();
      workspace.updateWindowTitle();
    }
  });
  render();
}
