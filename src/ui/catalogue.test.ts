// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";

const open = vi.hoisted(() => vi.fn());
const installFromCatalogue = vi.hoisted(() => vi.fn());
const rows = vi.hoisted(() => ({ list: [] as { id: string; version: string }[] }));
vi.mock("../lib/api", () => ({ api: { catalogOpen: open } }));
vi.mock("../ext/host", () => ({
  installFromCatalogue,
  listExtensions: () => rows.list,
  permissionText: (p: string) => `perm:${p}`,
}));
// The sheet itself is the app's own dialog; here it only hosts the body and lets the test close it.
vi.mock("./dialog", () => ({
  openSheet: (o: { body: Node | Node[]; onOpen?: () => void }) => {
    const box = document.body.appendChild(document.createElement("div"));
    box.append(...(Array.isArray(o.body) ? o.body : [o.body]));
    o.onOpen?.();
    return Promise.resolve(null);
  },
}));

import { openCatalogueSheet } from "./catalogue";

const entry = (over: Record<string, unknown> = {}) => ({
  id: "com.example.hello", name: "Hello", description: "Says hello.", author: "Ada", license: "Apache-2.0 OR MIT", version: "1.0.0", minAppVersion: null,
  permissions: ["editor.read", "ui"], url: "https://example.invalid/x.nnext", sha256: "0".repeat(64), size: 10, unsupported: null, mixedScript: false, ...over,
});
const settle = () => new Promise((r) => setTimeout(r, 0));

beforeEach(() => {
  document.body.replaceChildren();
  open.mockReset();
  installFromCatalogue.mockReset();
  rows.list = [];
});

describe("the catalogue sheet", () => {
  it("fetches nothing until it is opened, then lists what the backend verified", async () => {
    expect(open).not.toHaveBeenCalled();
    open.mockResolvedValue({ indexVersion: 5, generated: "2026-12-07T10:00:00Z", skipped: [], extensions: [entry()] });
    await openCatalogueSheet();
    await settle();
    expect(open).toHaveBeenCalledTimes(1);
    const text = document.body.textContent!;
    expect(text).toContain("Hello");
    expect(text).toContain("Says hello.");
    expect(text).toContain("Ada · Apache-2.0 OR MIT · perm:editor.read · perm:ui");
    expect(text).toContain("raw.githubusercontent.com");
    expect(text).toContain("2026-12-07T10:00:00Z");
    expect(document.querySelector("button")!.textContent).toBe("Install");
  });

  it("installs by id and version, never by address", async () => {
    open.mockResolvedValue({ indexVersion: 5, generated: "d", skipped: [], extensions: [entry()] });
    installFromCatalogue.mockResolvedValue(true);
    await openCatalogueSheet();
    await settle();
    (document.querySelector("button.btn-primary") as HTMLButtonElement).click();
    await settle();
    expect(installFromCatalogue).toHaveBeenCalledWith("com.example.hello", "1.0.0");
    expect(installFromCatalogue.mock.calls[0]).toHaveLength(2);
  });

  it("offers Update for a newer version, and marks an installed or unavailable entry", async () => {
    rows.list = [{ id: "com.example.hello", version: "0.9.0" }];
    open.mockResolvedValue({
      indexVersion: 5, generated: "d", skipped: [],
      extensions: [entry(), entry({ id: "com.example.same", name: "Same", version: "2.0.0" }), entry({ id: "com.example.new", name: "New", unsupported: { kind: "newerApp", detail: "9.0.0" } })],
    });
    rows.list.push({ id: "com.example.same", version: "2.0.0" });
    await openCatalogueSheet();
    await settle();
    const buttons = [...document.querySelectorAll("button.btn-primary")].map((b) => b.textContent);
    expect(buttons).toEqual(["Update"]);
    const text = document.body.textContent!;
    expect(text).toContain("Installed");
    expect(text).toContain("Needs Nimble Newt 9.0.0 or newer");
  });

  it("says what went wrong, offers a retry, and the rest of the app is untouched", async () => {
    open.mockRejectedValueOnce({ kind: "offline", message: "the catalogue server could not be reached" });
    await openCatalogueSheet();
    await settle();
    expect(document.body.querySelector('[role="alert"]')!.textContent).toContain("can't be reached");
    expect(document.body.querySelector("ul")).toBeNull();
    open.mockResolvedValueOnce({ indexVersion: 6, generated: "d", skipped: [], extensions: [] });
    ([...document.querySelectorAll("button")].find((b) => b.textContent === "Try again") as HTMLButtonElement).click();
    await settle();
    expect(document.body.textContent).toContain("The catalogue lists no extensions yet.");
    expect(open).toHaveBeenCalledTimes(2);
  });

  it("notes the entries that were left out and the names that mix alphabets", async () => {
    open.mockResolvedValue({
      indexVersion: 5, generated: "d",
      skipped: [{ id: "com.example.bad", version: "1.0.0", reason: "name has an invisible character" }],
      extensions: [entry({ id: "com.example.look", name: "Wоrd", mixedScript: true }), entry()],
    });
    await openCatalogueSheet();
    await settle();
    const text = document.body.textContent!;
    expect(text).toContain("left out of the list");
    expect(text).toContain("mixes alphabets");
    // The two entries and, for the extension that was left out, a row that says so (not an older version of something else).
    expect(document.body.querySelectorAll("li").length).toBe(3);
    expect(text).toContain("com.example.bad");
    expect(text).toContain("Not available (failed checks)");
  });

  it("shows an extension whose newest version failed the checks as not available, not as its older version", async () => {
    open.mockResolvedValue({
      indexVersion: 5, generated: "d",
      skipped: [{ id: "com.example.hello", version: "1.0.1", reason: "description has a line separator" }],
      extensions: [entry()],
    });
    await openCatalogueSheet();
    await settle();
    const text = document.body.textContent!;
    expect(text).toContain("Not available (failed checks)");
    expect(text).toContain("1.0.1");
    expect(document.body.querySelector("button.btn-primary")).toBeNull();
    expect(text).not.toContain("Says hello.");
  });

  it("shows a refusal of the signature or of an older index as such, with the hint that a publish takes a few minutes", async () => {
    open.mockRejectedValueOnce({ kind: "badSignature", message: "x" });
    await openCatalogueSheet();
    await settle();
    expect(document.body.textContent).toContain("signature of the catalogue is not valid");
    expect(document.body.textContent).toContain("just updated, try again in a few minutes");
    document.body.replaceChildren();
    open.mockRejectedValueOnce({ kind: "rollback", message: "x" });
    await openCatalogueSheet();
    await settle();
    expect(document.body.textContent).toContain("older than one seen before");
    expect(document.body.textContent).toContain("try again in a few minutes");
    document.body.replaceChildren();
    open.mockRejectedValueOnce({ kind: "offline", message: "x" });
    await openCatalogueSheet();
    await settle();
    expect(document.body.textContent).not.toContain("a few minutes");
  });
});
