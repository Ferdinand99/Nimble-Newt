// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { LIMITS } from "./protocol";

const stage = vi.hoisted(() => vi.fn<(html: string, kind?: string) => Promise<string>>());
const release = vi.hoisted(() => vi.fn<(id: string) => Promise<void>>());
vi.mock("@tauri-apps/api/core", () => ({ convertFileSrc: (id: string, scheme: string) => `${scheme}://localhost/${id}` }));
vi.mock("../lib/api", () => ({ api: { sandboxStage: stage, sandboxRelease: release } }));

import { ActionGate, PanelFrame } from "./panel";
import { PANEL_CSP } from "./panelDoc";

const env = { theme: "system", lang: "en", dir: "ltr" } as const;

async function boot() {
  const events = { onAction: vi.fn(), onEscape: vi.fn(), onDead: vi.fn() };
  const frame = new PanelFrame("Ext: Panel", events);
  const parent = document.body.appendChild(document.createElement("div"));
  const mounted = frame.mount(parent, env).then(
    () => null,
    (e: Error) => e,
  );
  await vi.advanceTimersByTimeAsync(0);
  const el = document.querySelector("iframe") as HTMLIFrameElement | null;
  const win = el?.contentWindow ?? null;
  const posted = win ? vi.spyOn(win, "postMessage").mockImplementation(() => {}) : null;
  const fromFrame = async (data: unknown, source: unknown = win) => {
    window.dispatchEvent(new MessageEvent("message", { data, source: source as MessageEventSource }));
    await vi.advanceTimersByTimeAsync(0);
  };
  return { frame, events, el, posted, fromFrame, mounted };
}

describe("PanelFrame", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    stage.mockReset().mockResolvedValue("doc1");
    release.mockReset().mockResolvedValue();
  });
  afterEach(() => {
    document.body.innerHTML = "";
    vi.useRealTimers();
  });

  it("stages a panel document and shows it in an iframe that is sandboxed with allow-scripts and nothing else", async () => {
    const { el, fromFrame, mounted, posted } = await boot();
    expect(stage).toHaveBeenCalledOnce();
    const [html, kind] = stage.mock.calls[0];
    expect(kind).toBe("panel");
    expect(html).toContain(PANEL_CSP);
    expect(html).not.toContain("worker-src blob:");
    expect(el!.getAttribute("sandbox")).toBe("allow-scripts");
    expect(el!.getAttribute("src")).toBe("nnext://localhost/doc1");
    expect(el!.getAttribute("title")).toBe("Ext: Panel");
    expect(el!.hasAttribute("srcdoc")).toBe(false);
    expect(el!.getAttribute("aria-hidden")).toBeNull();
    await fromFrame({ event: "ready" });
    await expect(mounted).resolves.toBeNull();
    expect(posted).toHaveBeenCalledWith({ type: "env", ...env }, "*");
  });

  it("fails to mount, and cleans up, when the document never says it is ready", async () => {
    const { mounted, events } = await boot();
    await vi.advanceTimersByTimeAsync(LIMITS.panelStartTimeoutMs);
    expect((await mounted)?.message).toMatch(/did not start/);
    expect(document.querySelector("iframe")).toBeNull();
    expect(release).toHaveBeenCalledWith("doc1");
    expect(events.onDead).not.toHaveBeenCalled(); // the caller gets the error from mount
  });

  it("only listens to its own iframe", async () => {
    const { frame, events, fromFrame, mounted } = await boot();
    await fromFrame({ event: "ready" }, window);
    await fromFrame({ event: "ready" }, null);
    await vi.advanceTimersByTimeAsync(LIMITS.panelStartTimeoutMs);
    expect((await mounted)?.message).toMatch(/did not start/);
    expect(frame.running).toBe(false);
    expect(events.onAction).not.toHaveBeenCalled();
  });

  async function ready() {
    const b = await boot();
    await b.fromFrame({ event: "ready" });
    await b.mounted;
    return b;
  }

  it("cleans the markup before it sends it, and refuses what is too big with a readable error", async () => {
    const { frame, posted } = await ready();
    frame.setContent('<p onclick="x()">hi</p><script>x()</script><img src="https://e.example/a">');
    expect(posted).toHaveBeenLastCalledWith({ type: "set", html: "<p>hi</p>" }, "*");
    expect(() => frame.setContent("<i></i>".repeat(LIMITS.panelElements + 1))).toThrow(/too many elements/);
  });

  it("passes on well-formed actions and Escape, and drops malformed ones", async () => {
    const { events, fromFrame } = await ready();
    await fromFrame({ event: "action", type: "click", action: "refresh", value: "" });
    expect(events.onAction).toHaveBeenCalledExactlyOnceWith({ type: "click", action: "refresh", value: "" });
    await fromFrame({ event: "action", type: "click", action: "bad action", value: "" });
    await fromFrame({ event: "action", type: "click", action: "ok", value: "x".repeat(LIMITS.panelValueChars + 1) });
    await fromFrame({ id: 1, method: "editor.getText", params: {} }); // a panel is not an extension: it has no API
    await fromFrame({ event: "timeout", id: 1 });
    expect(events.onAction).toHaveBeenCalledTimes(1);
    await fromFrame({ event: "escape" });
    expect(events.onEscape).toHaveBeenCalledOnce();
  });

  it("counts what the document reports", async () => {
    const { frame, fromFrame } = await ready();
    await fromFrame({ event: "rendered", elements: 4, text: "Words 4" });
    await fromFrame({ event: "violation", directive: "img-src" });
    await fromFrame({ event: "violation", directive: "img-src" });
    expect(frame.stats).toEqual({ ready: 1, rendered: 1, elements: 4, text: "Words 4", violations: { "img-src": 2 } });
  });

  it("removes the frame and says so when it floods the app with messages", async () => {
    const { frame, events, el, fromFrame } = await ready();
    for (let i = 0; i < LIMITS.callsPerSecond + 5; i++) await fromFrame({ event: "violation", directive: "x" });
    expect(events.onDead).toHaveBeenCalledExactlyOnceWith("rate-limit");
    expect(frame.running).toBe(false);
    expect(el!.isConnected).toBe(false);
    expect(release).toHaveBeenCalledWith("doc1");
  });

  it("pings the document, and removes a frame that stops answering", async () => {
    const { events, posted, fromFrame, frame } = await ready();
    await vi.advanceTimersByTimeAsync(LIMITS.panelPingMs);
    const ping = posted!.mock.calls.map((c) => c[0] as { type: string; nonce?: string }).find((m) => m.type === "ping")!;
    expect(ping.nonce).toMatch(/^[0-9a-f]{32}$/);
    await fromFrame({ event: "pong", nonce: ping.nonce });
    await vi.advanceTimersByTimeAsync(LIMITS.panelUnresponsiveMs + LIMITS.panelPingMs + 1000);
    // The first ping was answered; the ones after it (every 2 s) were not.
    expect(events.onDead).toHaveBeenCalledExactlyOnceWith("unresponsive");
    expect(frame.running).toBe(false);
  });

  it("keeps a frame that answers every ping", async () => {
    const { events, posted, fromFrame, frame } = await ready();
    for (let i = 0; i < 20; i++) {
      await vi.advanceTimersByTimeAsync(LIMITS.panelPingMs);
      const m = posted!.mock.calls.map((c) => c[0] as { type: string; nonce?: string }).filter((x) => x.type === "ping").at(-1)!;
      await fromFrame({ event: "pong", nonce: m.nonce });
    }
    expect(events.onDead).not.toHaveBeenCalled();
    expect(frame.running).toBe(true);
  });

  it("destroy() stops listening, releases the document and is safe to repeat", async () => {
    const { frame, events, fromFrame } = await ready();
    frame.destroy();
    frame.destroy();
    expect(document.querySelector("iframe")).toBeNull();
    expect(release).toHaveBeenCalledOnce();
    await fromFrame({ event: "escape" });
    expect(events.onEscape).not.toHaveBeenCalled();
    expect(() => frame.setContent("<p>x</p>")).toThrow(/not open/);
  });
});

describe("ActionGate", () => {
  it("lets an action through only when the extension is idle and the last one is long enough ago", () => {
    const g = new ActionGate();
    expect(g.admit(1000, false)).toBe(true);
    expect(g.admit(1000 + LIMITS.panelActionGapMs - 1, false)).toBe(false);
    expect(g.admit(1000 + LIMITS.panelActionGapMs, true)).toBe(false); // busy: dropped, not queued
    expect(g.admit(1000 + LIMITS.panelActionGapMs, false)).toBe(true);
  });
});
