// Git in the margin and the branch in the status bar. Read only: the backend (`crates/core/src/git.rs`) reads the
// repository files itself and never starts a program. This file decides when to ask, and shows the answer.
import type { Text } from "@codemirror/state";
import { setGitMarks } from "../editor/gitGutter";
import { gitStripEffect } from "../editor/setup";
import { api, type GitFileState, type GitMarks, type GitStatus } from "../lib/api";
import { debounce } from "../lib/dom";
import { GIT_DEBOUNCE_MS, GIT_MAX_CHARS, GIT_RECHECK_MS, GIT_RETRY_MS, GIT_TIMEOUT_MS, hasMarkers, isTooLarge, needsMessage, withTimeout } from "../lib/git";
import { t } from "../lib/i18n";
import { settings } from "../lib/settings";
import { toast } from "../ui/toast";
import type { Doc, Workspace } from "./workspace";

interface Track {
  path: string;
  encoding: string;
  status: GitStatus;
  /** When the repository was last looked at. */
  checked: number;
  /** The length of the text that was too big for markers, until the text gets shorter again. */
  bigAt: number | null;
}

/** What a repository that could not be read looks like. */
const BROKEN: GitStatus = { state: "broken", branch: null, detached: false, unborn: false };

const tracks = new WeakMap<Doc, Track>();
const warned = new WeakSet<Doc>();
/** The key of the message for a state that switches the markers off although the user turned them on. */
const messageKey = (state: GitFileState): string =>
  state === "repoTooLarge"
    ? "toast.gitRepoTooLarge"
    : state === "untrusted"
      ? "toast.gitUntrusted"
      : state === "refused"
        ? "toast.gitRefused"
        : state === "linkedTree"
          ? "toast.gitLinkedTree"
          : state === "unsupportedConfig"
            ? "toast.gitUnsupportedConfig"
            : "toast.gitTooLarge";

/** What the status bar shows for a tab: the repository's answer, and what that means for the margin right now. */
export function gitInfo(doc: Doc | null): { status: GitStatus; state: GitFileState } | null {
  const tr = doc && tracks.get(doc);
  if (!doc || !tr) return null;
  const state: GitFileState = tr.bigAt !== null && tr.status.state === "tracked" ? "tooLarge" : tr.status.state;
  return { status: tr.status, state };
}

/** Hooks the Git markers and the branch name into the workspace. Returns a function that undoes it (for tests). */
export function initGit(ws: Workspace): () => void {
  let enabled = false;
  /** Files whose repository did not answer in time (or at all): not asked about again before `until`, and each failure waits longer. */
  const gaveUp = new Map<string, { until: number; failures: number }>();
  const timeoutWarned = new WeakSet<Doc>();
  /** Calls that were given up on and have not come back: another is not started before they do (each holds a thread in the backend). */
  const stuck = new Map<string, Promise<unknown>>();
  let inflight = false;
  let again = false;
  const known = new Set<string>();

  const eligible = (d: Doc | null): d is Doc & { path: string } => enabled && !!d && !!d.path && !d.large && !!ws.stateOf(d);

  /** Shows no markers in the tab: the strip goes and the markers with it. */
  const clear = (doc: Doc): void => {
    if (ws.stateOf(doc)) ws.updateState(doc, { effects: [setGitMarks.of([]), gitStripEffect(false)] });
  };

  const warn = (doc: Doc, state: GitFileState): void => {
    if (!(isTooLarge(state) || needsMessage(state)) || warned.has(doc)) return;
    warned.add(doc);
    toast(t(messageKey(state), { name: doc.title }), "info");
  };

  /** The text is too big for markers (or the backend said so): off until it gets shorter. */
  const big = (doc: Doc, tr: Track, length: number): void => {
    tr.bigAt = length;
    clear(doc);
    warn(doc, "tooLarge");
    ws.emit("git");
  };

  /** The tabs that are on a side: with a split, both have their markers. */
  const shown = (d: Doc): boolean => ws.shownDocs().includes(d);
  /** The text the markers of a tab on screen were worked out for, so that the tab of the side that does not have the focus is not asked again for text that did not change. */
  const computedFor = new WeakMap<Doc, Text>();

  const computeMarks = async (doc: Doc): Promise<void> => {
    const tr = tracks.get(doc);
    if (!tr || !hasMarkers(tr.status.state) || !shown(doc) || doc.large) return;
    const state = ws.stateOf(doc);
    if (!state) return;
    if (inflight) {
      again = true;
      return;
    }
    const sent = state.doc;
    if (tr.bigAt !== null) {
      if (sent.length >= tr.bigAt) return;
      tr.bigAt = null;
      ws.updateState(doc, { effects: gitStripEffect(true) });
      ws.emit("git");
    }
    if (sent.length > GIT_MAX_CHARS) {
      big(doc, tr, sent.length);
      return;
    }
    inflight = true;
    let result = await withTimeout<GitMarks>(api.gitMarks(tr.path, sent.toString()), GIT_TIMEOUT_MS);
    inflight = false;
    if (result && !Array.isArray(result.marks)) result = null;
    const stale = !enabled || !shown(doc) || ws.stateOf(doc)?.doc !== sent || doc.path !== tr.path;
    if (result && !stale) {
      if (result.state === "tooLarge") big(doc, tr, sent.length);
      else if (result.state === "tracked") {
        ws.updateState(doc, { effects: setGitMarks.of(result.marks) });
        computedFor.set(doc, sent);
      }
    }
    // The text moved on while the backend worked: ask again for the text as it is now.
    if (again || stale) {
      again = false;
      if (enabled) schedule();
    }
  };

  const schedule = debounce(() => {
    for (const doc of ws.shownDocs()) {
      if (doc !== ws.active && computedFor.get(doc) === ws.stateOf(doc)?.doc) continue;
      void computeMarks(doc);
    }
  }, GIT_DEBOUNCE_MS);

  /** Tabs whose repository is being looked at right now, and those that must be looked at again when that is done. */
  const refreshing = new Map<Doc, { path: string; encoding: string }>();
  const refreshAgain = new Set<Doc>();

  const refresh = async (doc: Doc): Promise<void> => {
    if (!eligible(doc)) {
      untrack(doc);
      return;
    }
    const path = doc.path;
    const encoding = doc.diskEncoding;
    const running = refreshing.get(doc);
    if (running) {
      // The same question is already on its way; a different one (the file was saved under another name) waits for it.
      if (running.path !== path || running.encoding !== encoding) refreshAgain.add(doc);
      return;
    }
    refreshing.set(doc, { path, encoding });
    let status: GitStatus = BROKEN;
    const waiting = gaveUp.get(path);
    if (waiting && Date.now() >= waiting.until && stuck.has(path)) {
      // The last call has still not come back: wait another period instead of starting a second one.
      gaveUp.set(path, { failures: waiting.failures, until: Date.now() + GIT_RETRY_MS[Math.min(waiting.failures - 1, GIT_RETRY_MS.length - 1)] });
    } else if (!waiting || Date.now() >= waiting.until) {
      const call = api.gitRefresh(path, encoding);
      const answer = await withTimeout<GitStatus>(call, GIT_TIMEOUT_MS);
      if (answer === null) {
        stuck.set(path, call);
        const free = () => void stuck.delete(path);
        call.then(free, free);
        const failures = (waiting?.failures ?? 0) + 1;
        gaveUp.set(path, { failures, until: Date.now() + GIT_RETRY_MS[Math.min(failures - 1, GIT_RETRY_MS.length - 1)] });
        if (!timeoutWarned.has(doc)) {
          timeoutWarned.add(doc);
          toast(t("toast.gitTimeout", { name: doc.title }), "info");
        }
      } else {
        gaveUp.delete(path);
        if (answer && typeof answer.state === "string") status = answer;
      }
    }
    refreshing.delete(doc);
    if (enabled && ws.docs.includes(doc)) {
      if (doc.path === path) apply(doc, path, encoding, status);
      else refreshAgain.add(doc);
    }
    if (refreshAgain.delete(doc) && enabled) void refresh(doc);
  };

  const apply = (doc: Doc, path: string, encoding: string, status: GitStatus): void => {
    const prev = tracks.get(doc);
    const tr: Track = { path, encoding, status, checked: Date.now(), bigAt: prev?.bigAt ?? null };
    tracks.set(doc, tr);
    known.add(path);
    if (hasMarkers(status.state)) {
      ws.updateState(doc, { effects: gitStripEffect(tr.bigAt === null) });
      if (shown(doc)) void computeMarks(doc);
    } else {
      clear(doc);
      warn(doc, status.state);
    }
    ws.emit("git");
  };

  const untrack = (doc: Doc): void => {
    if (!tracks.has(doc)) return;
    tracks.delete(doc);
    clear(doc);
    ws.emit("git");
  };

  /** Looks at the tabs that are shown again when they have not been looked at lately, or when their file or encoding changed. */
  const check = (force = false): void => {
    for (const doc of ws.shownDocs()) {
      if (!eligible(doc)) {
        untrack(doc);
        continue;
      }
      const tr = tracks.get(doc);
      const stale = !tr || tr.path !== doc.path || tr.encoding !== doc.diskEncoding || force || Date.now() - tr.checked > GIT_RECHECK_MS;
      if (stale) void refresh(doc);
      else if (hasMarkers(tr.status.state) && (doc === ws.active || computedFor.get(doc) !== ws.stateOf(doc)?.doc)) void computeMarks(doc);
    }
  };

  /** Tabs that were closed no longer need their `HEAD` version in the backend. */
  const prune = (): void => {
    const open = new Set(ws.docs.map((d) => d.path).filter((p): p is string => !!p));
    for (const p of [...known]) {
      if (open.has(p)) continue;
      known.delete(p);
      void api.gitForget(p).catch(() => {});
    }
  };

  const unsubscribe = ws.on((kind) => {
    if (!enabled) return;
    if (kind === "doc") {
      const doc = ws.active;
      const tr = doc && tracks.get(doc);
      if (doc && (!tr || tr.path !== doc.path || tr.encoding !== doc.diskEncoding)) check();
      else if (tr && hasMarkers(tr.status.state)) schedule();
    } else if (kind === "active") check();
    else if (kind === "tabs") {
      prune();
      check();
    }
  });

  const setEnabled = (on: boolean): void => {
    if (on === enabled) return;
    enabled = on;
    if (on) {
      check(true);
      return;
    }
    schedule.cancel();
    gaveUp.clear();
    for (const d of ws.docs) {
      tracks.delete(d);
      clear(d);
    }
    for (const p of known) void api.gitForget(p).catch(() => {});
    known.clear();
    ws.emit("git");
  };

  let disposed = false;
  settings.onChange((_s, changed) => {
    if (!disposed && changed.includes("gitMarkers")) setEnabled(settings.value.gitMarkers);
  });
  const onFocus = (): void => {
    if (enabled) check();
  };
  window.addEventListener("focus", onFocus);
  setEnabled(settings.value.gitMarkers);

  return () => {
    disposed = true;
    unsubscribe();
    window.removeEventListener("focus", onFocus);
    setEnabled(false);
  };
}
