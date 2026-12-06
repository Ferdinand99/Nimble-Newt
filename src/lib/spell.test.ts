import { describe, expect, it } from "vitest";
import { dictionaryForTag, parseTabLang, planFor, planKey, spellModeOf, statusFor, type PlanInput } from "./spell";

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
  it("treats Norwegian (no) as Bokmål, which is the Norwegian dictionary that ships, but not Nynorsk", () => {
    expect(dictionaryForTag("no", available)).toBe("nb");
    expect(dictionaryForTag("no-NO", available)).toBe("nb");
    expect(dictionaryForTag("nn", available)).toBeNull();
    expect(dictionaryForTag("nn-NO", available)).toBeNull();
  });
  it("gives a language without a dictionary no dictionary: nothing is guessed", () => {
    expect(dictionaryForTag("de", available)).toBeNull();
    expect(dictionaryForTag("ja-JP", available)).toBeNull();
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
  it("checks nothing, by default, when there is no dictionary for the interface language", () => {
    expect(planFor({ ...base, uiTag: "de" })).toBeNull();
    expect(planFor({ ...base, uiTag: "nn" })).toBeNull();
    // A dictionary picked in the settings or for the tab is used whatever the interface language is.
    expect(planFor({ ...base, uiTag: "de", language: "en-GB" })?.lang).toBe("en-GB");
    expect(planFor({ ...base, uiTag: "de", tabLang: "nb" })?.lang).toBe("nb");
  });
  it("gives plans that check the same way the same key", () => {
    expect(planKey(planFor(base))).toBe(planKey(planFor({ ...base, uiTag: "en-US" })));
    expect(planKey(planFor(base))).not.toBe(planKey(planFor({ ...base, uiTag: "nb" })));
    expect(planKey(planFor(base))).not.toBe(planKey(planFor({ ...base, docLang: "plaintext" })));
    expect(planKey(null)).toBe("off");
  });
});

describe("what the status bar says", () => {
  it("names the dictionary of a checked tab", () => {
    expect(statusFor(base)).toBe("on");
    expect(statusFor({ ...base, docLang: "plaintext" })).toBe("on");
  });
  it("says that nothing is checked, and lets the user pick, when the interface language has no dictionary", () => {
    expect(statusFor({ ...base, uiTag: "de" })).toBe("noDictionary");
    expect(statusFor({ ...base, uiTag: "nn-NO" })).toBe("noDictionary");
    expect(statusFor({ ...base, uiTag: "de", tabLang: "en-GB" })).toBe("on");
  });
  it("shows an item for a tab that was switched off by hand, and none for tabs that are not checked at all", () => {
    expect(statusFor({ ...base, tabLang: "off" })).toBe("tabOff");
    expect(statusFor({ ...base, enabled: false })).toBe("none");
    expect(statusFor({ ...base, docLang: "rust" })).toBe("none");
    expect(statusFor({ ...base, docLang: "rust", code: true })).toBe("on");
    expect(statusFor({ ...base, docLang: "rust", code: true, uiTag: "de" })).toBe("noDictionary");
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
