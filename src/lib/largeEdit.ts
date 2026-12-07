// Editing in the large-file viewer: what a key does to the line being edited, and how failures of the backend read.
// The edits themselves are kept and applied in Rust (nimble_core::largeedit); the viewer edits one line at a time.
import type { LargeEditLine, LargeEditState, LargeFailure } from "./api";

/** What a key in the field of the line being edited does. `null`: the field handles it (typing, moving the caret). */
export type LineAction = "split" | "joinPrev" | "joinNext" | "up" | "down" | "cancel" | "deleteLine" | "undo" | "redo";

export interface LineKey {
  key: string;
  shift: boolean;
  /** Ctrl, or Cmd on macOS. */
  mod: boolean;
  alt: boolean;
  selStart: number;
  selEnd: number;
  /** Length of the text in the field. */
  length: number;
  /** 0-based line being edited and the number of lines. */
  line: number;
  total: number;
  /** The text in the field differs from the line: Ctrl+Z then undoes typing in the field, not an earlier edit. */
  changed: boolean;
  mac: boolean;
}

export function lineAction(k: LineKey): LineAction | null {
  if (k.alt) return null;
  const key = k.key.length === 1 ? k.key.toLowerCase() : k.key;
  const plain = !k.mod && !k.shift;
  const collapsed = k.selStart === k.selEnd;
  if (k.key === "Escape") return "cancel";
  if (key === "Enter" && plain) return "split";
  if (key === "ArrowUp" && plain) return k.line > 0 ? "up" : null;
  if (key === "ArrowDown" && plain) return k.line + 1 < k.total ? "down" : null;
  if (key === "Backspace" && plain && collapsed && k.selStart === 0 && k.line > 0) return "joinPrev";
  if (key === "Delete" && plain && collapsed && k.selEnd === k.length && k.line + 1 < k.total) return "joinNext";
  if (key === "k" && k.mod && k.shift) return "deleteLine";
  if (k.mod && !k.changed) {
    if (key === "z") return k.shift ? "redo" : "undo";
    if (key === "y" && !k.mac && !k.shift) return "redo";
  }
  return null;
}

/** The two halves of a line split at the caret (a selection is dropped, as typing Enter over it would). */
export function splitAt(text: string, selStart: number, selEnd: number): [string, string] {
  return [text.slice(0, selStart), text.slice(selEnd)];
}

/** True when `e` is a failure the backend reported for an edit or a save, of `kind` when given. */
export function isLargeFailure(e: unknown, kind?: LargeFailure["kind"]): e is LargeFailure {
  if (!e || typeof e !== "object") return false;
  const k = (e as { kind?: unknown }).kind;
  return typeof k === "string" && typeof (e as { message?: unknown }).message === "string" && (kind === undefined || k === kind);
}

/** The message key for a line that cannot be edited. */
export function lineProblemKey(reason: LargeEditLine["reason"]): string {
  return reason === "long" ? "large.lineLong" : reason === "cr" ? "large.lineCr" : "large.lineInvalid";
}

/** The message key for a file that cannot be edited now, or `null` when it can. */
export function editBlockedKey(st: Pick<LargeEditState, "editable" | "reason">): string | null {
  if (st.editable) return null;
  if (st.reason === "detached") return "large.detached";
  return st.reason === "oddLength" ? "large.oddLength" : st.reason === "saving" ? "large.savingWait" : "large.bannerIndexing";
}

/** Percent of a save that is done. */
export function savePercent(written: number, total: number): number {
  return total > 0 ? Math.min(100, Math.floor((written / total) * 100)) : 0;
}
