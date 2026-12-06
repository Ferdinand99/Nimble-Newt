// Which tabs are spell checked, and in which language. The checking itself is in the backend (`crates/core/src/spell.rs`)
// and the underlining in `src/editor/spellcheck.ts`; this file is the part that decides, so that it can be tested alone.

/** The editor languages whose text is prose. Everything else is code: only its comments and strings are checked, and only when the user asks. */
const PROSE = new Set(["plaintext", "markdown"]);

export type SpellMode = "prose" | "code";

export const spellModeOf = (langId: string): SpellMode => (PROSE.has(langId) ? "prose" : "code");

/** What to check in a tab, as far as the editor extension is concerned. */
export interface SpellPlan {
  /** A dictionary id (`en-US`, `nb`). */
  lang: string;
  mode: SpellMode;
  /** The tab is Markdown: code spans, code blocks, HTML, link addresses and front matter are left out. */
  markdown: boolean;
}

/**
 * The dictionary for a system or interface language tag ("nb", "no", "en-GB", "de"): the one with that exact id (ignoring
 * case), else the first for the same base language, else none. "no" (Norwegian) is Bokmål, the Norwegian dictionary that
 * ships; "nn" (Nynorsk) is not, and so has none: its words differ from Bokmål's and would be flagged.
 */
export function dictionaryForTag(tag: string, available: readonly string[]): string | null {
  const l = tag.toLowerCase().replace(/_/g, "-");
  const exact = available.find((id) => id.toLowerCase() === l);
  if (exact) return exact;
  let base = l.split("-")[0];
  if (base === "no") base = "nb";
  return available.find((id) => id.toLowerCase().split("-")[0] === base) ?? null;
}

export interface PlanInput {
  /** The setting "Check spelling". */
  enabled: boolean;
  /** The setting "Check comments and strings in code". */
  code: boolean;
  /** The setting for the dictionary: an id, or "auto". */
  language: string;
  /** The tag of the interface language (the system language while that is "auto"). */
  uiTag: string;
  /** What the tab picked: a dictionary id, "off", or nothing. */
  tabLang: string | null;
  /** The editor language of the tab. */
  docLang: string;
  /** The ids of the dictionaries that ship. */
  available: readonly string[];
}

/**
 * What the status bar says about a tab: "on" (checked, the item names the dictionary), "tabOff" (switched off for this tab),
 * "noDictionary" (it would be checked, but the setting is automatic and there is no dictionary for the interface language,
 * so nothing is checked until one is picked) or "none" (not a tab that is checked, and no item).
 */
export type SpellStatus = "on" | "tabOff" | "noDictionary" | "none";

export function statusFor(i: PlanInput): SpellStatus {
  if (i.tabLang === "off") return "tabOff";
  if (!i.enabled || (spellModeOf(i.docLang) === "code" && !i.code)) return "none";
  return planFor(i) ? "on" : "noDictionary";
}

/** What to check in the tab, or `null` when nothing is checked. */
export function planFor(i: PlanInput): SpellPlan | null {
  if (!i.enabled || i.tabLang === "off") return null;
  const mode = spellModeOf(i.docLang);
  if (mode === "code" && !i.code) return null;
  const lang = i.tabLang && i.available.includes(i.tabLang) ? i.tabLang : i.available.includes(i.language) ? i.language : dictionaryForTag(i.uiTag, i.available);
  return lang ? { lang, mode, markdown: i.docLang === "markdown" } : null;
}

/** Two plans that check the same way have the same key: the editor is only reconfigured when the key changes. */
export const planKey = (p: SpellPlan | null): string => (p ? `${p.lang}|${p.mode}|${p.markdown ? "md" : ""}` : "off");

/** What a tab remembers about its dictionary, from a session: a shipped id or "off"; anything else follows the setting. */
export function parseTabLang(v: unknown, available: readonly string[] | null): string | null {
  if (typeof v !== "string") return null;
  if (v === "off") return v;
  // Before the list of dictionaries is known the id is kept if it looks like one; planFor ignores an id that is not shipped.
  return (available ? available.includes(v) : /^[A-Za-z]{2,3}(-[A-Za-z0-9]{2,8})?$/.test(v)) ? v : null;
}
