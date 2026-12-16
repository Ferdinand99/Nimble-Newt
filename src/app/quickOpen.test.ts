// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from "vitest";
import { api } from "../lib/api";
import { saveFolderState } from "./folderState";
import { quickOpen } from "./quickOpen";
import { workspace } from "./workspace";
import { toast } from "../ui/toast";

vi.mock("./workspace", () => ({ workspace: { docs: [], recent: [], openPaths: vi.fn(async () => {}) } }));
vi.mock("../lib/api", () => ({ api: { findFiles: vi.fn(), docWrite: vi.fn(async () => {}) } }));
vi.mock("../ui/toast", () => ({ toast: vi.fn() }));

const input = () => document.querySelector<HTMLInputElement>(".palette-input")!;
const options = () => [...document.querySelectorAll<HTMLElement>('[role="option"]')];
const type = (value: string) => {
  input().value = value;
  input().dispatchEvent(new Event("input", { bubbles: true }));
};
const key = (key: string) => input().dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }));
const labels = () => options().map((item) => item.querySelector(".palette-label")?.textContent);

beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(api.findFiles).mockReset();
  workspace.docs = [];
  workspace.recent = [];
  document.body.replaceChildren();
  saveFolderState({ root: null, showHidden: false });
  HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  HTMLDialogElement.prototype.close = function () {
    this.open = false;
    this.dispatchEvent(new Event("close"));
  };
  HTMLElement.prototype.scrollIntoView = vi.fn();
});

it("finds unopened files and opens the selected duplicate basename by relative path", async () => {
  saveFolderState({ root: "/project", showHidden: true });
  vi.mocked(api.findFiles).mockResolvedValue(["/project/src/config.ts", "/project/docs/config.ts"]);
  const opening = quickOpen();
  type("config.ts");
  await vi.waitFor(() => expect(labels()).toEqual(["config.ts", "config.ts"]));
  expect(api.findFiles).toHaveBeenCalledWith("/project", "config.ts", 200, true);
  expect(options().map((item) => item.querySelector(".palette-detail")?.textContent)).toEqual(["src", "docs"]);
  key("ArrowDown");
  key("Enter");
  await opening;
  expect(workspace.openPaths).toHaveBeenCalledWith(["/project/docs/config.ts"]);
});

it("keeps recent files usable and preserves the selected item as folder matches arrive", async () => {
  saveFolderState({ root: "/project" });
  workspace.recent = ["/project/old.txt", "/project/other.txt"];
  let complete!: (files: string[]) => void;
  vi.mocked(api.findFiles).mockImplementation(() => new Promise((resolve) => { complete = resolve; }));
  const opening = quickOpen();
  type("o");
  key("ArrowDown");
  expect(options()[1].textContent).toContain("other.txt");
  await vi.waitFor(() => expect(api.findFiles).toHaveBeenCalledTimes(1));
  complete(["/project/opened-later.txt", "/project/other.txt"]);
  await vi.waitFor(() => expect(labels()).toEqual(["old.txt", "other.txt", "opened-later.txt"]));
  key("Enter");
  await opening;
  expect(workspace.openPaths).toHaveBeenCalledWith(["/project/other.txt"]);
});

it("finds a recent file by relative path even when its basename alone does not match", async () => {
  saveFolderState({ root: "/project" });
  workspace.recent = ["/project/src/config.ts"];
  vi.mocked(api.findFiles).mockResolvedValue(workspace.recent);
  const opening = quickOpen();
  type("src/config");
  await vi.waitFor(() => expect(labels()).toEqual(["config.ts"]));
  key("Enter");
  await opening;
  expect(workspace.openPaths).toHaveBeenCalledWith(["/project/src/config.ts"]);
});

it("discards late results when the query or workspace changes", async () => {
  saveFolderState({ root: "/old" });
  workspace.recent = ["/old/src/config.ts"];
  const pending: Array<(paths: string[]) => void> = [];
  vi.mocked(api.findFiles).mockImplementation(() => new Promise((resolve) => pending.push(resolve)));
  const opening = quickOpen();
  type("before");
  await vi.waitFor(() => expect(pending).toHaveLength(1));
  type("config");
  const details = () => options().map((item) => item.querySelector(".palette-detail")?.textContent);
  expect(details()).toEqual(["src"]);
  await vi.waitFor(() => expect(pending).toHaveLength(2));
  saveFolderState({ root: "/new" });
  expect(details()).toEqual(["/old/src"]);
  await vi.waitFor(() => expect(pending).toHaveLength(3));
  pending[2](["/new/src/config.ts"]);
  await vi.waitFor(() => expect(details()).toEqual(["/old/src", "src"]));
  pending[0](["/old/before.txt"]);
  pending[1](["/old/docs/config.ts"]);
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
  expect(details()).toEqual(["/old/src", "src"]);
  key("ArrowDown");
  key("Enter");
  await opening;
  expect(workspace.openPaths).toHaveBeenCalledWith(["/new/src/config.ts"]);
});

it("preserves recent-only search and the empty message with no workspace", async () => {
  await quickOpen();
  expect(toast).toHaveBeenCalledTimes(1);
  expect(document.querySelector(".palette")).toBeNull();
  workspace.recent = ["/recent/first.txt", "/recent/second.txt"];
  const opening = quickOpen();
  type("second");
  expect(labels()).toEqual(["second.txt"]);
  key("Enter");
  await opening;
  expect(workspace.openPaths).toHaveBeenCalledWith(["/recent/second.txt"]);
  expect(api.findFiles).not.toHaveBeenCalled();
});

it("does not reopen or steal focus after the picker closes with a search pending", async () => {
  saveFolderState({ root: "/project" });
  let complete!: (paths: string[]) => void;
  vi.mocked(api.findFiles).mockImplementation(() => new Promise((resolve) => { complete = resolve; }));
  const opening = quickOpen();
  type("needle");
  await vi.waitFor(() => expect(api.findFiles).toHaveBeenCalledTimes(1));
  document.querySelector("dialog")!.close();
  await opening;
  complete(["/project/needle.txt"]);
  await Promise.resolve();
  expect(document.querySelector("dialog")).toBeNull();
  expect(workspace.openPaths).not.toHaveBeenCalled();
});
