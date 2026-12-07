// Spell checking in the workspace: which tabs are checked and in which language, the menu on a misspelled word, and the commands.
// The backend (`crates/core/src/spell.rs`) judges the words and keeps the user's own words in a text file; the editor part
// (`src/editor/spellcheck.ts`) asks it for the part of the text on screen. Nothing is downloaded: the dictionaries ship with the program.
import type { EditorView } from "@codemirror/view";
import { misspellingAt, recheck, spellExtension, spellField, type Misspelling } from "../editor/spellcheck";
import { spellEffects } from "../editor/setup";
import { api, errorMessage, type SpellLanguage } from "../lib/api";
import { t } from "../lib/i18n";
import { settings } from "../lib/settings";
import { planFor, planKey, statusFor, type PlanInput, type SpellPlan, type SpellStatus } from "../lib/spell";
import { showMenu, type MenuEntry } from "../ui/menu";
import { quickPick } from "../ui/palette";
import { toast } from "../ui/toast";
import type { Doc, Workspace } from "./workspace";

/** How long the menu on a misspelled word waits for suggestions before it opens without them. */
export const SUGGEST_TIMEOUT_MS = 1500;

let languages: SpellLanguage[] = [];
let ws: Workspace | null = null;
const applied = new WeakMap<Doc, string>();
const plans = new WeakMap<Doc, SpellPlan | null>();

const uiTag = (): string => (settings.value.locale === "auto" ? navigator.language : settings.value.locale);

/** What is checked in the tab right now (what its editor was last set up with), or `null`. */
export function spellPlan(doc: Doc | null): SpellPlan | null {
  return (doc && plans.get(doc)) || null;
}

/** The dictionaries that ship, once they are known (empty before). */
export const spellLanguages = (): readonly SpellLanguage[] => languages;

export const languageName = (id: string): string => languages.find((l) => l.id === id)?.name ?? id;

function inputFor(doc: Doc): PlanInput {
  const s = settings.value;
  return { enabled: s.spellcheck, code: s.spellcheckCode, language: s.spellLanguage, uiTag: uiTag(), tabLang: doc.spellLang, docLang: doc.langId, available: languages.map((l) => l.id) };
}

/** What the tab should be checked with, from the settings and what the tab picked. */
export function wantedPlan(doc: Doc): SpellPlan | null {
  return planFor(inputFor(doc));
}

/** What the status bar shows for the tab (see `SpellStatus`). */
export function spellStatus(doc: Doc | null): SpellStatus {
  return doc && !doc.large && languages.length ? statusFor(inputFor(doc)) : "none";
}

/** Hooks checking into the workspace. Returns a function that undoes it (for tests). */
export function initSpell(workspace: Workspace): () => void {
  ws = workspace;
  let disposed = false;

  const hooks = {
    backend: { check: (lang: string, text: string) => api.spellCheck(lang, text) },
    onMenu: (view: EditorView, hit: Misspelling, x: number, y: number) => void openWordMenu(view, hit, x, y),
  };

  /** Sets the editor of a tab up for the plan it should have, when it is not set up that way already. */
  const sync = (doc: Doc | null): void => {
    if (!doc || disposed || !ws) return;
    const state = ws.stateOf(doc);
    if (!state) return;
    const plan = wantedPlan(doc);
    const key = planKey(plan);
    if (applied.get(doc) === key) return;
    applied.set(doc, key);
    plans.set(doc, plan);
    ws.updateState(doc, { effects: spellEffects(plan ? spellExtension(plan, hooks) : null) });
    ws.emit("spell");
  };
  const syncAll = (): void => {
    for (const d of ws?.docs ?? []) sync(d);
  };

  const off = workspace.on((kind) => {
    // The tab of each side: the one on the side that does not have the focus is checked too.
    if (kind === "doc" || kind === "active" || kind === "tabs") for (const d of workspace.shownDocs()) sync(d);
  });
  settings.onChange((_s, changed) => {
    if (disposed || !changed.some((k) => k === "spellcheck" || k === "spellcheckCode" || k === "spellLanguage" || k === "locale")) return;
    syncAll();
    // The status bar can change without the plan changing (no dictionary for the interface language).
    workspace.emit("spell");
  });
  void api
    .spellLanguages()
    .then((list) => {
      if (Array.isArray(list)) languages = list;
      syncAll();
      workspace.emit("spell");
    })
    .catch(() => {});
  return () => {
    disposed = true;
    off();
    ws = null;
    languages = [];
    pending.clear();
  };
}

/** Picks the dictionary of a tab: an id, "off", or `null` for what the setting says. */
export function setTabLanguage(doc: Doc, lang: string | null): void {
  doc.spellLang = lang;
  ws?.emit("doc");
  ws?.persist();
}

// ---- the menu on a misspelled word ------------------------------------------------------------------------------------

/** Replaces the word at the place it was found, unless the text there changed meanwhile. */
function replaceWord(view: EditorView, hit: Misspelling, text: string): void {
  if (view.state.doc.sliceString(hit.from, hit.to) !== hit.word) return;
  view.dispatch({ changes: { from: hit.from, to: hit.to, insert: text }, selection: { anchor: hit.from + text.length }, userEvent: "input.complete" });
  ws?.focus();
}

/** Questions for corrections that the backend is still working on, by language and word: asking again for the same word waits for the same answer. */
const pending = new Map<string, Promise<string[]>>();

const withTimeout = <T>(p: Promise<T>, ms: number, fallback: T): Promise<T> =>
  new Promise((resolve) => {
    const timer = setTimeout(() => resolve(fallback), ms);
    p.then(
      (v) => {
        clearTimeout(timer);
        resolve(v);
      },
      () => {
        clearTimeout(timer);
        resolve(fallback);
      },
    );
  });

async function suggestionsFor(lang: string, word: string): Promise<string[]> {
  const key = `${lang}|${word}`;
  let call = pending.get(key);
  if (!call) {
    // The entry stays until the backend is done, also when the menu gave up waiting: one question per word at a time.
    const started = api.spellSuggest(lang, word);
    const done = () => void pending.delete(key);
    started.then(done, done);
    pending.set(key, started);
    call = started;
  }
  const list = await withTimeout(call, SUGGEST_TIMEOUT_MS, [] as string[]);
  return Array.isArray(list) ? list.filter((s) => typeof s === "string") : [];
}

/** Checks the text again in every editor that is spell checked in this language, and brings an open tab with the user's dictionary up to date. */
async function refreshAfterChange(lang: string, file: boolean): Promise<void> {
  if (!ws) return;
  // Every editor that is checking in this language (each side of a split has its own tab).
  for (const v of ws.sideViews()) {
    if (v.state.field(spellField, false) && spellPlan(ws.docOfView(v))?.lang === lang) v.dispatch({ effects: recheck.of(null) });
  }
  // The other tabs are checked again when they are shown (their editors start checking at once).
  if (file) {
    try {
      await ws.reloadClean(await api.spellUserDictionary(lang));
    } catch {
      // No dictionary file to show: nothing to update.
    }
  }
}

/** Adds the word to the user's dictionary (all tabs in that language stop underlining it) and checks the text again. */
export async function addToDictionary(view: EditorView, plan: SpellPlan, word: string): Promise<void> {
  try {
    await api.spellAdd(plan.lang, word);
    toast(t("spell.added", { word, language: languageName(plan.lang) }), "info");
    view.dispatch({ effects: recheck.of(null) });
    await refreshAfterChange(plan.lang, true);
  } catch (e) {
    toast(t("spell.addFailed", { error: errorMessage(e) }), "error");
  }
}

async function ignoreWord(view: EditorView, plan: SpellPlan, word: string): Promise<void> {
  try {
    await api.spellIgnore(plan.lang, word);
    view.dispatch({ effects: recheck.of(null) });
    await refreshAfterChange(plan.lang, false);
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

export async function openWordMenu(view: EditorView, hit: Misspelling, x: number, y: number): Promise<void> {
  // The plan of the tab the word is in: the right-click may be in the side that does not have the focus yet.
  const plan = spellPlan(ws?.docOfView(view) ?? ws?.active ?? null);
  if (!plan) return;
  const list = await suggestionsFor(plan.lang, hit.word);
  const entries: MenuEntry[] = list.length
    ? list.map((s) => ({ label: s, run: () => replaceWord(view, hit, s) }))
    : [{ label: t("spell.noSuggestions"), disabled: true }];
  entries.push(
    { separator: true, label: "" },
    { label: t("spell.addToDictionary", { language: languageName(plan.lang) }), run: () => void addToDictionary(view, plan, hit.word) },
    { label: t("spell.ignore"), run: () => void ignoreWord(view, plan, hit.word) },
  );
  showMenu(entries, { x, y });
}

// ---- commands ---------------------------------------------------------------------------------------------------------

const hitAtCursor = (): { view: EditorView; hit: Misspelling } | null => {
  const view = ws?.focusedView();
  if (!view) return null;
  const hit = misspellingAt(view.state, view.state.selection.main.head);
  return hit ? { view, hit } : null;
};

/** "Check spelling" on or off for everything. */
export function toggleSpellcheck(): void {
  const on = !settings.value.spellcheck;
  settings.set({ spellcheck: on });
  toast(t(on ? "spell.on" : "spell.off"), "info");
}

/** Corrections for the misspelled word at the cursor, in the palette's list. */
export async function suggestAtCursor(): Promise<void> {
  const found = hitAtCursor();
  const plan = spellPlan(ws?.active ?? null);
  if (!found || !plan) {
    toast(t("spell.noWordAtCursor"), "info");
    return;
  }
  const list = await suggestionsFor(plan.lang, found.hit.word);
  if (!list.length) {
    toast(t("spell.noSuggestions"), "info");
    return;
  }
  const pick = await quickPick(list.map((s) => ({ label: s, value: s })), t("spell.suggestionsFor", { word: found.hit.word }));
  if (pick) replaceWord(found.view, found.hit, pick);
  else ws?.focus();
}

export async function addWordAtCursor(): Promise<void> {
  const found = hitAtCursor();
  const plan = spellPlan(ws?.active ?? null);
  if (!found || !plan) {
    toast(t("spell.noWordAtCursor"), "info");
    return;
  }
  await addToDictionary(found.view, plan, found.hit.word);
}

/** The menu for the dictionary of the active tab: each language, off for this tab, and the setting's choice. */
export function languageEntries(doc: Doc): MenuEntry[] {
  const plan = spellPlan(doc);
  const entries: MenuEntry[] = languages.map((l) => ({ label: l.name, checked: plan?.lang === l.id && doc.spellLang !== "off", run: () => setTabLanguage(doc, l.id) }));
  entries.push(
    { separator: true, label: "" },
    { label: t("spell.offForTab"), checked: doc.spellLang === "off", run: () => setTabLanguage(doc, "off") },
    { label: t("spell.followSetting"), checked: doc.spellLang === null, run: () => setTabLanguage(doc, null) },
    { separator: true, label: "" },
    { label: t("spell.openDictionary"), run: () => void openUserDictionary() },
  );
  return entries;
}

/** Picks the dictionary of the active tab in the palette. */
export async function pickLanguage(): Promise<void> {
  const doc = ws?.active;
  if (!doc) return;
  const plan = spellPlan(doc);
  const items = [
    ...languages.map((l) => ({ label: l.name, value: l.id as string | null })),
    { label: t("spell.offForTab"), value: "off" as string | null },
    { label: t("spell.followSetting"), value: "" as string | null },
  ];
  const picked = await quickPick(items, t("spell.pickLanguage"), { selected: doc.spellLang === "off" ? "off" : (plan?.lang ?? null) });
  if (picked === null) return;
  setTabLanguage(doc, picked === "" ? null : picked);
  if (!settings.value.spellcheck) toast(t("spell.settingOff"), "info");
  ws?.focus();
}

/** Opens the text file with the user's own words, for the dictionary of the active tab (or of the setting). */
export async function openUserDictionary(): Promise<void> {
  const doc = ws?.active;
  const lang = spellPlan(doc ?? null)?.lang ?? languages.find((l) => l.id === settings.value.spellLanguage)?.id ?? languages[0]?.id;
  if (!lang) return;
  try {
    const path = await api.spellUserDictionary(lang);
    await ws?.openPaths([path]);
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}
