import { describe, expect, it } from "vitest";
import { dictionaryForTag, parseTabLang, planFor, planKey, SPELL_FALLBACK, spellModeOf, type PlanInput } from "./spell";

const available = ["en-US", "en-GB", "nb"];
const base: PlanInput = { enabled: true, code: false, language: "auto", uiTag: "en", tabLang: null, docLang: "markdown", available };

describe("which dictionary follows the interface language", () => {
  it("takes the dictionary with that exact id, ignoring case", () => {
    expect(dictionaryForTag("en-GB", available)).toBe("en-GB");
    expect(dictionaryForTag("en-gb", available)).toBe("en-GB");
    expect(dictionaryForTag("nb", available)).toBe("nb");
    expect(dictionaryForTag("nb_NO", available)).toBe("nb");
  });
  it("takes the first dictionary of the same language otherwise", () => {
    expect(dictionaryForTag("en", available)).toBe("en-US");
    expect(dictionaryForTag("en-AU", available)).toBe("en-US");
  });
  it("treats Norwegian (no) and Nynorsk like Bokmål, which is the Norwegian dictionary that ships", () => {
    expect(dictionaryForTag("no", available)).toBe("nb");
    expect(dictionaryForTag("nn-NO", available)).toBe("nb");
  });
  it("gives a language without a dictionary English (US), and never an id that is not shipped", () => {
    expect(dictionaryForTag("de", available)).toBe(SPELL_FALLBACK);
    expect(dictionaryForTag("ja-JP", available)).toBe("en-US");
    expect(dictionaryForTag("de", ["nb"])).toBe("nb");
    expect(dictionaryForTag("de", [])).toBeNull();
  });
});

describe("what is checked in a tab", () => {
  it("is prose for Markdown and plain text, and code for everything else", () => {
    expect(spellModeOf("markdown")).toBe("prose");
    expect(spellModeOf("plaintext")).toBe("prose");
    for (const id of ["javascript", "rust", "json", "html", "log", "python"]) expect(spellModeOf(id)).toBe("code");
  });
  it("checks Markdown and text by default, in the language of the interface", () => {
    expect(planFor(base)).toEqual({ lang: "en-US", mode: "prose", markdown: true });
    expect(planFor({ ...base, docLang: "plaintext", uiTag: "nb" })).toEqual({ lang: "nb", mode: "prose", markdown: false });
  });
  it("leaves code alone until the setting for code is on", () => {
    expect(planFor({ ...base, docLang: "rust" })).toBeNull();
    expect(planFor({ ...base, docLang: "rust", code: true })).toEqual({ lang: "en-US", mode: "code", markdown: false });
  });
  it("checks nothing when the setting is off, or the tab is switched off", () => {
    expect(planFor({ ...base, enabled: false })).toBeNull();
    expect(planFor({ ...base, tabLang: "off" })).toBeNull();
  });
  it("lets the tab pick its dictionary, then the setting, then the interface language", () => {
    expect(planFor({ ...base, tabLang: "nb", language: "en-GB" })?.lang).toBe("nb");
    expect(planFor({ ...base, language: "en-GB", uiTag: "nb" })?.lang).toBe("en-GB");
    expect(planFor({ ...base, language: "auto", uiTag: "nb" })?.lang).toBe("nb");
  });
  it("ignores a dictionary that does not ship", () => {
    expect(planFor({ ...base, tabLang: "fr" })?.lang).toBe("en-US");
    expect(planFor({ ...base, language: "xx" })?.lang).toBe("en-US");
    expect(planFor({ ...base, available: [] })).toBeNull();
  });
  it("gives plans that check the same way the same key", () => {
    expect(planKey(planFor(base))).toBe(planKey(planFor({ ...base, uiTag: "en-US" })));
    expect(planKey(planFor(base))).not.toBe(planKey(planFor({ ...base, uiTag: "nb" })));
    expect(planKey(planFor(base))).not.toBe(planKey(planFor({ ...base, docLang: "plaintext" })));
    expect(planKey(null)).toBe("off");
  });
});

describe("the dictionary a session remembers for a tab", () => {
  it("keeps a shipped id or off, and forgets anything else", () => {
    expect(parseTabLang("nb", available)).toBe("nb");
    expect(parseTabLang("off", available)).toBe("off");
    expect(parseTabLang("fr", available)).toBeNull();
    expect(parseTabLang(null, available)).toBeNull();
    expect(parseTabLang(5, available)).toBeNull();
    expect(parseTabLang("<script>", null)).toBeNull();
  });
  it("keeps what looks like an id while the list of dictionaries is not known yet", () => {
    expect(parseTabLang("en-GB", null)).toBe("en-GB");
  });
});
