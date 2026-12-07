// A stand-in for the app around a real panel document, for the end-to-end check of panels (see panel.spec.ts).
//
// What is real: the panel document (`panelDocument`, the same output the app stages), the CSP header (read from
// src-tauri/src/sandbox.rs), the iframe attributes (`sandbox="allow-scripts"`, opaque origin), the validation of every
// message (`checkPanelMessage`) and the cleaning step (`cleanPanelHtml`, bundled for the page). What is stood in: the app
// window, a small page that sends what the host sends and records what comes back. It carries a policy with the same
// `frame-src` rule the app has (frames only from the scheme that serves staged documents), unless a test leaves it out.
//
// Everything listens on 127.0.0.1 only. The sink of harness.ts records anything that reaches it.

import { readFileSync } from "node:fs";
import http from "node:http";
import type { AddressInfo } from "node:net";
import { fileURLToPath } from "node:url";
import { build } from "vite";
import type { Page } from "@playwright/test";
import { panelDocument } from "../src/ext/panelDoc";

/** The header the real scheme handler sends for a panel: the `PANEL_CSP` constant of src-tauri/src/sandbox.rs. */
export const HEADER_PANEL_CSP = /pub const PANEL_CSP: &str = "([^"]*)";/.exec(readFileSync(fileURLToPath(new URL("../src-tauri/src/sandbox.rs", import.meta.url)), "utf8"))?.[1] ?? "";

/** `cleanPanelHtml` (and DOMPurify) as one script that defines `nnSanitize`, for the host page. */
async function bundleSanitizer(): Promise<string> {
  const entry = fileURLToPath(new URL("../src/ext/panelSanitize.ts", import.meta.url));
  const out = await build({
    configFile: false,
    logLevel: "error",
    build: { write: false, minify: false, lib: { entry, formats: ["iife"], name: "nnSanitize", fileName: () => "sanitize.js" } },
  });
  const chunks = (Array.isArray(out) ? out : [out]).flatMap((o) => ("output" in o ? o.output : []));
  const code = chunks.find((c) => c.type === "chunk")?.code;
  if (!code) throw new Error("could not bundle the cleaning step for the host page");
  return code;
}

const HOST_PAGE = `<!doctype html><html><head><meta charset="utf-8"><title>host</title><script src="/sanitize.js"></script></head><body><script>
window.__msgs = [];
window.__other = [];
var params = new URL(location.href).searchParams;
var f = document.createElement("iframe");
f.setAttribute("sandbox", "allow-scripts");
f.setAttribute("title", "panel");
f.style.cssText = "width:360px;height:420px;border:0";
f.src = params.get("sb");
window.addEventListener("message", function (e) {
  if (e.source === f.contentWindow) window.__msgs.push(e.data);
  else window.__other.push({ data: e.data, fromHostWindow: e.source === window });
});
window.nnSend = function (m) { f.contentWindow.postMessage(m, "*"); };
// What the app does for panel.setContent: clean the markup (or not, for the checks that leave that step out), then send it.
window.nnSet = function (html, clean) {
  var out = clean ? nnSanitize.cleanPanelHtml(html).html : html;
  f.contentWindow.postMessage({ type: "set", html: out }, "*");
  return out;
};
document.body.append(f);
</script></body></html>`;

/**
 * The `frame-src` rule of the app (src-tauri/tauri.conf.json), which stops a navigation of a panel's frame, with the sources
 * that name the scheme of the staged documents mapped to the doc server of the test. Anything else in the app's rule is a
 * source this harness does not know how to stand in for, and fails the run: loosen the app's rule and the panel checks say so.
 */
function appFrameRule(docPort: number): string {
  const conf = JSON.parse(readFileSync(fileURLToPath(new URL("../src-tauri/tauri.conf.json", import.meta.url)), "utf8")) as { app: { security: { csp: string } } };
  const rule = conf.app.security.csp.split(";").map((d) => d.trim().split(" ")).find((d) => d[0] === "frame-src");
  if (!rule) throw new Error("the app's policy has no frame-src rule, so nothing stops a panel's frame from navigating");
  for (const source of rule.slice(1)) {
    if (!["nnext:", "http://nnext.localhost", "https://nnext.localhost"].includes(source)) throw new Error(`the app's frame-src allows ${source}, which the panel checks do not stand in for`);
  }
  return `http://127.0.0.1:${docPort}`;
}

export interface PanelServers {
  hostPort: number;
  docPort: number;
  /** Stages a panel document; the `csp` header it is served with defaults to the real one. */
  stage(html: string, csp?: string): string;
  close(): Promise<void>;
}

export async function startPanelServers(): Promise<PanelServers> {
  const sanitizer = await bundleSanitizer();
  const docs = new Map<string, { html: string; csp: string }>();
  const listen = (handler: http.RequestListener) =>
    new Promise<http.Server>((r) => {
      const s = http.createServer(handler);
      s.listen(0, "127.0.0.1", () => r(s));
    });
  let docPort = 0;
  const host = await listen((req, res) => {
    const url = req.url ?? "";
    if (url.startsWith("/sanitize.js")) return void res.writeHead(200, { "Content-Type": "text/javascript", "Cache-Control": "no-store" }).end(sanitizer);
    if (!url.startsWith("/host.html")) return void res.writeHead(404).end();
    const headers: Record<string, string> = { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" };
    // The app's own policy says which frames it may show: only the scheme that serves the staged documents (here: the doc server).
    if (new URL(url, "http://x").searchParams.get("hostcsp") !== "0") headers["Content-Security-Policy"] = `default-src 'self'; script-src 'self' 'unsafe-inline'; frame-src ${appFrameRule(docPort)}`;
    res.writeHead(200, headers).end(HOST_PAGE);
  });
  const doc = await listen((req, res) => {
    const d = docs.get((req.url ?? "").slice(1));
    if (!d) return void res.writeHead(404, { "Content-Security-Policy": HEADER_PANEL_CSP }).end();
    res.writeHead(200, { "Content-Type": "text/html; charset=utf-8", "Content-Security-Policy": d.csp, "X-Content-Type-Options": "nosniff", "Cache-Control": "no-store" }).end(d.html);
  });
  const hostPort = (host.address() as AddressInfo).port;
  docPort = (doc.address() as AddressInfo).port;
  let n = 0;
  return {
    hostPort,
    docPort,
    stage(html, csp = HEADER_PANEL_CSP) {
      const id = `panel${++n}`;
      docs.set(id, { html, csp });
      return `http://127.0.0.1:${docPort}/${id}`;
    },
    close: () =>
      new Promise<void>((r) => {
        host.closeAllConnections();
        doc.closeAllConnections();
        host.close(() => doc.close(() => r()));
      }),
  };
}

export interface PanelOptions {
  /** A different script in the document instead of the panel bootstrap (the controls that show why no script of the extension runs). */
  bootstrap?: string;
  /** A different policy, as header and meta tag (only for the controls that prove the sink would have seen something). */
  csp?: string;
  /** Leave out the app's `frame-src` rule on the host page. */
  hostCsp?: boolean;
}

export class PanelPage {
  private constructor(readonly page: Page) {}

  static async open(page: Page, servers: PanelServers, o: PanelOptions = {}): Promise<PanelPage> {
    const csp = o.csp ?? HEADER_PANEL_CSP;
    const src = servers.stage(panelDocument(o.bootstrap, csp), o.csp);
    await page.goto(`http://127.0.0.1:${servers.hostPort}/host.html?sb=${encodeURIComponent(src)}&hostcsp=${o.hostCsp === false ? 0 : 1}`);
    return new PanelPage(page);
  }

  /** Every message the app window has received from the panel's document. */
  messages(): Promise<Record<string, unknown>[]> {
    return this.page.evaluate(() => (window as unknown as { __msgs: Record<string, unknown>[] }).__msgs);
  }

  /** Messages that reached the app window from anything but the panel's document (a nested frame, the window itself). */
  others(): Promise<{ data: unknown; fromHostWindow: boolean }[]> {
    return this.page.evaluate(() => (window as unknown as { __other: { data: unknown; fromHostWindow: boolean }[] }).__other);
  }

  async waitForEvent(event: string, ms = 15_000, count = 1): Promise<Record<string, unknown> | null> {
    const handle = await this.page
      .waitForFunction(([e, n]) => ((window as unknown as { __msgs: Record<string, unknown>[] }).__msgs.filter((m) => !!m && typeof m === "object" && m.event === e)[n - 1] ?? null), [event, count] as const, { timeout: ms, polling: 20 })
      .catch(() => null);
    return handle ? ((await handle.jsonValue()) as Record<string, unknown>) : null;
  }

  async ready(): Promise<void> {
    if (!(await this.waitForEvent("ready"))) throw new Error(`the panel never became ready: ${JSON.stringify(await this.messages())}`);
  }

  /** Sends markup like the app does, cleaned or not. Resolves to what was sent. */
  set(html: string, clean = true): Promise<string> {
    return this.page.evaluate(([h, c]) => (window as unknown as { nnSet(h: string, c: boolean): string }).nnSet(h, c), [html, clean] as const);
  }

  send(m: unknown): Promise<void> {
    return this.page.evaluate((x) => (window as unknown as { nnSend(m: unknown): void }).nnSend(x), m);
  }

  /** The panel's own frame (the only child frame of the host page, while nothing has made another). */
  frame() {
    const f = this.page.frames().find((x) => x !== this.page.mainFrame());
    if (!f) throw new Error("the panel frame is gone");
    return f;
  }

  /** How many `violation` reports of each directive have arrived. */
  async violations(): Promise<Record<string, number>> {
    const out: Record<string, number> = {};
    for (const m of await this.messages()) if (m.event === "violation") out[String(m.directive)] = (out[String(m.directive)] ?? 0) + 1;
    return out;
  }
}
