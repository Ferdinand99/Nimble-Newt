import { fuzzyFilter } from "../lib/logic";
import { debounce, h } from "../lib/dom";
import { t } from "../lib/i18n";

export interface PickItem<T> {
  label: string;
  detail?: string;
  shortcut?: string;
  value: T;
}

function highlight(label: string, positions: number[]): Node[] {
  if (!positions.length) return [document.createTextNode(label)];
  const set = new Set(positions);
  const out: Node[] = [];
  let run = "";
  let marked = false;
  const flush = () => {
    if (!run) return;
    out.push(marked ? h("mark", {}, run) : document.createTextNode(run));
    run = "";
  };
  [...label].forEach((ch, i) => {
    const m = set.has(i);
    if (m !== marked) {
      flush();
      marked = m;
    }
    run += ch;
  });
  flush();
  return out;
}

interface PickOptions<T> {
  initial?: string;
  selected?: T;
  search?: {
    find(query: string): Promise<PickItem<T>[]>;
    subscribe(refresh: () => void): () => void;
    localItems?(): PickItem<T>[];
    emptyHint(): string | null;
  };
}

/** Quick-pick list with fuzzy filtering; used by the command palette, quick open and all pickers. */
export function quickPick<T>(items: PickItem<T>[], placeholder: string, opts: PickOptions<T> = {}): Promise<T | null> {
  return new Promise((resolve) => {
    const dlg = h("dialog", { class: "palette", "aria-label": placeholder });
    const input = h("input", { class: "palette-input", type: "text", placeholder, role: "combobox", "aria-expanded": "true", "aria-controls": "palette-list", autocomplete: "off", spellcheck: false, value: opts.initial ?? "" });
    const list = h("ul", { class: "palette-list", id: "palette-list", role: "listbox" });
    dlg.append(input, list);
    let shown: { item: PickItem<T>; positions: number[] }[] = [];
    let index = 0;
    let result: T | null = null;
    let supplemental: PickItem<T>[] = [];
    let status = "";
    let generation = 0;
    const source = opts.search;

    const render = (keep?: PickItem<T>) => {
      const local = fuzzyFilter(source?.localItems?.() ?? items, input.value.trim(), (i) => i.label);
      const values = new Set(local.map(({ item }) => item.value));
      const extra = supplemental.filter((item) => !values.has(item.value));
      shown = [...local, ...extra.map((item) => ({ item, positions: [] }))].slice(0, 200);
      if (keep) index = Math.max(0, shown.findIndex(({ item }) => item.value === keep.value));
      index = Math.min(index, Math.max(0, shown.length - 1));
      list.replaceChildren();
      if (!shown.length) list.append(h("li", { class: "palette-empty", role: "status" },
        status || (!input.value.trim() && source?.emptyHint()) || t("palette.noResults")));
      shown.forEach((r, i) => {
        const li = h("li", { class: "palette-item", role: "option", id: `pi-${i}`, "aria-selected": String(i === index) },
          h("span", { class: "palette-label" }, ...highlight(r.item.label, r.positions)),
          r.item.shortcut ? h("kbd", {}, r.item.shortcut) : r.item.detail ? h("span", { class: "palette-detail" }, r.item.detail) : null);
        li.addEventListener("pointermove", () => select(i, false));
        li.addEventListener("click", () => choose(i));
        list.append(li);
      });
      input.setAttribute("aria-activedescendant", shown.length ? `pi-${index}` : "");
      if (keep) list.children[index]?.scrollIntoView({ block: "nearest" });
    };
    const select = (i: number, scroll = true) => {
      if (!shown.length) return;
      index = (i + shown.length) % shown.length;
      list.querySelectorAll("[aria-selected]").forEach((el, n) => el.setAttribute("aria-selected", String(n === index)));
      input.setAttribute("aria-activedescendant", `pi-${index}`);
      if (scroll) list.children[index]?.scrollIntoView({ block: "nearest" });
    };
    const choose = (i: number) => {
      if (!shown[i]) return;
      result = shown[i].item.value;
      dlg.close();
    };
    const load = debounce(async (query: string, requested: number) => {
      if (!source) return;
      try {
        const found = await source.find(query);
        if (!dlg.open || requested !== generation) return;
        supplemental = found;
        status = "";
      } catch {
        if (!dlg.open || requested !== generation) return;
        status = t("palette.workspaceError");
      }
      render(shown[index]?.item);
    }, 150);
    const refresh = (keep?: PickItem<T>) => {
      generation++;
      load.cancel();
      supplemental = [];
      const query = input.value.trim();
      status = source && query ? t("fif.searching") : "";
      render(keep);
      if (source && query) load(query, generation);
    };
    input.addEventListener("input", () => {
      index = 0;
      refresh();
    });
    const unsubscribe = source?.subscribe(() => refresh(shown[index]?.item));
    input.addEventListener("keydown", (e) => {
      const keys: Record<string, () => void> = {
        ArrowDown: () => select(index + 1),
        ArrowUp: () => select(index - 1),
        Enter: () => choose(index),
        PageDown: () => select(Math.min(shown.length - 1, index + 8)),
        PageUp: () => select(Math.max(0, index - 8)),
      };
      const fn = keys[e.key];
      if (fn) {
        e.preventDefault();
        fn();
      }
    });
    dlg.addEventListener("click", (e) => {
      if (e.target === dlg) dlg.close();
    });
    dlg.addEventListener("close", () => {
      generation++;
      load.cancel();
      unsubscribe?.();
      dlg.remove();
      resolve(result);
    });
    document.body.append(dlg);
    if (opts.selected !== undefined) index = Math.max(0, items.findIndex((i) => i.value === opts.selected));
    dlg.showModal();
    refresh();
    input.focus();
    input.select();
    list.children[index]?.scrollIntoView({ block: "nearest" });
  });
}
