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
