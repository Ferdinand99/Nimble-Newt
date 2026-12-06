import type { GitFileState, GitStatus } from "./api";

/** Text bigger than this (in characters) is not sent to the backend: change markers are off for it. The backend has the same limit in bytes. */
export const GIT_MAX_CHARS = 2 * 1024 * 1024;

/** How long typing must pause before the markers are worked out again. */
export const GIT_DEBOUNCE_MS = 300;
/** The least time between two looks at the repository for the same tab (switching back and forth between tabs). */
export const GIT_RECHECK_MS = 2000;

/** Whether the margin shows markers for a file in this state. */
export const hasMarkers = (s: GitFileState): boolean => s === "tracked";

/** The states that show the branch in the status bar: the file is in a repository that could be read. */
export const showsBranch = (s: GitStatus | null | undefined): s is GitStatus & { branch: string } =>
  !!s && !!s.branch && s.state !== "noRepo" && s.state !== "untrusted" && s.state !== "broken";

/** The reasons that need a message: the user switched the feature on and it is off for this file. */
export const isTooLarge = (s: GitFileState): boolean => s === "tooLarge" || s === "repoTooLarge";

/** The text of the status bar item, as `[key, args]` for `t()`: the branch, or the commit when `HEAD` is detached. */
export function branchLabel(s: GitStatus & { branch: string }): [string, Record<string, string>] {
  if (s.detached) return ["git.detached", { id: s.branch }];
  if (s.unborn) return ["git.unborn", { branch: s.branch }];
  return ["git.branch", { branch: s.branch }];
}
