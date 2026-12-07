// The message protocol between the app and a sandboxed extension. Pure and tested: the host
// refuses anything that does not pass these checks.

export type Permission = "editor.read" | "editor.write" | "ui" | "ui.panel" | "clipboard.write" | "storage";
export const PERMISSIONS: Permission[] = ["editor.read", "editor.write", "ui", "ui.panel", "clipboard.write", "storage"];

export const LIMITS = {
  textBytes: 4 * 1024 * 1024,
  messageChars: 500,
  items: 200,
  itemChars: 100,
  keyChars: 100,
  valueChars: 64 * 1024,
  callsPerSecond: 200,
  /** At most this many `ui.message` toasts per command run. */
  messagesPerCommand: 10,
  commandTimeoutMs: 10_000,
  /** The sandbox iframe owns the command timeout; the app's own clock runs this much longer, as a backstop. */
  commandBackstopMs: 2_000,
  startTimeoutMs: 5_000,
  /** The iframe pings the worker this often; a worker that has not answered a ping after `unresponsiveMs` is terminated. */
  heartbeatMs: 2_000,
  unresponsiveMs: 5_000,
  /** Longest text of an `error` or `worker-failed` event the app keeps. */
  eventChars: 300,
  /** A panel's markup, in bytes, as the extension sends it (before it is cleaned). */
  panelHtmlBytes: 256 * 1024,
  /** The most characters the panel's document takes in one go, so the most the cleaned markup may have (it can be longer than what was sent: `&` becomes `&amp;`). Kept equal to MAX_HTML in panelDoc.ts by a test. */
  panelCleanChars: 262_144,
  /** What is left of a panel's markup after cleaning: elements, and how deep they nest. */
  panelElements: 5_000,
  panelDepth: 64,
  /** At most this many `panel.setContent` calls per second from one extension. */
  panelSetsPerSecond: 10,
  /** The shortest time between two actions of the user in a panel that are passed on to the extension; the rest are dropped. */
  panelActionGapMs: 300,
  /** Longest `value` of an action in a panel (a text field, a choice). */
  panelValueChars: 1_000,
  /** The app pings a panel's document this often; one that has not answered a ping after `panelUnresponsiveMs` is removed. */
  panelPingMs: 2_000,
  panelUnresponsiveMs: 5_000,
  /** How long a panel's document gets to start. */
  panelStartTimeoutMs: 5_000,
} as const;

/** The command the app runs to tell an extension about its panel (it opened, the user clicked). Not a name an extension can register. */
export const PANEL_COMMAND = "$panel";

/** Which permission a method needs; `null` means no permission is needed. Unknown methods are not listed. */
export const METHOD_PERMISSION: Record<string, Permission | null> = {
  "commands.register": null,
  "editor.getText": "editor.read",
  "editor.getSelection": "editor.read",
  "editor.getLanguage": "editor.read",
  "editor.getFileName": "editor.read",
  "editor.replaceSelection": "editor.write",
  "editor.replaceAll": "editor.write",
  "editor.insertText": "editor.write",
  "ui.message": "ui",
  "ui.prompt": "ui",
  "ui.pick": "ui",
  "clipboard.writeText": "clipboard.write",
  "panel.setContent": "ui.panel",
  "panel.listen": "ui.panel",
  "storage.get": "storage",
  "storage.set": "storage",
  "storage.remove": "storage",
};

export interface Request {
  id: number;
  method: string;
  params: Record<string, unknown>;
}

export type Checked = { ok: true; req: Request } | { ok: false; error: string };

const isObj = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);
const bytes = (s: string) => new TextEncoder().encode(s).length;

/** Validates the shape of an incoming message and the arguments of the method it names. */
export function checkRequest(data: unknown, granted: readonly Permission[]): Checked {
  if (!isObj(data) || typeof data.method !== "string" || !Number.isSafeInteger(data.id)) return { ok: false, error: "malformed message" };
  const id = data.id as number;
  const method = data.method;
  const params = isObj(data.params) ? data.params : {};
  if (!(method in METHOD_PERMISSION)) return { ok: false, error: `unknown method ${method.slice(0, 40)}` };
  const need = METHOD_PERMISSION[method];
  if (need && !granted.includes(need)) return { ok: false, error: `permission "${need}" is required for ${method}` };
  const str = (k: string, max: number, required = true): string | null => {
    const v = params[k];
    if (v === undefined && !required) return null;
    if (typeof v !== "string") throw new Error(`${k} must be a string`);
    if (v.length > max) throw new Error(`${k} is too long`);
    return v;
  };
  try {
    switch (method) {
      case "commands.register":
        if (!/^[A-Za-z][A-Za-z0-9_-]{0,39}$/.test(str("id", 40) ?? "")) throw new Error("invalid command id");
        break;
      case "editor.replaceSelection":
      case "editor.replaceAll":
      case "editor.insertText":
        if (bytes(str("text", LIMITS.textBytes)!) > LIMITS.textBytes) throw new Error("text is too large");
        break;
      case "ui.message":
        str("text", LIMITS.messageChars);
        if (params.kind !== undefined && !["info", "success", "warning", "error"].includes(params.kind as string)) throw new Error("invalid kind");
        break;
      case "ui.prompt":
        str("title", LIMITS.itemChars);
        str("placeholder", LIMITS.itemChars, false);
        str("value", LIMITS.valueChars, false);
        break;
      case "ui.pick": {
        str("title", LIMITS.itemChars);
        const items = params.items;
        if (!Array.isArray(items) || items.length === 0 || items.length > LIMITS.items) throw new Error("items must be a list of 1-200 strings");
        if (!items.every((i) => typeof i === "string" && i.length <= LIMITS.itemChars)) throw new Error("every item must be a short string");
        break;
      }
      case "clipboard.writeText":
        if (bytes(str("text", LIMITS.textBytes)!) > LIMITS.textBytes) throw new Error("text is too large");
        break;
      case "panel.setContent":
        if (bytes(str("html", LIMITS.panelHtmlBytes)!) > LIMITS.panelHtmlBytes) throw new Error("html is too large");
        break;
      case "storage.get":
      case "storage.remove":
        str("key", LIMITS.keyChars);
        break;
      case "storage.set":
        str("key", LIMITS.keyChars);
        str("value", LIMITS.valueChars);
        break;
    }
  } catch (e) {
    return { ok: false, error: (e as Error).message };
  }
  return { ok: true, req: { id, method, params } };
}

/** What the sandbox iframe reports about itself, after `checkEvent`. */
export type SandboxEvent =
  | { event: "ready" }
  | { event: "error" | "worker-failed"; message: string }
  | { event: "timeout"; id: number }
  | { event: "unresponsive" };

/** Validates a message with an `event` field; anything else, or anything malformed, is `null` and gets dropped. */
export function checkEvent(data: Record<string, unknown>): SandboxEvent | null {
  switch (data.event) {
    case "ready":
    case "unresponsive":
      return { event: data.event };
    case "error":
    case "worker-failed":
      return { event: data.event, message: typeof data.message === "string" ? data.message.slice(0, LIMITS.eventChars) : "" };
    case "timeout":
      return Number.isSafeInteger(data.id) ? { event: "timeout", id: data.id as number } : null;
    default:
      return null;
  }
}

/** What the document of a panel reports (see panelDoc.ts), after `checkPanelMessage`. */
export type PanelMessage =
  | { event: "ready" }
  | { event: "pong"; nonce: string }
  | { event: "escape" }
  | { event: "rendered"; elements: number; text: string }
  | { event: "violation"; directive: string }
  | { event: "action"; type: "click" | "input" | "change"; action: string; value: string };

const ACTION_RE = /^[A-Za-z][A-Za-z0-9_-]{0,39}$/;

/** Validates a message from a panel's document; anything else, or anything malformed, is `null` and gets dropped. */
export function checkPanelMessage(data: unknown): PanelMessage | null {
  if (!isObj(data)) return null;
  switch (data.event) {
    case "ready":
    case "escape":
      return { event: data.event };
    case "pong":
      return typeof data.nonce === "string" && data.nonce.length <= 64 ? { event: "pong", nonce: data.nonce } : null;
    case "rendered":
      return Number.isSafeInteger(data.elements) && typeof data.text === "string" ? { event: "rendered", elements: data.elements as number, text: data.text.slice(0, 300) } : null;
    case "violation":
      return typeof data.directive === "string" ? { event: "violation", directive: data.directive.slice(0, 40) } : null;
    case "action": {
      const { type, action, value } = data;
      if (type !== "click" && type !== "input" && type !== "change") return null;
      if (typeof action !== "string" || !ACTION_RE.test(action)) return null;
      if (typeof value !== "string" || value.length > LIMITS.panelValueChars) return null;
      return { event: "action", type, action, value };
    }
    default:
      return null;
  }
}

/** Validates the answer to a command run: `{ id, result: null }` or `{ id, error }`. Nothing else is a reply. */
export function checkReply(data: Record<string, unknown>): { id: number; error?: string } | null {
  if (!Number.isSafeInteger(data.id) || "method" in data) return null;
  if (typeof data.error === "string") return { id: data.id as number, error: data.error.slice(0, LIMITS.eventChars) };
  if ("error" in data && data.error !== undefined) return null;
  return data.result === null ? { id: data.id as number } : null;
}

/** Sliding-window limiter: at most `max` calls in any `windowMs`. */
export class RateLimiter {
  private times: number[] = [];
  constructor(private max: number = LIMITS.callsPerSecond, private windowMs: number = 1000) {}
  allow(now = Date.now()): boolean {
    while (this.times.length && now - this.times[0] >= this.windowMs) this.times.shift();
    if (this.times.length >= this.max) return false;
    this.times.push(now);
    return true;
  }
}

/** Escapes script text for embedding in an inline <script> element of an HTML document. */
export function escapeInlineScript(code: string): string {
  return code.replace(/<\/(script)/gi, "<\\/$1").replace(/<!--/g, "<\\!--");
}

/**
 * The policy of every sandbox document, as the `nnext` scheme header (src-tauri/src/sandbox.rs, kept equal by a test)
 * and as a meta tag in the document itself. Nothing is opened except inline script and blob workers: no connect-src,
 * frame-src or img-src, so the sandbox cannot load or send anything. A blob worker inherits this policy.
 */
export const SANDBOX_CSP = "default-src 'none'; script-src 'unsafe-inline'; worker-src blob:";

/** A JSON string that is safe inside an inline <script>: `<` never appears literally, so no tag or comment can start. */
const jsonForScript = (v: unknown): string => JSON.stringify(v).replace(/</g, "\\u003c");

/**
 * The document of an extension's sandbox: the policy, then our iframe bootstrap. The extension's script is not run in
 * the document at all; it travels as a string (`workerSource`: worker bootstrap + extension script) and the iframe
 * bootstrap starts it in a blob worker.
 */
export interface SandboxTimes {
  commandTimeoutMs?: number;
  heartbeatMs?: number;
  unresponsiveMs?: number;
}

export function buildSrcdoc(iframeBootstrap: string, workerSource: string, times: SandboxTimes = {}): string {
  const ms = (v: number | undefined, d: number) => Math.max(1, Math.trunc(v ?? d));
  const config =
    `var NN_WORKER_SOURCE=${jsonForScript(workerSource)};` +
    `var NN_COMMAND_TIMEOUT_MS=${ms(times.commandTimeoutMs, LIMITS.commandTimeoutMs)};` +
    `var NN_PING_MS=${ms(times.heartbeatMs, LIMITS.heartbeatMs)};` +
    `var NN_UNRESPONSIVE_MS=${ms(times.unresponsiveMs, LIMITS.unresponsiveMs)};`;
  return [
    "<!doctype html><html><head><meta charset=\"utf-8\">",
    `<meta http-equiv="Content-Security-Policy" content="${SANDBOX_CSP}">`,
    `</head><body><script>${config}</script>`,
    `<script>${escapeInlineScript(iframeBootstrap)}</script></body></html>`,
  ].join("");
}
