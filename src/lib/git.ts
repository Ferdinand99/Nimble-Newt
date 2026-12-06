import type { GitFileState, GitStatus } from "./api";

/** Text bigger than this (in characters) is not sent to the backend: change markers are off for it. The backend has the same limit in bytes. */
export const GIT_MAX_CHARS = 2 * 1024 * 1024;

/** How long typing must pause before the markers are worked out again. */
export const GIT_DEBOUNCE_MS = 300;
/** How long the backend may take to look at a repository before the tab is treated as having none. */
export const GIT_TIMEOUT_MS = 5000;
/** How long a tab is left alone after the repository did not answer in time: the first time, the second, and every time after. */
export const GIT_RETRY_MS = [60_000, 300_000, 900_000];
/** The least time between two looks at the repository for the same tab (switching back and forth between tabs). */
export const GIT_RECHECK_MS = 2000;

/** Whether the margin shows markers for a file in this state. */
export const hasMarkers = (s: GitFileState): boolean => s === "tracked";

/** The states that need a message although the file may be fine: nothing is shown, and the user should know why. */
export const needsMessage = (s: GitFileState): boolean => s === "untrusted" || s === "refused" || s === "linkedTree" || s === "unsupportedConfig";

/** Resolves with the answer, with `null` when it takes longer than `ms`, or with `undefined` when it fails: a stuck backend never stalls the editor. */
export function withTimeout<T>(p: Promise<T>, ms: number): Promise<T | null | undefined> {
  return new Promise((resolve) => {
    const timer = setTimeout(() => resolve(null), ms);
    p.then(
      (v) => {
        clearTimeout(timer);
        resolve(v);
      },
      () => {
        clearTimeout(timer);
        resolve(undefined);
      },
    );
  });
}

/** The states that show the branch in the status bar: the file is in a repository that could be read. */
export const showsBranch = (s: GitStatus | null | undefined): s is GitStatus & { branch: string } =>
  !!s && !!s.branch && s.state !== "noRepo" && s.state !== "untrusted" && s.state !== "broken";

/** The reasons that need a message: the user switched the feature on and it is off for this file. */
export const isTooLarge = (s: GitFileState): boolean => s === "tooLarge" || s === "repoTooLarge";

/** The text of the status bar item, as `[key, args]` for `t()`: the branch, or the commit when `HEAD` is detached. */
export function branchLabel(s: GitStatus & { branch: string }): [string, Record<string, string>] {
  const name = cleanName(s.branch);
  if (s.detached) return ["git.detached", { id: name }];
  if (s.unborn) return ["git.unborn", { branch: name }];
  return ["git.branch", { branch: name }];
}

/** A name from a repository as shown: no control characters, and none that change the direction of text or are invisible. */
export function cleanName(name: string): string {
  return name.replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu, "").slice(0, 200);
}
