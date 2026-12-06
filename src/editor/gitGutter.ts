import { RangeSet, RangeSetBuilder, StateEffect, StateField, type EditorState, type Extension } from "@codemirror/state";
import { GutterMarker, gutter } from "@codemirror/view";
import type { GitMark, GitMarkKind } from "../lib/api";
import { t } from "../lib/i18n";

/** A line (or the edge between two lines) the text in the editor changed against the version in the last Git commit. */
class GitMarker extends GutterMarker {
  constructor(readonly kind: GitMarkKind) {
    super();
  }
  override eq(other: GutterMarker): boolean {
    return other instanceof GitMarker && other.kind === this.kind;
  }
  override toDOM(): Node {
    const el = document.createElement("span");
    el.className = `cm-git-mark cm-git-${this.kind}`;
    el.title = t(`git.mark.${this.kind}`);
    return el;
  }
}
const markers: Record<GitMarkKind, GitMarker> = {
  added: new GitMarker("added"),
  changed: new GitMarker("changed"),
  removed: new GitMarker("removed"),
  removedEnd: new GitMarker("removedEnd"),
};

/** Replaces all markers with these (from the backend). Lines are 1-based. */
export const setGitMarks = StateEffect.define<GitMark[]>();

function build(state: EditorState, marks: readonly GitMark[]): RangeSet<GitMarker> {
  const lines = state.doc.lines;
  const byLine = new Map<number, GitMarker>();
  for (const m of marks) {
    for (let i = 0; i < Math.max(1, m.len); i++) {
      const n = m.line + i;
      if (n < 1 || n > lines) continue;
      // A line that is changed and also has lines removed above it shows the change.
      const have = byLine.get(n);
      if (!have || m.kind === "added" || m.kind === "changed") byLine.set(n, markers[m.kind]);
      if (m.kind === "removed" || m.kind === "removedEnd") break;
    }
  }
  const b = new RangeSetBuilder<GitMarker>();
  for (const n of [...byLine.keys()].sort((x, y) => x - y)) {
    const from = state.doc.line(n).from;
    b.add(from, from, byLine.get(n)!);
  }
  return b.finish();
}

/** The markers that are on screen. They move with the text until the backend sends new ones. */
export const gitMarkField = StateField.define<RangeSet<GitMarker>>({
  create: () => RangeSet.empty,
  update(value, tr) {
    value = value.map(tr.changes);
    for (const e of tr.effects) if (e.is(setGitMarks)) value = build(tr.state, e.value);
    return value;
  },
});

/** The kinds of the markers in the editor, by 1-based line (for tests and the status bar). */
export function gitMarkLines(state: EditorState): Map<number, GitMarkKind> {
  const out = new Map<number, GitMarkKind>();
  const cur = state.field(gitMarkField).iter();
  while (cur.value) {
    out.set(state.doc.lineAt(cur.from).number, cur.value.kind);
    cur.next();
  }
  return out;
}

/** The thin strip next to the line numbers. Only part of a tab that is in a repository (see `gitGutterExtension`). */
const strip = gutter({
  class: "cm-git-gutter",
  markers: (view) => view.state.field(gitMarkField),
  initialSpacer: () => markers.added,
});

/** The field is always there (so that markers survive a tab switch); the strip is added only while the tab has markers. */
export const gitFieldExtension: Extension = gitMarkField;
export const gitStripExtension: Extension = strip;
