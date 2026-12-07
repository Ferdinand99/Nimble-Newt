import { describe, expect, it } from "vitest";
import { DEFAULTS, normalize } from "./settings";

describe("settings.normalize", () => {
  it("fills defaults for empty or garbage input", () => {
    expect(normalize(null)).toEqual(DEFAULTS);
    expect(normalize("x")).toEqual(DEFAULTS);
  });
  it("keeps valid values and clamps numbers", () => {
    const s = normalize({ theme: "dark", fontSize: 500, tabSize: 0, wordWrap: true, defaultEol: "CRLF" });
    expect(s.theme).toBe("dark");
    expect(s.fontSize).toBe(40);
    expect(s.tabSize).toBe(1);
    expect(s.wordWrap).toBe(true);
    expect(s.defaultEol).toBe("CRLF");
  });
  it("follows .editorconfig files unless the setting says otherwise", () => {
    expect(DEFAULTS.editorconfig).toBe(true);
    expect(normalize({ editorconfig: false }).editorconfig).toBe(false);
    expect(normalize({ editorconfig: "no" }).editorconfig).toBe(true);
  });
  it("shows Git changes unless the setting says otherwise", () => {
    expect(DEFAULTS.gitMarkers).toBe(true);
    expect(normalize({ gitMarkers: false }).gitMarkers).toBe(false);
    expect(normalize({ gitMarkers: 0 }).gitMarkers).toBe(true);
  });
  it("accepts any well-formed encoding label (the backend validates it)", () => {
    expect(normalize({ defaultEncoding: "Shift_JIS" }).defaultEncoding).toBe("Shift_JIS");
    expect(normalize({ defaultEncoding: "windows-1251" }).defaultEncoding).toBe("windows-1251");
  });
  it("rejects unknown enum values", () => {
    const s = normalize({ theme: "neon", defaultEncoding: "<script>", locale: "xx" });
    expect(s.theme).toBe("system");
    expect(s.defaultEncoding).toBe("UTF-8");
    expect(s.locale).toBe("auto");
  });
});

describe("spell checking settings", () => {
  it("checks spelling in prose by default, not in code, with the language from the interface", () => {
    expect(DEFAULTS.spellcheck).toBe(true);
    expect(DEFAULTS.spellcheckCode).toBe(false);
    expect(DEFAULTS.spellLanguage).toBe("auto");
  });
  it("keeps valid values and falls back for anything else", () => {
    const s = normalize({ spellcheck: false, spellcheckCode: true, spellLanguage: "nb" });
    expect([s.spellcheck, s.spellcheckCode, s.spellLanguage]).toEqual([false, true, "nb"]);
    expect(normalize({ spellLanguage: "en-GB" }).spellLanguage).toBe("en-GB");
    for (const bad of ["../x", "", "en US", 5, null, "<script>"]) expect(normalize({ spellLanguage: bad }).spellLanguage).toBe("auto");
    expect(normalize({ spellcheck: "no" }).spellcheck).toBe(true);
  });
});
