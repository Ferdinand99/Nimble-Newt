import { convertFileSrc } from "@tauri-apps/api/core";
import { api } from "../lib/api";
import { h } from "../lib/dom";
import { sandboxDocument } from "./document";
import { checkEvent, checkReply, checkRequest, LIMITS, PANEL_COMMAND, RateLimiter, type Permission } from "./protocol";
import { TimerGroup } from "./timers";

/** Method prefixes that need a running command: they read or change what the user sees and works on. `panel.setContent`
 * changes what the user sees too; `panel.listen` only names the handler for the panel's events, which an extension does
 * at start-up, so it is not in the list. */
const ACTS_FOR_THE_USER = ["ui.", "editor.", "clipboard.", "panel.setContent"];
/** Calls that change the document or the clipboard. Refused while a dialog of the extension is open: the command clocks
 * stand still then, and a command that awaits its own dialog sends nothing else meanwhile. */
const WRITES = ["editor.replaceSelection", "editor.insertText", "editor.replaceAll", "clipboard.writeText"];

export type ApiHandler = (method: string, params: Record<string, unknown>) => Promise<unknown>;

/**
 * One running extension: a hidden sandboxed iframe plus the plumbing to talk to it. The extension's script runs in a
 * Web Worker that the iframe starts (see bootstrap.ts). The iframe also owns the command timeout and terminates the
 * worker when it is exceeded. This class validates every message and keeps its own, longer clock as a backstop.
 */
export class Sandbox {
  private frame: HTMLIFrameElement | null = null;
  private pending = new Map<number, { resolve: (v: unknown) => void; reject: (e: Error) => void; cancel: () => void }>();
  private timers = new TimerGroup();
  private docId: string | null = null;
  private nextId = 1;
  private limiter = new RateLimiter();
  private registered = new Set<string>();
  /** A `ui.prompt` or `ui.pick` of this extension is on screen. */
  private dialogOpen = false;
  /** `ui.message` calls since the last command run started. */
  private messages = 0;
  private ready: Promise<void> | null = null;
  private failStart: ((e: Error, reason: string) => void) | null = null;
  private onMessage = (ev: MessageEvent) => void this.receive(ev);
  lastError: string | null = null;

  constructor(
    readonly extId: string,
    private code: string,
    private granted: readonly Permission[],
    private handle: ApiHandler,
    private onDead: (reason: string) => void,
  ) {}

  get running(): boolean {
    return this.frame !== null;
  }
  hasCommand(local: string): boolean {
    return this.registered.has(local);
  }
  /** A command (or an event of a panel) is being run: the extension may act for the user. */
  get busy(): boolean {
    return this.pending.size > 0;
  }

  /** Creates the iframe and waits until the worker bootstrap reports ready. */
  start(): Promise<void> {
    if (this.ready) return this.ready;
    this.ready = new Promise<void>((resolve, reject) => {
      const cancel = this.timers.add(LIMITS.startTimeoutMs, () => this.failStart?.(new Error("The extension did not start in time."), "start-timeout"));
      this.failStart = (e, reason) => {
        cancel();
        this.failStart = null;
        reject(e);
        this.kill(reason);
      };
      this.readyHook = () => {
        cancel();
        this.failStart = null;
        resolve();
      };
      window.addEventListener("message", this.onMessage);
      // The document is served by the app from its own URI scheme with its own CSP (no network, only inline
      // script and blob workers); a frame with an inline document would inherit the app's stricter CSP and its
      // scripts would never run. sandbox without allow-same-origin: opaque origin, no access to the app. The
      // extension's script does not run in the document but in a worker the document starts.
      api
        .sandboxStage(sandboxDocument(this.code))
        .then((id) => {
          if (!this.ready) return void api.sandboxRelease(id).catch(() => {});
          this.docId = id;
          this.frame = h("iframe", { sandbox: "allow-scripts", src: convertFileSrc(id, "nnext"), "aria-hidden": "true", tabIndex: -1, title: `extension ${this.extId}`, style: "display:none" });
          document.body.append(this.frame);
        })
        .catch((e) => this.failStart?.(e instanceof Error ? e : new Error(String(e)), "start-failed"));
    });
    return this.ready;
  }
  private readyHook: (() => void) | null = null;

  private async receive(ev: MessageEvent): Promise<void> {
    if (!this.frame || ev.source !== this.frame.contentWindow) return;
    const data = ev.data as Record<string, unknown> | null;
    if (!data || typeof data !== "object" || Array.isArray(data)) return;
    // Every message counts, whatever it is: a flood of events or replies is stopped like a flood of calls.
    if (!this.limiter.allow()) {
      this.kill("rate-limit");
      return;
    }
    if (typeof data.event === "string") return this.onEvent(data);
    // A reply to something we asked (a command run).
    if (!("method" in data)) {
      const r = checkReply(data);
      const p = r && this.pending.get(r.id);
      if (!r || !p) return;
      this.pending.delete(r.id);
      p.cancel();
      if (r.error !== undefined) p.reject(new Error(r.error));
      else p.resolve(null);
      return;
    }
    // A call from the extension.
    const id = data.id as number;
    const checked = checkRequest(data, this.granted);
    if (!checked.ok) return this.reply(id, undefined, checked.error);
    const method = checked.req.method;
    // Everything that touches the editor, the clipboard or the screen belongs to a command the user started. A timer
    // or a stray promise of the extension must not act on its own while no command of this extension is running.
    // (Storage and `commands.register` are not gated: they change nothing the user sees, and storage has its own limits.)
    if (ACTS_FOR_THE_USER.some((p) => method.startsWith(p)) && this.pending.size === 0) {
      return this.reply(id, undefined, `${method.split(".")[0]} calls are only allowed while a command of this extension is running`);
    }
    // While a command runs, a timer of the extension could still stack dialogs or flood toasts: one dialog at a time,
    // and a few toasts per command run.
    if (this.dialogOpen && WRITES.includes(method)) {
      return this.reply(id, undefined, "the document and the clipboard cannot be changed while a dialog of this extension is open");
    }
    const isDialog = method === "ui.prompt" || method === "ui.pick";
    if (isDialog && this.dialogOpen) return this.reply(id, undefined, "another dialog of this extension is already open");
    if (method === "ui.message" && ++this.messages > LIMITS.messagesPerCommand) {
      return this.reply(id, undefined, `at most ${LIMITS.messagesPerCommand} messages per command`);
    }
    if (isDialog) this.dialogOpen = true;
    try {
      if (checked.req.method === "commands.register") {
        this.registered.add(String(checked.req.params.id));
        return this.reply(id, null);
      }
      // The extension has a handler for its panel's events (see PANEL_COMMAND): the app can start it from now on.
      if (checked.req.method === "panel.listen") {
        this.registered.add(PANEL_COMMAND);
        return this.reply(id, null);
      }
      this.reply(id, await this.handle(checked.req.method, checked.req.params));
    } catch (e) {
      this.reply(id, undefined, e instanceof Error ? e.message : String(e));
    } finally {
      if (isDialog) this.dialogOpen = false;
    }
  }

  /** What the iframe reports about itself (see bootstrap.ts). The worker cannot send these: the iframe drops them. */
  private onEvent(data: Record<string, unknown>): void {
    const e = checkEvent(data);
    if (!e) return;
    switch (e.event) {
      case "ready":
        return void this.readyHook?.();
      case "error":
        this.lastError = e.message;
        return;
      // The worker could not be created, or the extension's script does not parse.
      case "worker-failed":
        this.lastError = e.message;
        this.failStart?.(new Error(e.message || "The extension script could not be loaded."), "start-failed");
        return;
      // The iframe's command clock ran out and it terminated the worker.
      case "timeout":
        if (this.pending.has(e.id)) this.expire(e.id);
        return;
      // The worker did not answer the heartbeat (a loop that never ends outside a command) and was terminated.
      case "unresponsive":
        this.lastError = "The extension stopped responding.";
        this.failStart?.(new Error(this.lastError), "unresponsive");
        this.stopPending("The extension stopped responding and was stopped.");
        this.kill("unresponsive");
        return;
    }
  }

  private stopPending(message: string): void {
    for (const p of this.pending.values()) {
      p.cancel();
      p.reject(new Error(message));
    }
    this.pending.clear();
  }

  private reply(id: number, result?: unknown, error?: string): void {
    this.frame?.contentWindow?.postMessage(error ? { id, error } : { id, result: result ?? null }, "*");
  }

  /** A command ran out of time: the extension is stopped and its caller gets an error. */
  private expire(id: number): void {
    const p = this.pending.get(id);
    this.pending.delete(id);
    p?.cancel();
    p?.reject(new Error("The command took too long and the extension was stopped."));
    this.kill("command-timeout");
  }

  /**
   * Runs a registered command. The iframe times it (see bootstrap.ts) and terminates the worker when the time is up;
   * this class keeps a longer clock of its own in case the iframe never reports. Either way the sandbox is killed
   * and the extension is disabled.
   */
  run(command: string, context: Record<string, unknown> = {}): Promise<void> {
    const w = this.frame?.contentWindow;
    if (!w) return Promise.reject(new Error("The extension is not running."));
    return new Promise<void>((resolve, reject) => {
      const id = this.nextId++;
      this.messages = 0;
      // Both clocks stop while a dialog opened by the extension is on screen (see `hold`).
      const cancel = this.timers.add(LIMITS.commandTimeoutMs + LIMITS.commandBackstopMs, () => this.expire(id));
      this.pending.set(id, { resolve: () => resolve(), reject, cancel });
      w.postMessage({ id, method: "command.run", params: { command, context } }, "*");
    });
  }

  /** Pauses the command timeout, in the iframe and here, until the returned function is called (for dialogs waiting on the user). */
  hold(): () => void {
    const release = this.timers.hold();
    this.control("hold");
    let done = false;
    return () => {
      if (done) return;
      done = true;
      release();
      this.control("release");
    };
  }

  private control(control: "hold" | "release"): void {
    this.frame?.contentWindow?.postMessage({ control }, "*");
  }

  kill(reason = "stopped"): void {
    if (!this.frame && !this.ready) return;
    window.removeEventListener("message", this.onMessage);
    this.frame?.remove();
    this.frame = null;
    this.ready = null;
    this.failStart = null;
    this.timers.clear();
    if (this.docId) void api.sandboxRelease(this.docId).catch(() => {});
    this.docId = null;
    for (const p of this.pending.values()) {
      p.cancel();
      p.reject(new Error("The extension stopped."));
    }
    this.pending.clear();
    this.registered.clear();
    this.dialogOpen = false;
    if (reason !== "stopped") this.onDead(reason);
  }
}
