// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { LIMITS, type Permission } from "./protocol";

const stage = vi.hoisted(() => vi.fn<(html: string) => Promise<string>>());
const release = vi.hoisted(() => vi.fn<(id: string) => Promise<void>>());
vi.mock("@tauri-apps/api/core", () => ({ convertFileSrc: (id: string, scheme: string) => `${scheme}://localhost/${id}` }));
vi.mock("../lib/api", () => ({ api: { sandboxStage: stage, sandboxRelease: release } }));

import { Sandbox } from "./sandbox";

/** Starts a sandbox against a fake document server and plays the part of the iframe. */
async function boot(granted: Permission[] = [], handle: (m: string, p: Record<string, unknown>) => Promise<unknown> = async () => null) {
  const onDead = vi.fn();
  const sb = new Sandbox("ext.test", "EXT_CODE();", granted, handle, onDead);
  const started = sb.start();
  const started_ = started.then(
    () => null,
    (e: Error) => e,
  );
  await vi.advanceTimersByTimeAsync(0);
  const frame = document.querySelector("iframe") as HTMLIFrameElement | null;
  const win = frame?.contentWindow ?? null;
  const posted = win ? vi.spyOn(win, "postMessage").mockImplementation(() => {}) : null;
  /** The iframe sends the app a message. */
  const fromFrame = async (data: unknown, source: unknown = win) => {
    window.dispatchEvent(new MessageEvent("message", { data, source: source as MessageEventSource }));
    await vi.advanceTimersByTimeAsync(0);
  };
  return { sb, onDead, started, started_, frame, posted, fromFrame };
}

describe("Sandbox", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    stage.mockReset().mockResolvedValue("doc1");
    release.mockReset().mockResolvedValue();
  });
  afterEach(() => {
    document.body.innerHTML = "";
    vi.useRealTimers();
  });

  it("serves a sandboxed document that starts the extension in a worker, and is ready once the worker says so", async () => {
    const { sb, frame, fromFrame, started } = await boot();
    expect(stage).toHaveBeenCalledOnce();
    const html = stage.mock.calls[0][0];
    expect(html).toContain("worker-src blob:");
    expect(html).toContain("EXT_CODE();"); // inside NN_WORKER_SOURCE, after the worker bootstrap
    expect(html).toContain("nimble");
    expect(frame!.getAttribute("sandbox")).toBe("allow-scripts");
    expect(frame!.getAttribute("src")).toBe("nnext://localhost/doc1");
    expect(sb.running).toBe(true);
    await fromFrame({ event: "ready" });
    await expect(started).resolves.toBeUndefined();
  });

  it("only listens to its own iframe", async () => {
    const { started_, fromFrame, sb } = await boot();
    await fromFrame({ event: "ready" }, window);
    await fromFrame({ event: "worker-failed", message: "x" }, null);
    expect(sb.running).toBe(true);
    vi.advanceTimersByTime(LIMITS.startTimeoutMs);
    expect((await started_)?.message).toMatch(/did not start/);
  });

  it("fails the start, destroys the iframe and reports it when the worker cannot be created or parsed", async () => {
    const { sb, onDead, started_, fromFrame } = await boot();
    await fromFrame({ event: "worker-failed", message: "SyntaxError: bad" });
    expect((await started_)?.message).toBe("SyntaxError: bad");
    expect(sb.running).toBe(false);
    expect(document.querySelector("iframe")).toBeNull();
    expect(onDead).toHaveBeenCalledWith("start-failed");
    expect(release).toHaveBeenCalledWith("doc1");
  });

  it("gives up when the worker never reports ready", async () => {
    const { started_, onDead } = await boot();
    await vi.advanceTimersByTimeAsync(LIMITS.startTimeoutMs);
    expect((await started_)?.message).toMatch(/did not start/);
    expect(onDead).toHaveBeenCalledWith("start-timeout");
  });

  it("runs a command, and settles it with the reply", async () => {
    const { sb, posted, fromFrame } = await boot();
    await fromFrame({ event: "ready" });
    const done = sb.run("go", { locale: "en" });
    expect(posted).toHaveBeenCalledWith({ id: 1, method: "command.run", params: { command: "go", context: { locale: "en" } } }, "*");
    await fromFrame({ id: 1, result: null });
    await expect(done).resolves.toBeUndefined();
  });

  it("kills the extension when the iframe reports that it terminated the worker", async () => {
    const { sb, onDead, frame, posted, fromFrame } = await boot();
    await fromFrame({ event: "ready" });
    const done = sb.run("spin");
    const rejected = done.then(
      () => null,
      (e: Error) => e,
    );
    expect(posted).toHaveBeenCalled();
    await fromFrame({ event: "timeout", id: 1 });
    expect((await rejected)?.message).toMatch(/took too long/);
    expect(onDead).toHaveBeenCalledExactlyOnceWith("command-timeout");
    expect(sb.running).toBe(false);
    expect(frame!.isConnected).toBe(false);
    expect(release).toHaveBeenCalledWith("doc1");
  });

  it("ignores a timeout report for a command that is not running", async () => {
    const { sb, onDead, fromFrame } = await boot();
    await fromFrame({ event: "ready" });
    await fromFrame({ event: "timeout", id: 99 });
    await fromFrame({ event: "timeout" });
    expect(sb.running).toBe(true);
    expect(onDead).not.toHaveBeenCalled();
  });

  it("keeps its own, longer clock as a backstop in case the iframe never reports", async () => {
    const { sb, onDead, fromFrame } = await boot();
    await fromFrame({ event: "ready" });
    const rejected = sb.run("spin").then(
      () => null,
      (e: Error) => e,
    );
    await vi.advanceTimersByTimeAsync(LIMITS.commandTimeoutMs + LIMITS.commandBackstopMs - 1);
    expect(onDead).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect((await rejected)?.message).toMatch(/took too long/);
    expect(onDead).toHaveBeenCalledWith("command-timeout");
    expect(LIMITS.commandBackstopMs).toBeGreaterThan(0);
  });

  it("holds the clock in the iframe and here, until released (once)", async () => {
    const { sb, onDead, posted, fromFrame } = await boot();
    await fromFrame({ event: "ready" });
    const done = sb.run("ask");
    const release_ = sb.hold();
    expect(posted).toHaveBeenLastCalledWith({ control: "hold" }, "*");
    await vi.advanceTimersByTimeAsync(10 * LIMITS.commandTimeoutMs);
    expect(onDead).not.toHaveBeenCalled();
    release_();
    release_();
    expect(posted!.mock.calls.filter((c) => (c[0] as { control?: string }).control === "release")).toHaveLength(1);
    await fromFrame({ id: 1, result: null });
    await expect(done).resolves.toBeUndefined();
    expect(onDead).not.toHaveBeenCalled();
  });

  it("answers a call from the extension only if it passes the checks, and refuses one without the permission", async () => {
    const handle = vi.fn(async () => "the text");
    const { sb, posted, fromFrame } = await boot(["editor.read"], handle);
    await fromFrame({ event: "ready" });
    void sb.run("go");
    await fromFrame({ id: 5, method: "editor.getText", params: {} });
    expect(handle).toHaveBeenCalledWith("editor.getText", {});
    expect(posted).toHaveBeenLastCalledWith({ id: 5, result: "the text" }, "*");
    await fromFrame({ id: 6, method: "editor.replaceAll", params: { text: "x" } });
    expect(posted).toHaveBeenLastCalledWith({ id: 6, error: expect.stringContaining("editor.write") }, "*");
    await fromFrame({ id: 7, method: "fs.read", params: {} });
    expect(posted).toHaveBeenLastCalledWith({ id: 7, error: expect.stringContaining("unknown method") }, "*");
    expect(handle).toHaveBeenCalledTimes(1);
  });

  describe("ui calls", () => {
    const uiCalls: [string, Record<string, unknown>][] = [
      ["ui.message", { text: "hi" }],
      ["ui.prompt", { title: "t" }],
      ["ui.pick", { title: "t", items: ["a"] }],
    ];

    it.each(uiCalls)("refuses %s while no command of the extension is running", async (method, params) => {
      const handle = vi.fn(async () => null);
      const { posted, fromFrame, onDead, sb } = await boot(["ui"], handle);
      await fromFrame({ event: "ready" });
      await fromFrame({ id: 5, method, params });
      expect(handle).not.toHaveBeenCalled();
      expect(posted).toHaveBeenLastCalledWith({ id: 5, error: expect.stringContaining("only allowed while a command") }, "*");
      // It is an error for the caller, not a reason to kill the extension.
      expect(onDead).not.toHaveBeenCalled();
      expect(sb.running).toBe(true);
    });

    it.each(uiCalls)("answers %s while a command runs", async (method, params) => {
      const handle = vi.fn(async () => "answer");
      const { sb, posted, fromFrame } = await boot(["ui"], handle);
      await fromFrame({ event: "ready" });
      void sb.run("go");
      await fromFrame({ id: 5, method, params });
      expect(handle).toHaveBeenCalledWith(method, params);
      expect(posted).toHaveBeenLastCalledWith({ id: 5, result: "answer" }, "*");
    });

    it("refuses again once the command has finished, also a call that arrives late", async () => {
      const handle = vi.fn(async () => null);
      const { sb, posted, fromFrame } = await boot(["ui"], handle);
      await fromFrame({ event: "ready" });
      const done = sb.run("go");
      await fromFrame({ id: 5, method: "ui.message", params: { text: "during" } });
      await fromFrame({ id: 1, result: null });
      await expect(done).resolves.toBeUndefined();
      expect(handle).toHaveBeenCalledTimes(1);
      await fromFrame({ id: 6, method: "ui.message", params: { text: "after" } });
      expect(handle).toHaveBeenCalledTimes(1);
      expect(posted).toHaveBeenLastCalledWith({ id: 6, error: expect.stringContaining("only allowed while a command") }, "*");
    });

    const acting: [string, Record<string, unknown>][] = [
      ["editor.getText", {}],
      ["editor.getSelection", {}],
      ["editor.getLanguage", {}],
      ["editor.getFileName", {}],
      ["editor.replaceSelection", { text: "x" }],
      ["editor.insertText", { text: "x" }],
      ["editor.replaceAll", { text: "x" }],
      ["clipboard.writeText", { text: "x" }],
      ["panel.setContent", { html: "<p>x</p>" }],
    ];

    it.each(acting)("refuses %s while no command is running, and answers it during one", async (method, params) => {
      const handle = vi.fn(async () => "v");
      const { sb, posted, fromFrame, onDead } = await boot(["editor.read", "editor.write", "clipboard.write", "ui.panel"], handle);
      await fromFrame({ event: "ready" });
      await fromFrame({ id: 5, method, params });
      expect(handle).not.toHaveBeenCalled();
      expect(posted).toHaveBeenLastCalledWith({ id: 5, error: expect.stringContaining("only allowed while a command") }, "*");
      void sb.run("go");
      await fromFrame({ id: 6, method, params });
      expect(handle).toHaveBeenCalledWith(method, params);
      expect(posted).toHaveBeenLastCalledWith({ id: 6, result: "v" }, "*");
      expect(onDead).not.toHaveBeenCalled();
    });

    it("does not gate storage or command registration", async () => {
      const handle = vi.fn(async () => "v");
      const { sb, posted, fromFrame } = await boot(["storage"], handle);
      await fromFrame({ event: "ready" });
      await fromFrame({ id: 5, method: "storage.get", params: { key: "k" } });
      await fromFrame({ id: 6, method: "storage.set", params: { key: "k", value: "v" } });
      await fromFrame({ id: 7, method: "commands.register", params: { id: "go" } });
      expect(handle).toHaveBeenCalledTimes(2);
      expect(sb.hasCommand("go")).toBe(true);
      expect(posted).toHaveBeenLastCalledWith({ id: 7, result: null }, "*");
    });

    it("announces the panel handler without a running command, and refuses panel calls without ui.panel", async () => {
      const handle = vi.fn(async () => "v");
      const { sb, posted, fromFrame } = await boot(["ui.panel"], handle);
      await fromFrame({ event: "ready" });
      expect(sb.hasCommand("$panel")).toBe(false);
      await fromFrame({ id: 5, method: "panel.listen", params: {} });
      expect(sb.hasCommand("$panel")).toBe(true);
      expect(handle).not.toHaveBeenCalled(); // the sandbox itself takes note of it
      expect(posted).toHaveBeenLastCalledWith({ id: 5, result: null }, "*");
      // Showing something in the panel is acting for the user, so it needs a run (a command or a panel event).
      await fromFrame({ id: 6, method: "panel.setContent", params: { html: "<p>late</p>" } });
      expect(handle).not.toHaveBeenCalled();
      expect(posted).toHaveBeenLastCalledWith({ id: 6, error: expect.stringContaining("only allowed while a command") }, "*");
      expect(sb.busy).toBe(false);
      void sb.run("$panel", { type: "open" });
      expect(sb.busy).toBe(true);
      await fromFrame({ id: 7, method: "panel.setContent", params: { html: "<p>now</p>" } });
      expect(handle).toHaveBeenCalledWith("panel.setContent", { html: "<p>now</p>" });
    });

    it("refuses panel calls for an extension without ui.panel", async () => {
      const handle = vi.fn(async () => "v");
      const { sb, posted, fromFrame } = await boot(["ui", "editor.read"], handle);
      await fromFrame({ event: "ready" });
      void sb.run("go");
      await fromFrame({ id: 5, method: "panel.setContent", params: { html: "x" } });
      await fromFrame({ id: 6, method: "panel.listen", params: {} });
      expect(handle).not.toHaveBeenCalled();
      expect(sb.hasCommand("$panel")).toBe(false);
      expect(posted).toHaveBeenLastCalledWith({ id: 6, error: expect.stringContaining('"ui.panel"') }, "*");
    });

    it("allows one dialog at a time, also when a timer of the extension asks for another", async () => {
      let answer: (v: unknown) => void = () => {};
      const handle = vi.fn(() => new Promise<unknown>((r) => (answer = r)));
      const { sb, posted, fromFrame } = await boot(["ui"], handle);
      await fromFrame({ event: "ready" });
      void sb.run("go");
      await fromFrame({ id: 5, method: "ui.prompt", params: { title: "one" } });
      await fromFrame({ id: 6, method: "ui.pick", params: { title: "two", items: ["a"] } });
      expect(handle).toHaveBeenCalledTimes(1);
      expect(posted).toHaveBeenLastCalledWith({ id: 6, error: expect.stringContaining("already open") }, "*");
      answer("typed");
      await vi.advanceTimersByTimeAsync(0);
      expect(posted).toHaveBeenLastCalledWith({ id: 5, result: "typed" }, "*");
      // Closed: the next one is fine.
      void fromFrame({ id: 7, method: "ui.prompt", params: { title: "three" } });
      await vi.advanceTimersByTimeAsync(0);
      expect(handle).toHaveBeenCalledTimes(2);
    });

    it("refuses document and clipboard writes while a dialog of the extension is open, but not reads", async () => {
      let answer: (v: unknown) => void = () => {};
      const handle = vi.fn((method: string) => (method === "ui.prompt" ? new Promise<unknown>((r) => (answer = r)) : Promise.resolve("v")));
      const { sb, posted, fromFrame } = await boot(["ui", "editor.read", "editor.write", "clipboard.write"], handle);
      await fromFrame({ event: "ready" });
      void sb.run("go");
      await fromFrame({ id: 5, method: "ui.prompt", params: { title: "one" } });
      for (const [i, [method, params]] of (
        [
          ["editor.replaceSelection", { text: "x" }],
          ["editor.insertText", { text: "x" }],
          ["editor.replaceAll", { text: "x" }],
          ["clipboard.writeText", { text: "x" }],
        ] as [string, Record<string, unknown>][]
      ).entries()) {
        await fromFrame({ id: 10 + i, method, params });
        expect(posted).toHaveBeenLastCalledWith({ id: 10 + i, error: expect.stringContaining("while a dialog") }, "*");
      }
      expect(handle).toHaveBeenCalledTimes(1);
      await fromFrame({ id: 20, method: "editor.getText", params: {} });
      expect(posted).toHaveBeenLastCalledWith({ id: 20, result: "v" }, "*");
      // Once the dialog is closed the command may write again.
      answer("typed");
      await vi.advanceTimersByTimeAsync(0);
      await fromFrame({ id: 21, method: "editor.replaceAll", params: { text: "y" } });
      expect(posted).toHaveBeenLastCalledWith({ id: 21, result: "v" }, "*");
    });

    it("caps the toasts of one command run and starts counting again with the next run", async () => {
      const handle = vi.fn(async () => null);
      const { sb, posted, fromFrame, onDead } = await boot(["ui"], handle);
      await fromFrame({ event: "ready" });
      void sb.run("go");
      for (let i = 0; i < LIMITS.messagesPerCommand + 3; i++) await fromFrame({ id: 100 + i, method: "ui.message", params: { text: "t" } });
      expect(handle).toHaveBeenCalledTimes(LIMITS.messagesPerCommand);
      expect(posted).toHaveBeenLastCalledWith({ id: 100 + LIMITS.messagesPerCommand + 2, error: expect.stringContaining("messages per command") }, "*");
      await fromFrame({ id: 1, result: null });
      void sb.run("go");
      await fromFrame({ id: 500, method: "ui.message", params: { text: "t" } });
      expect(handle).toHaveBeenCalledTimes(LIMITS.messagesPerCommand + 1);
      expect(onDead).not.toHaveBeenCalled();
    });
  });

  it("registers commands the extension announces", async () => {
    const { sb, fromFrame } = await boot();
    await fromFrame({ event: "ready" });
    expect(sb.hasCommand("go")).toBe(false);
    await fromFrame({ id: 1, method: "commands.register", params: { id: "go" } });
    expect(sb.hasCommand("go")).toBe(true);
  });

  it("kills an extension that does not answer the heartbeat, and its caller gets an error", async () => {
    const { sb, onDead, frame, fromFrame } = await boot();
    await fromFrame({ event: "ready" });
    const rejected = sb.run("evade").then(
      () => null,
      (e: Error) => e,
    );
    await fromFrame({ event: "unresponsive" });
    expect((await rejected)?.message).toMatch(/stopped responding/);
    expect(onDead).toHaveBeenCalledExactlyOnceWith("unresponsive");
    expect(sb.running).toBe(false);
    expect(frame!.isConnected).toBe(false);
  });

  it("fails the start when the worker is unresponsive before it is ready", async () => {
    const { started_, onDead, fromFrame } = await boot();
    await fromFrame({ event: "unresponsive" });
    expect((await started_)?.message).toMatch(/stopped responding/);
    expect(onDead).toHaveBeenCalledWith("unresponsive");
  });

  describe("floods", () => {
    const burst = async (fromFrame: (d: unknown) => Promise<void>, make: (i: number) => unknown, n = LIMITS.callsPerSecond + 5) => {
      for (let i = 0; i < n; i++) await fromFrame(make(i));
    };

    it("stops a flood of events", async () => {
      const { sb, onDead, fromFrame } = await boot();
      await fromFrame({ event: "ready" });
      await burst(fromFrame, () => ({ event: "error", message: "x" }));
      expect(onDead).toHaveBeenCalledExactlyOnceWith("rate-limit");
      expect(sb.running).toBe(false);
    });

    it("stops a flood of replies, also to commands nobody asked for", async () => {
      const { sb, onDead, fromFrame } = await boot();
      await fromFrame({ event: "ready" });
      await burst(fromFrame, (i) => ({ id: i + 1000, result: null }));
      expect(onDead).toHaveBeenCalledExactlyOnceWith("rate-limit");
      expect(sb.running).toBe(false);
    });

    it("stops a flood of junk, which still counts", async () => {
      const { sb, onDead, fromFrame } = await boot();
      await fromFrame({ event: "ready" });
      await burst(fromFrame, (i) => ({ nonsense: i }));
      expect(onDead).toHaveBeenCalledExactlyOnceWith("rate-limit");
      expect(sb.running).toBe(false);
    });

    it("stops a flood of calls", async () => {
      const { sb, onDead, fromFrame } = await boot(["editor.read"]);
      await fromFrame({ event: "ready" });
      sb.run("go").catch(() => {});
      await burst(fromFrame, (i) => ({ id: i + 1, method: "editor.getText", params: {} }));
      expect(onDead).toHaveBeenCalledExactlyOnceWith("rate-limit");
      expect(sb.running).toBe(false);
    });

    it("leaves a busy but legitimate extension alone", async () => {
      const { sb, onDead, fromFrame } = await boot(["editor.read"]);
      await fromFrame({ event: "ready" });
      void sb.run("go");
      for (let i = 0; i < 100; i++) await fromFrame({ id: i + 1, method: "editor.getText", params: {} });
      await vi.advanceTimersByTimeAsync(1100);
      for (let i = 0; i < 100; i++) await fromFrame({ id: i + 1, method: "editor.getText", params: {} });
      expect(onDead).not.toHaveBeenCalled();
      expect(sb.running).toBe(true);
    });
  });

  it("ignores malformed events and replies instead of acting on them", async () => {
    const { sb, onDead, fromFrame } = await boot();
    await fromFrame({ event: "ready" });
    const outcome = sb.run("go").then(
      () => null,
      (e: Error) => e,
    );
    for (const bad of [
      { event: "beat" },
      { event: "timeout" },
      { event: "timeout", id: "1" },
      { id: 1, result: { not: "null" } },
      { id: 1, error: { not: "text" } },
      { id: "1", result: null },
      [1, 2, 3],
    ]) await fromFrame(bad);
    expect(onDead).not.toHaveBeenCalled();
    expect(sb.running).toBe(true);
    await fromFrame({ id: 1, error: "e".repeat(5000) });
    expect((await outcome)?.message).toMatch(/^e{300}$/);
  });
});
