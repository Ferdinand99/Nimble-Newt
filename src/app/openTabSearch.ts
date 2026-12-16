import { isolateHistory } from "@codemirror/commands";
import { SearchQuery } from "@codemirror/search";
import type { Text } from "@codemirror/state";
import type { Doc, Workspace } from "./workspace";

interface TabMatch {
  from: number;
  to: number;
  line: number;
  before: string;
  hit: string;
  after: string;
  insert: string | null;
}

export interface TabMatches {
  doc: Doc;
  path: string | null;
  title: string;
  text: Text;
  version: number;
  matches: TabMatch[];
}

export interface TabSearch {
  tabs: TabMatches[];
  skipped: number;
  truncated: boolean;
}

const LIMIT = 1500;
const CHARS = 96;

function searchable(doc: Doc): boolean {
  return !doc.large && !doc.missing && doc.mdView !== "read";
}

export function currentTab(workspace: Workspace, result: TabMatches): boolean {
  const { doc } = result;
  return workspace.docs.includes(doc) && searchable(doc) && doc.path === result.path &&
    doc.title === result.title && workspace.documentVersion(doc) === result.version &&
    workspace.stateOf(doc)?.doc === result.text;
}

// Match CodeMirror's find panel escapes and numeric capture substitutions.
function replacement(query: SearchQuery, groups?: RegExpExecArray): string {
  const text = query.replace.replace(/\\([nrt\\])/g, (_, key: "n" | "r" | "t" | "\\") =>
    ({ n: "\n", r: "\r", t: "\t", "\\": "\\" })[key] ?? key);
  if (!groups) return text;
  return text.replace(/\$([$&]|\d+)/g, (token, index: string) => {
    if (index === "$") return "$";
    if (index === "&") return groups[0];
    for (let length = index.length; length > 0; length--) {
      const group = Number(index.slice(0, length));
      if (group > 0 && group < groups.length) return groups[group] + index.slice(length);
    }
    return token;
  });
}

export async function searchOpenTabs(
  workspace: Workspace, query: SearchQuery, preview: boolean, isCurrent = () => true,
): Promise<TabSearch> {
  const result: TabSearch = { tabs: [], skipped: 0, truncated: false };
  let total = 0;
  for (const doc of [...workspace.docs]) {
    if (!isCurrent()) break;
    if (!workspace.docs.includes(doc)) continue;
    if (!searchable(doc) || !(await workspace.ensureLoaded(doc)) || !searchable(doc)) {
      result.skipped++;
      continue;
    }
    if (!isCurrent()) break;
    if (!workspace.docs.includes(doc)) continue;
    const state = workspace.stateOf(doc);
    if (!state) continue;
    const text = state.doc;
    const version = workspace.documentVersion(doc);
    const matches: TabMatch[] = [];
    const cursor = query.getCursor(state);
    for (let item = cursor.next(); !item.done; item = cursor.next()) {
      const { from, to, match, precise } = item.value as {
        from: number; to: number; match?: RegExpExecArray; precise?: boolean;
      };
      if (total === LIMIT) {
        result.truncated = true;
        break;
      }
      const line = text.lineAt(from);
      const end = text.lineAt(to);
      matches.push({
        from, to, line: line.number,
        before: text.sliceString(Math.max(line.from, from - CHARS), from),
        hit: text.sliceString(from, Math.min(to, from + CHARS)) + (to - from > CHARS ? "…" : ""),
        after: text.sliceString(to, Math.min(end.to, to + CHARS)),
        insert: preview && precise !== false ? replacement(query, match) : null,
      });
      total++;
    }
    if (matches.length) result.tabs.push({ doc, path: doc.path, title: doc.title, text, version, matches });
    if (result.truncated) break;
  }
  return result;
}

export function replaceInOpenTabs(workspace: Workspace, tabs: TabMatches[]): boolean {
  // Check every selected document before making the first edit. The edits and
  // checks are synchronous, including dispatch to the original of a mirrored tab.
  if (!tabs.every((tab) => currentTab(workspace, tab))) return false;
  for (const tab of tabs) {
    const changes = tab.matches.flatMap(({ from, to, insert }) =>
      insert === null || tab.text.sliceString(from, to) === insert ? [] : [{ from, to, insert }]);
    if (changes.length) workspace.updateState(tab.doc, { changes, annotations: isolateHistory.of("full"), userEvent: "input.replace" });
  }
  workspace.emit("tabs");
  workspace.updateWindowTitle();
  workspace.persist();
  return true;
}
