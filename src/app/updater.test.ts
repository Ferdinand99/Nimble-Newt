// @vitest-environment jsdom
// Installing an update ends the process, and the session does not keep the edits of a large file.
import { beforeEach, describe, expect, it, vi } from "vitest";

type Sheet = { title: string; choices?: { value: unknown }[]; onOpen?: (d: unknown, close: (v: unknown) => void) => void };
const order: string[] = [];
let confirms: boolean[] = [];
let restartChoice = true;
const sheets: Sheet[] = [];

const maps: unknown[] = [];
const confirmLargeEdits = vi.fn(async (dropped?: unknown) => {
  maps.push(dropped);
  order.push("confirm");
  return confirms.shift() ?? true;
});
const installUpdate = vi.fn(async () => void order.push("install"));
const restartApp = vi.fn(async () => void order.push("restart"));
const checkUpdate = vi.fn(async () => ({ version: "9.9.9", notes: "n" }));
const toasts: string[] = [];

vi.mock("@tauri-apps/api/app", () => ({ getVersion: async () => "0.5.0" }));
vi.mock("./largeEdits", () => ({ confirmLargeEdits: (d?: unknown) => confirmLargeEdits(d) }));
vi.mock("./workspace", () => ({ workspace: { flush: async () => {} } }));
vi.mock("../ui/toast", () => ({ toast: (m: string) => void toasts.push(m) }));
vi.mock("../lib/api", async (importOriginal) => {
  const real = await importOriginal<typeof import("../lib/api")>();
  return { ...real, api: { checkUpdate: () => checkUpdate(), installUpdate: () => installUpdate(), restartApp: () => restartApp() } };
});
vi.mock("../ui/dialog", () => ({
  openSheet: (o: Sheet) => {
    sheets.push(o);
    const values = (o.choices ?? []).map((c) => c.value);
    if (values.includes("install")) return Promise.resolve("install");
    if (values.includes(true)) return Promise.resolve(restartChoice);
    // The progress sheet closes when the update is done.
    return new Promise((resolve) => o.onOpen?.(null, (v) => resolve(v)));
  },
}));

const { checkForUpdates } = await import("./updater");

describe("installing an update", () => {
  beforeEach(() => {
    order.length = 0;
    maps.length = 0;
    sheets.length = 0;
    toasts.length = 0;
    confirms = [];
    restartChoice = true;
    confirmLargeEdits.mockClear();
    installUpdate.mockClear();
    restartApp.mockClear();
  });

  it("asks about large-file edits before it downloads, and again right before the restart", async () => {
    await checkForUpdates(true);
    expect(order).toEqual(["confirm", "install", "confirm", "restart"]);
    // One map for both questions, so edits the user chose to drop are not asked about twice.
    expect(maps[0]).toBeInstanceOf(Map);
    expect(maps[1]).toBe(maps[0]);
  });

  it("does not install when the question is cancelled, and offers the update again", async () => {
    confirms = [false];
    await checkForUpdates(true);
    expect(installUpdate).not.toHaveBeenCalled();
    expect(restartApp).not.toHaveBeenCalled();
    expect(order).toEqual(["confirm"]);
    // Still available: a later check offers it again.
    confirms = [true, true];
    await checkForUpdates(true);
    expect(installUpdate).toHaveBeenCalledTimes(1);
  });

  it("does not restart when the question before the restart is cancelled", async () => {
    confirms = [true, false];
    await checkForUpdates(true);
    expect(installUpdate).toHaveBeenCalledTimes(1);
    expect(restartApp).not.toHaveBeenCalled();
    expect(toasts.at(-1)).toContain("next time you start");
  });

  it("does not ask before the restart when the user chose to restart later", async () => {
    restartChoice = false;
    await checkForUpdates(true);
    expect(order).toEqual(["confirm", "install"]);
  });
});
