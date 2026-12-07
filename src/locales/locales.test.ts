import { readdirSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const dir = new URL(".", import.meta.url);
const read = (f: string): Record<string, string> => JSON.parse(readFileSync(new URL(f, dir), "utf8"));
const en = read("en.json");
const files = readdirSync(dir).filter((f) => f.endsWith(".json") && f !== "en.json");
const placeholders = (s: string) => [...s.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort();

/**
 * Keys whose value may be the same as the English one in some or all languages: names, code words and patterns that
 * nobody translates, and words that a language really shares with English. Everything else has to differ from the
 * English value in every language, so a string that was added in English and not translated fails here. A new entry
 * needs a reason: do not add a key because its translation is missing.
 */
const MAY_MATCH_ENGLISH = new Set([
  // Names, codes and patterns that no language changes
  "eol.CRLF",
  "eol.LF",
  "enc.group.unicode",
  "cmd.lineop.camelCase",
  "cmd.lineop.snakeCase",
  "cmd.lineop.kebabCase",
  "cmd.lineop.pascalCase",
  "menu.tools.json",
  "menu.tools.xml",
  "tools.group.json",
  "tools.group.xml",
  "ext.failed",
  "status.editorconfig",
  "toast.editorconfigIgnored",
  "git.branch",
  "fif.include",
  "fif.exclude",
  "fif.includeFile",
  // Words that some languages share with English (it is the word in that language too)
  "common.ok",
  "common.text",
  "ce.modeText",
  "lineop.textPlaceholder",
  "menu.app.zoom",
  "menu.edit.find",
  "cmd.edit.find",
  "find.find",
  "settings.themeSystem",
  "settings.version",
  "ext.version",
  "settings.updates",
  "update.statusPill",
  "update.later",
  "update.restartLater",
  "settings.langAuto",
  "settings.spelling",
  "menu.language.spell",
  "status.indentTitle",
  "status.cursors",
  "macro.namePlaceholder",
  "menu.macro",
  "menu.file",
  "menu.help",
  "menu.tools.extensions",
  "cmd.app.extensions",
  "cmd.tools.hash",
  "folder.title",
  "ce.dec",
  "ce.hex",
  "ce.oct",
  "ce.f.start",
  "ce.f.base",
  "outline.kind.trait",
  "outline.kind.struct",
  "outline.kind.enum",
  "outline.kind.interface",
  "outline.kind.type",
  "outline.kind.variable",
  "outline.kind.selector",
  "outline.kind.module",
  "outline.kind.section",
  "outline.kind.table",
]);

describe("locale files", () => {
  it("ships the 26 interface languages", () => {
    expect(files.map((f) => f.replace(".json", "")).sort()).toEqual(
      "ar cs da de es fa fi fr he hu it ja ko nb nl pl pt-BR pt-PT ro ru sv tr uk zh-CN zh-TW".split(" ").sort().filter((c) => c !== "en"),
    );
  });
  it("keeps the list of keys that may match English free of stale entries", () => {
    const used = new Set<string>();
    for (const f of files) {
      const l = read(f);
      for (const k of Object.keys(en)) if (l[k] === en[k]) used.add(k);
    }
    expect([...MAY_MATCH_ENGLISH].filter((k) => !(k in en) || !used.has(k))).toEqual([]);
  });
  for (const f of files) {
    describe(f, () => {
      const l = read(f);
      it("has exactly the English keys (100 % coverage, nothing stale)", () => {
        expect(Object.keys(en).filter((k) => !(k in l))).toEqual([]);
        expect(Object.keys(l).filter((k) => !(k in en))).toEqual([]);
      });
      it("keeps every {placeholder}", () => {
        const bad = Object.keys(en).filter((k) => typeof l[k] === "string" && placeholders(l[k]).join() !== placeholders(en[k]).join());
        expect(bad).toEqual([]);
      });
      it("has no string left in English (unless the key is in the list of words that stay the same)", () => {
        expect(Object.keys(en).filter((k) => l[k] === en[k] && !MAY_MATCH_ENGLISH.has(k))).toEqual([]);
      });
      it("has no empty values", () => {
        expect(Object.keys(l).filter((k) => !l[k]?.trim())).toEqual([]);
      });
    });
  }
});
