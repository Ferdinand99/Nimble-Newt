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

/** Where the text of a line ends once the spaces and tabs at its end are gone. A plain scan from the end: linear in the
 * run it removes, where a pattern such as /[ \t]+$/ is quadratic for a long run of spaces in the middle of a line. */
function trimmedEnd(text: string): number {
  let end = text.length;
  while (end > 0) {
    const c = text.charCodeAt(end - 1);
    if (c !== 32 && c !== 9) break;
    end--;
  }
  return end;
}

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
      const keep = trimmedEnd(line.text);
      if (keep < line.text.length) {
        end = line.from + keep;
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

// ---- line ending and encoding: never converted without the user ---------------------------------------------------

/** What a file looks like, for deciding whether the line ending or encoding in a config can be taken without harm. */
export interface Shape {
  /** No bytes at all. */
  empty: boolean;
  /** No line break: the file has no line ending to convert. */
  singleLine: boolean;
  /** Only characters 0 to 127, which are the same bytes in UTF-8 and ISO-8859-1. */
  ascii: () => boolean;
}

/**
 * `size` is the number of bytes the file has, when known. A file that decodes to no text can still have bytes (a byte
 * order mark and nothing else), and then a config must not drop or change them: "empty" means zero bytes, and an
 * unknown size counts as not empty.
 */
export function shapeOf(text: string, size: number | null): Shape {
  const ascii = () => {
    for (let i = 0; i < text.length; i++) if (text.charCodeAt(i) > 127) return false;
    return true;
  };
  return { empty: size === 0, singleLine: !/[\r\n]/.test(text), ascii };
}

/** Encodings that write plain ASCII text as the same bytes. */
const SAME_BYTES_FOR_ASCII = new Set(["UTF-8", "ISO-8859-1"]);

export interface Current {
  eol: Eol;
  encoding: Encoding;
}

/**
 * What a config may change in a file that is opened without anyone noticing: only what changes nothing in the file. An
 * empty file takes any encoding, a file without a line break takes any line ending, and plain ASCII text can be called
 * UTF-8 or ISO-8859-1 either way. Everything else would rewrite an existing file at the next save and is left to
 * {@link pendingConversion}.
 */
export function adoptable(ec: EditorConfigInfo | null | undefined, cur: Current, shape: Shape): { eol: Eol | null; encoding: Encoding | null } {
  const eol = ec?.eol && ec.eol !== cur.eol && shape.singleLine ? ec.eol : null;
  const same = ec?.charset && SAME_BYTES_FOR_ASCII.has(ec.charset) && SAME_BYTES_FOR_ASCII.has(cur.encoding) && shape.ascii();
  const encoding = ec?.charset && ec.charset !== cur.encoding && (shape.empty || same) ? ec.charset : null;
  return { eol, encoding };
}

export interface Difference<T> {
  want: T;
  have: T;
}

/**
 * What the config asks for that the file does not have: the line ending or encoding the tab would have to be converted
 * to. `null` when the tab already has what the config asks for, or the config asks for nothing.
 */
export function pendingConversion(ec: EditorConfigInfo | null | undefined, cur: Current): { eol: Difference<Eol> | null; charset: Difference<Encoding> | null } | null {
  if (!ec) return null;
  const eol = ec.eol !== null && ec.eol !== cur.eol ? { want: ec.eol, have: cur.eol } : null;
  const charset = ec.charset !== null && ec.charset !== cur.encoding ? { want: ec.charset, have: cur.encoding } : null;
  return eol || charset ? { eol, charset } : null;
}
