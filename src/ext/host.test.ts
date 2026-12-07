// @vitest-environment jsdom
// The review screen of an extension install: what it shows, and which names it refuses.
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ExtManifest, InspectedExtension } from "../lib/api";

const toasts: string[] = [];
const sheets: { title: string; text: string }[] = [];
let answer = true;
let installed: { manifest: ExtManifest; enabled: boolean; dir: string; builtin: boolean }[] = [];
const extInstall = vi.fn(async (_path: string, _allowSame: boolean, expected: InspectedExtension) => expected.manifest);
const extInspect = vi.fn();

vi.mock("../app/panels", () => ({ closeSidebarPanel: () => {}, openSidebarPanel: () => {} }));
vi.mock("../app/workspace", () => ({ workspace: {} }));
vi.mock("../ui/palette", () => ({ quickPick: vi.fn() }));
vi.mock("../ui/toast", () => ({ toast: (m: string) => void toasts.push(m) }));
vi.mock("../ui/dialog", () => ({
  openSheet: async (o: { title: string; body: Node | Node[] }) => {
    const box = document.createElement("div");
    box.append(...(Array.isArray(o.body) ? o.body : [o.body]));
    sheets.push({ title: o.title, text: box.textContent ?? "" });
    return answer;
  },
  promptText: vi.fn(),
}));
vi.mock("../lib/api", async (importOriginal) => {
  const real = await importOriginal<typeof import("../lib/api")>();
  return {
    ...real,
    api: {
      extList: async () => ({ extensions: installed, problems: [] }),
      extInspect: (p: string) => extInspect(p),
      extInstall: (p: string, a: boolean, e: InspectedExtension) => extInstall(p, a, e),
      setExtensionMenu: async () => {},
    },
  };
});

const host = await import("./host");
const { BUILTIN } = await import("./builtin");

const ZWJ = String.fromCharCode(0x200d);
const ZWNJ = String.fromCharCode(0x200c);

const manifest = (over: Partial<ExtManifest> = {}): ExtManifest => ({
  id: "com.example.hello",
  name: "Hello",
  version: "1.0.0",
  description: "Says hello.",
  author: "Ada",
  main: "main.js",
  permissions: ["editor.read"],
  contributes: { commands: [{ id: "hi", title: "Hi" }] },
  ...over,
});
const present = (m: ExtManifest) => ({ manifest: m, enabled: true, dir: "/x", builtin: false });
const offer = (m: ExtManifest) => extInspect.mockResolvedValue({ manifest: m, packageHash: "h" } satisfies InspectedExtension);

beforeEach(async () => {
  toasts.length = 0;
  sheets.length = 0;
  answer = true;
  installed = [];
  extInstall.mockClear();
  extInspect.mockReset();
  await host.initExtensions();
});

describe("the review screen", () => {
  it("shows the id of the extension, next to the author and the version", async () => {
    offer(manifest());
    expect(await host.installFrom("/p/hello.nnext")).toBe(true);
    expect(sheets).toHaveLength(1);
    expect(sheets[0].text).toContain("com.example.hello · Ada · version 1.0.0");
    expect(extInstall).toHaveBeenCalledTimes(1);
  });

  it("shows the id when the extension has no author", async () => {
    offer(manifest({ author: "" }));
    await host.installFrom("/p/hello.nnext");
    expect(sheets[0].text).toContain("com.example.hello · version 1.0.0");
  });
});

describe("names that are already taken", () => {
  it("refuses the name of an installed extension with another id, before anything is asked", async () => {
    installed = [present(manifest())];
    await host.initExtensions();
    offer(manifest({ id: "com.other.hello" }));
    expect(await host.installFrom("/p/x.nnext")).toBe(false);
    expect(sheets).toHaveLength(0);
    expect(extInstall).not.toHaveBeenCalled();
    expect(toasts.at(-1)).toContain("com.example.hello");
  });

  it("refuses a name that differs only by a zero width joiner or non-joiner", async () => {
    installed = [present(manifest())];
    await host.initExtensions();
    for (const name of [`Hel${ZWJ}lo`, `${ZWNJ}Hello`, `Hello${ZWJ}${ZWNJ}`]) {
      offer(manifest({ id: "com.other.hello", name }));
      expect(await host.installFrom("/p/x.nnext")).toBe(false);
    }
    expect(sheets).toHaveLength(0);
    expect(extInstall).not.toHaveBeenCalled();
  });

  it("refuses it the other way round too: the installed name has the joiner", async () => {
    installed = [present(manifest({ name: `He${ZWJ}llo` }))];
    await host.initExtensions();
    offer(manifest({ id: "com.other.hello" }));
    expect(await host.installFrom("/p/x.nnext")).toBe(false);
    expect(extInstall).not.toHaveBeenCalled();
  });

  it("refuses the name of a built-in extension", async () => {
    const name = BUILTIN[0].manifest.name;
    offer(manifest({ id: "com.other.builtin", name: `${name.slice(0, 2)}${ZWJ}${name.slice(2)}` }));
    expect(await host.installFrom("/p/x.nnext")).toBe(false);
    expect(extInstall).not.toHaveBeenCalled();
  });

  it("lets an update keep its name, and a different name through", async () => {
    installed = [present(manifest())];
    await host.initExtensions();
    offer(manifest({ version: "1.1.0" }));
    expect(await host.installFrom("/p/x.nnext")).toBe(true);
    offer(manifest({ id: "com.other.world", name: "World" }));
    expect(await host.installFrom("/p/y.nnext")).toBe(true);
    expect(extInstall).toHaveBeenCalledTimes(2);
  });

  it("does not treat a different letter as the same name", async () => {
    installed = [present(manifest())];
    await host.initExtensions();
    offer(manifest({ id: "com.other.hello", name: `Hell${String.fromCharCode(0x43e)}` })); // the last letter is Cyrillic
    expect(await host.installFrom("/p/x.nnext")).toBe(true);
  });
});
