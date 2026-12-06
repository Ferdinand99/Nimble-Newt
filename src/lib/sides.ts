// The two sides of the split view: which tab sits on which side, and the choices that follow from it. No editor code here.

export type Side = 0 | 1;
export type Orientation = "right" | "below";

export const otherSide = (s: Side): Side => (s === 0 ? 1 : 0);

/** The split as it is kept in the session. `first` is the left (or top) side, `second` the right (or bottom) one; the same id on both means two views of one tab. */
export interface SplitMeta {
  orientation: Orientation;
  first: string;
  second: string;
  /** The side that has the focus: 0 for `first`, 1 for `second`. */
  focus: Side;
  /** How much of the space the first side has, in percent. */
  ratio: number | null;
}

export const MIN_RATIO = 15;
export const MAX_RATIO = 85;
export const clampRatio = (r: number): number => Math.max(MIN_RATIO, Math.min(MAX_RATIO, r));

/**
 * What the session said about the split, checked against the tabs that exist. Anything that does not fit (a tab that is gone,
 * a value of the wrong kind) gives `null`: the session then opens as a single view, never as a broken one.
 */
export function parseSplit(raw: unknown, ids: ReadonlySet<string>): SplitMeta | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  const orientation = r.orientation === "below" ? "below" : r.orientation === "right" ? "right" : null;
  if (!orientation || typeof r.first !== "string" || typeof r.second !== "string") return null;
  if (!ids.has(r.first) || !ids.has(r.second)) return null;
  const ratio = typeof r.ratio === "number" && Number.isFinite(r.ratio) ? clampRatio(r.ratio) : null;
  return { orientation, first: r.first, second: r.second, focus: r.focus === 1 ? 1 : 0, ratio };
}

/**
 * The tab that takes the place of a closed one on its side: the nearest neighbour, the one that was to its right first, that is
 * not already shown on the other side. `remaining` is the tab order after the removal and `index` where the removed tab was.
 * `null` when every tab left is the one on the other side (or none is left).
 */
export function replacementFor(remaining: readonly string[], index: number, shownElsewhere: ReadonlySet<string>): string | null {
  for (let d = 0; d < remaining.length; d++) {
    for (const i of d === 0 ? [index] : [index + d, index - d]) {
      const id = remaining[i];
      if (id !== undefined && !shownElsewhere.has(id)) return id;
    }
  }
  return null;
}

/** The tab after (`dir` 1) or before (-1) `current` in the tab order, leaving out the ones that are shown on the other side. */
export function cycleTab(order: readonly string[], current: string | null, dir: 1 | -1, skip: ReadonlySet<string>): string | null {
  const from = current === null ? -1 : order.indexOf(current);
  for (let step = 1; step <= order.length; step++) {
    const id = order[(((from + dir * step) % order.length) + order.length) % order.length];
    if (id !== current && !skip.has(id)) return id;
  }
  return null;
}

/** The one replacement that turns `a` into `b`: what they share at the start and at the end stays. `null` when they are equal. */
export function diffRange(a: string, b: string): { from: number; to: number; insert: string } | null {
  if (a === b) return null;
  const max = Math.min(a.length, b.length);
  let start = 0;
  while (start < max && a.charCodeAt(start) === b.charCodeAt(start)) start++;
  let end = 0;
  while (end < max - start && a.charCodeAt(a.length - 1 - end) === b.charCodeAt(b.length - 1 - end)) end++;
  return { from: start, to: a.length - end, insert: b.slice(start, b.length - end) };
}

/** The side of the editor area a pointer is over while a tab is dragged: left or right half (top or bottom when the split is stacked). */
export function dropSide(x: number, y: number, rect: { left: number; top: number; width: number; height: number }, orientation: Orientation): Side | null {
  if (x < rect.left || y < rect.top || x > rect.left + rect.width || y > rect.top + rect.height) return null;
  return orientation === "below" ? (y < rect.top + rect.height / 2 ? 0 : 1) : x < rect.left + rect.width / 2 ? 0 : 1;
}
