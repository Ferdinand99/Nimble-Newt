/** The part of a tab that decides whether a command applies to it. */
export interface TabLike {
  path: string | null;
  large: unknown;
}

/** Commands that apply only to some tabs, with the reason (a message key) shown when one is run anyway. */
export const TAB_DEPENDENT: Record<string, string> = {
  "compare.saved": "compare.needsFile",
};

/**
 * Whether the command applies to this tab. "Compare with Saved Version" needs a file on disk that the editor opened whole:
 * an untitled tab has no saved version, and a file in the large-file viewer is not compared this way. Everything else
 * is always available.
 */
export function commandAvailable(id: string, tab: TabLike | null): boolean {
  if (id === "compare.saved") return !!tab?.path && !tab.large;
  return true;
}
