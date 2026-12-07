import type { CatalogEntry, CatalogFailure, CatalogUnsupported } from "../lib/api";

/** The locale key of the sentence that tells the user why the catalogue could not be used. */
export function failureKey(kind: string): string {
  switch (kind) {
    case "offline":
      return "cat.error.offline";
    case "timeout":
      return "cat.error.timeout";
    case "server":
      return "cat.error.server";
    case "badSignature":
    case "unsigned":
      return "cat.error.signature";
    case "rollback":
      return "cat.error.rollback";
    case "tooLarge":
    case "malformed":
    case "redirect":
      return "cat.error.invalid";
    case "notConfigured":
      return "cat.error.notConfigured";
    case "package":
      return "cat.error.package";
    default:
      return "cat.error.other";
  }
}

/** What a rejected `invoke` carries: the serialized `Failure` of the backend, or (for anything else) a string. */
export function asFailure(e: unknown): CatalogFailure {
  if (e && typeof e === "object" && "kind" in e && "message" in e) {
    const f = e as { kind: unknown; message: unknown };
    return { kind: String(f.kind), message: String(f.message) };
  }
  return { kind: "other", message: typeof e === "string" ? e : String(e) };
}

/**
 * A signature that does not match, or an index that looks older than one seen, can be the moment after a publish: the two files and
 * the CDN in front of them are cached for a few minutes, not always together. The sheet says so; nothing from the catalogue was used.
 */
export const needsRetryHint = (kind: string): boolean => kind === "badSignature" || kind === "unsigned" || kind === "rollback";

export type RowAction = "install" | "update" | "installed" | "unsupported";

/** What the button of an entry does, given the version that is installed (if any). Only a newer version is an update. */
export function rowAction(entry: Pick<CatalogEntry, "version" | "unsupported">, installedVersion: string | null): RowAction {
  if (entry.unsupported) return "unsupported";
  if (installedVersion === null) return "install";
  return compareVersions(entry.version, installedVersion) > 0 ? "update" : "installed";
}

/** Semantic-version precedence of two plain `x.y.z[-pre]` versions (build metadata ignored), for the button above. */
export function compareVersions(a: string, b: string): number {
  const parse = (v: string) => {
    const [core, pre = ""] = v.split("+")[0].split(/-(.*)/s);
    return { nums: core.split(".").map((n) => Number(n) || 0), pre };
  };
  const x = parse(a);
  const y = parse(b);
  for (let i = 0; i < 3; i++) {
    const d = (x.nums[i] ?? 0) - (y.nums[i] ?? 0);
    if (d !== 0) return Math.sign(d);
  }
  if (x.pre === y.pre) return 0;
  if (x.pre === "") return 1;
  if (y.pre === "") return -1;
  return x.pre < y.pre ? -1 : 1;
}

/** The reason an entry cannot be installed, as the locale key and its argument. */
export function unsupportedText(u: CatalogUnsupported): { key: string; args: Record<string, string> } {
  return u.kind === "newerApp"
    ? { key: "cat.unsupportedApp", args: { version: u.detail } }
    : { key: "cat.unsupportedPermission", args: { permission: u.detail } };
}

/**
 * One row per extension, by name: the newest version this app can install, or the newest one when it can install none (the row then
 * says why). The index may list a few versions of an extension; an older one is what a newer version that needs a newer app falls back to.
 */
export function listedEntries(entries: CatalogEntry[]): CatalogEntry[] {
  const best = new Map<string, CatalogEntry>();
  for (const e of entries) {
    const cur = best.get(e.id);
    const better =
      !cur ||
      (cur.unsupported !== null && e.unsupported === null) ||
      (cur.unsupported === null) === (e.unsupported === null) && compareVersions(e.version, cur.version) > 0;
    if (better) best.set(e.id, e);
  }
  return [...best.values()].sort((a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id));
}

/** One row of the list: an entry the app can show, or an extension whose newest version failed the checks. */
export type ListRow = { kind: "entry"; entry: CatalogEntry } | { kind: "failed"; id: string; name: string; version: string };

const PLAIN_VERSION = /^\d+\.\d+\.\d+(?:[-+].*)?$/;

/**
 * The rows of the list: `listedEntries`, except that an extension whose **newest** version was left out (it failed the app's checks:
 * `skipped`) is shown as "not available (failed checks)" and not as its older version. A user must not be offered version 1.0.0 as
 * the newest when the index lists 1.0.1, which may be the fix of a flaw in 1.0.0. A skipped version that cannot be read as a version
 * counts as newer, to be on the safe side. An extension with nothing but skipped versions is shown too.
 */
export function listRows(entries: CatalogEntry[], skipped: { id: string; version: string }[]): ListRow[] {
  const best = new Map(listedEntries(entries).map((e) => [e.id, e] as const));
  const failed = new Map<string, string>();
  for (const s of skipped) {
    if (!s.id) continue;
    const seen = failed.get(s.id);
    const higher = seen === undefined || !PLAIN_VERSION.test(s.version) || (PLAIN_VERSION.test(seen) && compareVersions(s.version, seen) > 0);
    if (higher) failed.set(s.id, s.version);
  }
  const rows = new Map<string, ListRow>([...best].map(([id, entry]) => [id, { kind: "entry", entry }]));
  for (const [id, version] of failed) {
    const cur = best.get(id);
    const newer = !cur || !PLAIN_VERSION.test(version) || compareVersions(version, cur.version) > 0;
    if (newer) rows.set(id, { kind: "failed", id, name: cur?.name ?? id, version });
  }
  const name = (r: ListRow) => (r.kind === "entry" ? r.entry.name : r.name);
  return [...rows.values()].sort((a, b) => name(a).localeCompare(name(b)));
}
