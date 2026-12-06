// @vitest-environment jsdom
// A Markdown tab in its Read or Split view on the first side: another tab put on the right half opens a split with two editors.
import { describe, expect, it, vi } from "vitest";
import type { SessionMeta } from "../lib/api";

const toasts: string[] = [];
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setTitle: async () => {} }) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), save: vi.fn() }));
vi.mock("../ui/toast", () => ({ toast: (m: string) => void toasts.push(m) }));
vi.mock("../ui/dialog", () => ({ openSheet: vi.fn(async () => "discard"), confirmSheet: vi.fn(async () => true) }));
vi.mock("../ui/largeView", () => ({ LargeViewer: class { setVisible() {} destroy() {} setFollow() {} } }));
vi.mock("./markdownLib", () => ({ renderChunksAsync: async () => [], highlightBlocks: async () => {}, Superseded: class extends Error {} }));
vi.mock("../lib/api", async (importOriginal) => {
  const real = await importOriginal<typeof import("../lib/api")>();
  return {
    ...real,
    api: {
      sessionSave: async (_m: SessionMeta) => {},
      bufferWrite: vi.fn(async () => {}),
      bufferDelete: vi.fn(async () => {}),
      docWrite: vi.fn(async () => {}),
      mdForget: vi.fn(async () => {}),
      mdPrepare: vi.fn(async () => {}),
      fileMeta: vi.fn(async () => ({ size: 10, large: false })),
      editorconfigFor: vi.fn(async () => ({ files: [], warnings: [] })),
    },
  };
});

Range.prototype.getClientRects = () => Object.assign([], { item: () => null }) as unknown as DOMRectList;
Range.prototype.getBoundingClientRect = () => new DOMRect();
(globalThis as unknown as { ResizeObserver: unknown }).ResizeObserver = class { observe() {} disconnect() {} unobserve() {} };

const col = document.createElement("div");
const host = document.createElement("div");
host.id = "editor";
col.append(host);
document.body.replaceChildren(col);

const { workspace } = await import("./workspace");
const split = await import("./split");
await import("./markdownView");
workspace.mount(host);

describe("Markdown reading views and the split", () => {
  it("dropping another tab on the right half opens a split with both tabs editable, and the Markdown tab is shown as the editor", async () => {
    const md = workspace.newDoc("# Title\n\ntext\n", false);
    md.title = "a.md";
    md.langId = "markdown";
    md.mdView = "read";
    const b = workspace.newDoc("bravo", false);
    await workspace.activate(md.id);
    expect(col.classList.contains("md-read")).toBe(true);
    await split.placeTab(b.id, 1);
    const afterDrop = { split: workspace.split, sideDoc: [...workspace.sideDoc], mdView: md.mdView, primaryReadOnly: workspace.primary.state.readOnly };
    expect(afterDrop).toEqual({ split: true, sideDoc: [md.id, b.id], mdView: "edit", primaryReadOnly: false });
  });

  it("the same with the Split view (editor and rendered document), by putting the other tab on the first side", async () => {
    split.closeSplit();
    workspace.docs = [];
    workspace.sideDoc = [null, null];
    const md = workspace.newDoc("# Title", false);
    md.title = "b.md";
    md.langId = "markdown";
    md.mdView = "split";
    const other = workspace.newDoc("other", false);
    await workspace.activate(md.id);
    await split.placeTab(other.id, 0);
    expect({ split: workspace.split, mdView: md.mdView, primaryReadOnly: workspace.primary.state.readOnly }).toEqual({ split: true, mdView: "edit", primaryReadOnly: false });
    expect(workspace.sideDoc).toEqual([other.id, md.id]);
  });
});
