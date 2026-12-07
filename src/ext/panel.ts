import { convertFileSrc } from "@tauri-apps/api/core";
import { api } from "../lib/api";
import { h } from "../lib/dom";
import { panelDocument } from "./panelDoc";
import { cleanPanelHtml } from "./panelSanitize";
import { checkPanelMessage, LIMITS, RateLimiter, type PanelMessage } from "./protocol";

export interface PanelEvents {
  /** The user clicked or typed in a control marked `data-action`. */
  onAction(a: { type: "click" | "input" | "change"; action: string; value: string }): void;
  /** Escape was pressed inside the panel: focus goes back to the editor. */
  onEscape(): void;
  /** The panel's frame was removed because it misbehaved or never started (`reason`); not called by `destroy()`. */
  onDead(reason: string): void;
}

/**
 * Decides which actions of the user in a panel are passed on to the extension. An action starts a run of the extension's
 * panel handler, which has the same rights and clocks as a command the user started, so it is only started when the
 * extension is not busy (a command, an earlier action) and not sooner than `LIMITS.panelActionGapMs` after the last one.
 * The rest are dropped, not queued: a panel that clicks for itself (it cannot: only real input counts) or a key held down
 * cannot stack runs.
 */
export class ActionGate {
  private last = -Infinity;
  admit(now: number, busy: boolean): boolean {
    if (busy || now - this.last < LIMITS.panelActionGapMs) return false;
    this.last = now;
    return true;
  }
}

export interface PanelEnv {
  theme: "light" | "dark" | "system";
  lang: string;
  dir: "ltr" | "rtl";
}

/**
 * The frame of one open extension panel: an iframe with an opaque origin (`sandbox="allow-scripts"` and nothing else:
 * no same-origin, forms, popups, top navigation, modals or downloads) that shows a document of ours, served by the app
 * from its own scheme with the panel policy (see panelDoc.ts). No script of the extension runs in it. This class cleans
 * the markup the extension sends, passes it on, validates every message that comes back, and removes the frame when it
 * floods the app with messages or stops answering its heartbeat.
 */
export class PanelFrame {
  private frame: HTMLIFrameElement | null = null;
  private docId: string | null = null;
  private limiter = new RateLimiter();
  private dead = false;
  private ping: ReturnType<typeof setInterval> | null = null;
  private waiting = new Map<string, ReturnType<typeof setTimeout>>();
  private readyHook: (() => void) | null = null;
  private onMessage = (ev: MessageEvent) => this.receive(ev);
  /** What the document reported, for the self-test in the real app and for the tests. */
  readonly stats = { ready: 0, rendered: 0, elements: 0, text: "", violations: {} as Record<string, number> };
  private pings = new Map<string, () => void>();

  constructor(
    /** Used for the frame's accessible name. */
    private title: string,
    private events: PanelEvents,
    /** The document to stage; only the self-test gives another one (the real document with markup of its own in it). */
    private document: string = panelDocument(),
  ) {}

  get running(): boolean {
    return this.frame !== null;
  }

  /** Stages the document, puts the iframe in `parent` and waits until the document says it is ready. */
  async mount(parent: HTMLElement, env: PanelEnv): Promise<void> {
    window.addEventListener("message", this.onMessage);
    const ready = new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("The panel did not start in time.")), LIMITS.panelStartTimeoutMs);
      this.readyHook = () => {
        clearTimeout(timer);
        resolve();
      };
    });
    ready.catch(() => {});
    try {
      const id = await api.sandboxStage(this.document, "panel");
      if (this.dead) return void api.sandboxRelease(id).catch(() => {});
      this.docId = id;
      // sandbox: only allow-scripts (for our own bootstrap). aria-hidden is not set: the panel is content for the user.
      this.frame = h("iframe", { sandbox: "allow-scripts", src: convertFileSrc(id, "nnext"), title: this.title, class: "ext-panel-frame", allow: "", referrerPolicy: "no-referrer", style: "width:100%;height:100%;border:0;display:block" });
      parent.append(this.frame);
      await ready;
      this.sendEnv(env);
      this.ping = setInterval(() => this.beat(), LIMITS.panelPingMs);
    } catch (e) {
      this.destroy();
      throw e;
    }
  }

  /** Asks the document to answer a ping now; `false` when it does not within `ms` (for the self-test: a frame that was navigated away does not). */
  probe(ms = 2_000): Promise<boolean> {
    if (!this.frame) return Promise.resolve(false);
    const nonce = [...crypto.getRandomValues(new Uint8Array(8))].map((b) => b.toString(16).padStart(2, "0")).join("");
    return new Promise((resolve) => {
      const done = (answered: boolean) => {
        clearTimeout(timer);
        this.pings.delete(nonce);
        resolve(answered);
      };
      const timer = setTimeout(() => done(false), ms);
      this.pings.set(nonce, () => done(true));
      this.post({ type: "ping", nonce });
    });
  }

  focus(): void {
    this.frame?.focus();
  }

  sendEnv(env: PanelEnv): void {
    this.post({ type: "env", ...env });
  }

  /** Cleans the markup and sends it. Throws an `Error` the extension can read when the markup is too big. */
  setContent(html: string): void {
    if (!this.frame) throw new Error("The panel is not open.");
    this.post({ type: "set", html: cleanPanelHtml(html).html });
  }

  /** Sends markup as it is, without cleaning it. Only for the self-test and the tests, which show that the policy of the document holds even when the markup is hostile and unclean. */
  setContentUnchecked(html: string): void {
    this.post({ type: "set", html });
  }

  /** Removes the frame and everything attached to it. Safe to call twice. */
  destroy(): void {
    this.dead = true;
    window.removeEventListener("message", this.onMessage);
    if (this.ping) clearInterval(this.ping);
    this.ping = null;
    for (const t of this.waiting.values()) clearTimeout(t);
    this.waiting.clear();
    this.frame?.remove();
    this.frame = null;
    if (this.docId) void api.sandboxRelease(this.docId).catch(() => {});
    this.docId = null;
  }

  private post(m: Record<string, unknown>): void {
    this.frame?.contentWindow?.postMessage(m, "*");
  }

  private die(reason: string): void {
    if (this.dead) return;
    this.destroy();
    this.events.onDead(reason);
  }

  /** Pings the document with a fresh nonce; one that is still unanswered after the limit gets the frame removed. */
  private beat(): void {
    if (!this.frame) return;
    const nonce = [...crypto.getRandomValues(new Uint8Array(16))].map((b) => b.toString(16).padStart(2, "0")).join("");
    // One more short look after the deadline, so that an answer that is already queued is read before the frame is given up on.
    const timer = setTimeout(() => {
      setTimeout(() => {
        if (this.waiting.has(nonce)) this.die("unresponsive");
      }, 250);
    }, LIMITS.panelUnresponsiveMs);
    this.waiting.set(nonce, timer);
    this.post({ type: "ping", nonce });
  }

  private receive(ev: MessageEvent): void {
    // Only the panel's own document: a message from a nested window (there is none) or from anything else is ignored.
    if (!this.frame || ev.source !== this.frame.contentWindow) return;
    // Every message counts, whatever it is.
    if (!this.limiter.allow()) return this.die("rate-limit");
    const m = checkPanelMessage(ev.data);
    if (m) this.handle(m);
  }

  private handle(m: PanelMessage): void {
    switch (m.event) {
      case "ready":
        this.stats.ready++;
        return void this.readyHook?.();
      case "pong": {
        this.pings.get(m.nonce)?.();
        const t = this.waiting.get(m.nonce);
        if (t !== undefined) {
          clearTimeout(t);
          this.waiting.delete(m.nonce);
        }
        return;
      }
      case "rendered":
        this.stats.rendered++;
        this.stats.elements = m.elements;
        this.stats.text = m.text;
        return;
      case "violation":
        this.stats.violations[m.directive] = (this.stats.violations[m.directive] ?? 0) + 1;
        return;
      case "escape":
        return this.events.onEscape();
      case "action":
        return this.events.onAction({ type: m.type, action: m.action, value: m.value });
    }
  }
}
