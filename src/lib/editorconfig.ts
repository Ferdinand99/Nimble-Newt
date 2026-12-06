import type { Text } from "@codemirror/state";
import type { Encoding, Eol } from "./api";
import type { Indent } from "./logic";

/**
 * What the `.editorconfig` files say about one file, as the backend resolved it (`editorconfig_for` and the `editorconfig`
 * part of an opened file). A `null` property is not set: the editor keeps its own choice for it.
 */
export interface EditorConfigInfo {
  indentStyle: "tab" | "space" | null;
  indentSize: number | null;
  eol: Eol | null;
  charset: Encoding | null;
  trimTrailingWhitespace: boolean | null;
  insertFinalNewline: boolean | null;
  /** The `.editorconfig` files that were used, nearest first. */
  files: string[];
  /** Why a file or a value was ignored. */
  warnings: string[];
}

/** True when at least one property applies to the file. */
export function isActive(ec: EditorConfigInfo | null | undefined): boolean {
  return !!ec && (ec.indentStyle !== null || ec.indentSize !== null || ec.eol !== null || ec.charset !== null || ec.trimTrailingWhitespace !== null || ec.insertFinalNewline !== null);
}

/** The indentation a file gets: what the `.editorconfig` sets wins, what it leaves out stays as `base`. */
export function mergeIndent(base: Indent, ec: EditorConfigInfo | null | undefined): Indent {
  if (!ec) return base;
  return {
    useTabs: ec.indentStyle === null ? base.useTabs : ec.indentStyle === "tab",
    size: ec.indentSize ?? base.size,
  };
}

export interface SaveRules {
  trimTrailingWhitespace: boolean | null;
  insertFinalNewline: boolean | null;
}

export interface TextChange {
  from: number;
  to: number;
  insert?: string;
}

const TRAILING = /[ \t]+$/;

/**
 * The edits a save applies for `trim_trailing_whitespace` (spaces and tabs at the end of every line) and
 * `insert_final_newline` (`true`: the text ends with a line break unless it is empty; `false`: it does not end with one).
 * The edits do not overlap and refer to `doc`, so they can go into one transaction. An empty list means the text is
 * already as the rules want it.
 */
export function saveChanges(doc: Text, rules: SaveRules): TextChange[] {
  const trim = rules.trimTrailingWhitespace === true;
  const changes: TextChange[] = [];
  /** Where the last line that still has something on it ends, once trimmed; -1 when there is none. */
  let contentEnd = -1;
  let contentLine = 0;
  for (let n = 1; n <= doc.lines; n++) {
    const line = doc.line(n);
    let end = line.to;
    if (trim) {
      const m = TRAILING.exec(line.text);
      if (m) {
        end = line.from + m.index;
        changes.push({ from: end, to: line.to });
      }
    }
    if (end > line.from) {
      contentEnd = end;
      contentLine = n;
    }
  }
  if (rules.insertFinalNewline === true && contentLine === doc.lines && contentEnd >= 0) {
    // The last line has text and no line break after it.
    const last = changes[changes.length - 1];
    if (last && last.to === doc.length) last.insert = "\n";
    else changes.push({ from: doc.length, to: doc.length, insert: "\n" });
  } else if (rules.insertFinalNewline === false && contentLine < doc.lines) {
    // Empty lines at the end: drop them together with the line break before them.
    const from = Math.max(contentEnd, 0);
    while (changes.length && changes[changes.length - 1].from >= from) changes.pop();
    changes.push({ from, to: doc.length });
  }
  return changes;
}

/** The text of `doc` after `changes`, for tests and for checking whether a save would change anything. */
export function applyChanges(text: string, changes: TextChange[]): string {
  let out = "";
  let at = 0;
  for (const c of changes) {
    out += text.slice(at, c.from) + (c.insert ?? "");
    at = c.to;
  }
  return out + text.slice(at);
}
