// @vitest-environment node
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { JSDOM } from "jsdom";
import { describe, expect, it } from "vitest";
import { PANEL_BOOTSTRAP, PANEL_CSP, PANEL_STYLE, panelDocument } from "./panelDoc";

const parse = (csp: string): Record<string, string[]> =>
  Object.fromEntries(
    csp.split(";").map((d) => {
      const [name, ...values] = d.trim().split(/\s+/);
      return [name, values];
    }),
  );

describe("panel document policy", () => {
  const rust = readFileSync(new URL("../../src-tauri/src/sandbox.rs", import.meta.url), "utf8");
  const header = /pub const PANEL_CSP: &str = "([^"]*)";/.exec(rust)?.[1] ?? "";
  const hash = createHash("sha256").update(PANEL_BOOTSTRAP, "utf8").digest("base64");

  it("the header (Rust) and the meta tag (TypeScript) are the same policy", () => {
    expect(header).not.toBe("");
    expect(header).toBe(PANEL_CSP);
  });
  it(`pins the script by its hash (after a change to PANEL_BOOTSTRAP, use 'sha256-${hash}' in both places)`, () => {
    expect(parse(PANEL_CSP)["script-src"]).toEqual([`'sha256-${hash}'`]);
  });
  it("opens nothing but inline styles and the one pinned script, and shuts every other kind of load", () => {
    const d = parse(PANEL_CSP);
    expect(d["style-src"]).toEqual(["'unsafe-inline'"]);
    expect(d["default-src"]).toEqual(["'none'"]);
    for (const name of ["connect-src", "img-src", "font-src", "media-src", "object-src", "manifest-src", "frame-src", "child-src", "worker-src", "form-action", "base-uri"]) {
      expect(d[name], name).toEqual(["'none'"]);
    }
    expect(Object.keys(d).sort()).toEqual(["base-uri", "child-src", "connect-src", "default-src", "font-src", "form-action", "frame-src", "img-src", "manifest-src", "media-src", "object-src", "script-src", "style-src", "worker-src"]);
    for (const bad of ["'unsafe-eval'", "'unsafe-hashes'", "'self'", "*", "http:", "https:", "data:", "blob:", "ws:", "wss:", "nnext:", "'strict-dynamic'"]) {
      expect(PANEL_CSP, bad).not.toContain(bad);
    }
  });
  it("has exactly one script, ours, and carries the policy as a meta tag before it", () => {
    const doc = panelDocument();
    expect(doc.match(/<script/gi)?.length).toBe(1);
    expect(doc).toContain(`<script>${PANEL_BOOTSTRAP}</script>`);
    expect(doc).toContain(`<meta http-equiv="Content-Security-Policy" content="${PANEL_CSP}">`);
    expect(doc.indexOf("Content-Security-Policy")).toBeLessThan(doc.indexOf("<script>"));
    expect(PANEL_BOOTSTRAP).not.toMatch(/<\/script/i);
    expect(PANEL_STYLE).not.toMatch(/url\s*\(|@import/i);
  });
  it("the bootstrap uses no string-to-code or string-to-markup sink except the one that shows the host's markup", () => {
    expect(PANEL_BOOTSTRAP).not.toMatch(/\beval\b|new Function|setTimeout\(\s*["'`]|document\.write|insertAdjacentHTML|outerHTML|createContextualFragment|\.open\(/);
    // The two ways in: the inert template the filter parses into, and the unfiltered path that only the checks in e2e/ turn on.
    expect(PANEL_BOOTSTRAP.match(/innerHTML/g)?.length).toBe(2);
    expect(PANEL_BOOTSTRAP.match(/var FILTER = true;/g)?.length).toBe(1);
    expect(PANEL_BOOTSTRAP).toContain("if (FILTER) root.replaceChildren(filtered(m.html)); else root.innerHTML = m.html;");
  });
});

/** Runs the bootstrap in its own window, with the document it expects, and records what it sends to the host. */
function boot() {
  const dom = new JSDOM(panelDocument("", PANEL_CSP).replace("<script></script>", ""), { runScripts: "outside-only" });
  const w = dom.window as unknown as Window & typeof globalThis & { eval(s: string): void };
  const sent: Record<string, unknown>[] = [];
  w.postMessage = ((m: Record<string, unknown>) => void sent.push(m)) as typeof w.postMessage;
  w.eval(PANEL_BOOTSTRAP);
  const fromHost = (data: unknown, source: unknown = w) => w.dispatchEvent(new w.MessageEvent("message", { data, source: source as MessageEventSource }));
  return { w, sent, fromHost, root: w.document.getElementById("nn-root")! };
}

describe("the panel bootstrap", () => {
  it("reports ready, shows the markup it is given and says what it shows", () => {
    const { sent, fromHost, root } = boot();
    expect(sent).toEqual([{ event: "ready" }]);
    fromHost({ type: "set", html: "<p>Hello <b>you</b></p>" });
    expect(root.innerHTML).toBe("<p>Hello <b>you</b></p>");
    expect(sent.at(-1)).toEqual({ event: "rendered", elements: 2, text: "Hello you" });
  });
  it("filters the markup once more: no script, frames, objects, forms, media, meta, base, links to anywhere, handlers or URL attributes", () => {
    const { fromHost, root } = boot();
    fromHost({
      type: "set",
      html:
        '<p id="keep" class="c" title="t" data-action="go" aria-label="x" style="color:red" onclick="x()" onmouseover="x()">kept</p>' +
        '<script>x()</script><iframe src="a"></iframe><object data="a"></object><embed src="a"><form action="a"><input name="n" value="v"></form><img src="a" onerror="x()">' +
        '<video src="a"></video><audio src="a"></audio><svg onload="x()"></svg><math></math><meta http-equiv="refresh" content="0;url=a"><base href="a"><link rel="stylesheet" href="a">' +
        '<template><b>t</b></template><a href="https://e.example/" target="_blank" ping="a" id="l" data-action="a">link</a><button formaction="a" data-action="b">b</button>' +
        "<style>p{color:blue}</style><input data-action=\"c\"><select><option>o</option></select><table><tbody><tr><td>cell</td></tr></tbody></table>",
    });
    expect(root.innerHTML).toBe(
      '<p id="keep" class="c" title="t" data-action="go" aria-label="x" style="color:red">kept</p>' +
        '<a id="l" data-action="a">link</a><button data-action="b">b</button><style>p{color:blue}</style><input data-action="c"><select><option>o</option></select><table><tbody><tr><td>cell</td></tr></tbody></table>',
    );
  });
  it("filters CSS, form association, rel and autocomplete too", () => {
    const { w, fromHost, root } = boot();
    const bs = String.fromCharCode(92);
    fromHost({
      type: "set",
      html:
        `<style>@${bs}69mport "a";.x{b:u${bs}rl(a);c:${bs}75 rl(b);d:image-set(c);e:image("f");-webkit-text-security:disc}</style>` +
        `<p style="b:URL(a);c:src(x)">p</p><input form="f" formaction="a" autocomplete="cc-number" rel="x" data-action="i"><a rel="preconnect">a</a>`,
    });
    const style = root.querySelector("style")!.textContent!;
    expect(style).not.toContain(bs);
    expect(style).not.toMatch(/(?:url|image-set|image|src)\s*\(|@import|text-security/i);
    expect(root.querySelector("p")!.getAttribute("style")).toBe("b:blocked(a);c:blocked(x)");
    const input = root.querySelector("input")!;
    expect([...input.attributes].map((a) => a.name)).toEqual(["data-action"]);
    expect(root.querySelector("a")!.hasAttribute("rel")).toBe(false);
    void w;
  });
  it("takes nothing from the markup by its own name: forms are dropped by what they are, and the prototypes are read before any markup exists", () => {
    const { w, sent, fromHost, root } = boot();
    // What a <form name="createElement"> with controls named localName and attributes does to a script that asks the form or the document
    // by name, simulated by making every such lookup throw: the filter must not make any of them.
    const clobber = (proto: object, name: string) => Object.defineProperty(proto, name, { get: () => { throw new Error(`${name} was read by name`); }, configurable: true });
    clobber(w.Element.prototype, "localName");
    clobber(w.Element.prototype, "attributes");
    w.Document.prototype.createElement = () => { throw new Error("createElement was read by name"); };
    w.DocumentFragment.prototype.querySelectorAll = () => { throw new Error("querySelectorAll was read by name"); };
    fromHost({ type: "set", html: '<form name="createElement" action="a" target="_top" data-kept="yes"><input name="localName"><input name="attributes"></form><p id="after">after</p>' });
    expect(sent.at(-1)).toMatchObject({ event: "rendered", elements: 1, text: "after" });
    fromHost({ type: "set", html: "<p>second</p>" });
    expect(root.innerHTML).toBe("<p>second</p>");
    expect(root.querySelector("form")).toBeNull();
  });
  it("cancels a click on a link, so nothing can navigate the frame", () => {
    const { w, fromHost, root } = boot();
    fromHost({ type: "set", html: '<a id="l">link</a>' });
    const e = new w.MouseEvent("click", { bubbles: true, cancelable: true });
    root.querySelector("a")!.dispatchEvent(e);
    expect(e.defaultPrevented).toBe(true);
    const other = new w.MouseEvent("click", { bubbles: true, cancelable: true });
    root.querySelector("a")!.parentElement!.dispatchEvent(other);
    expect(other.defaultPrevented).toBe(false);
  });
  it("only listens to its host, and refuses markup that is too long or not a string", () => {
    const { w, sent, fromHost, root } = boot();
    fromHost({ type: "set", html: "<p>other</p>" }, null);
    fromHost({ type: "set", html: "<p>other</p>" }, {});
    expect(root.innerHTML).toBe("");
    fromHost({ type: "set", html: 5 });
    fromHost({ type: "set", html: "x".repeat(262145) });
    fromHost("set");
    fromHost(null);
    expect(root.innerHTML).toBe("");
    expect(sent).toEqual([{ event: "ready" }]);
    expect(w.document.documentElement.getAttribute("data-theme")).toBeNull();
  });
  it("answers a ping with its nonce", () => {
    const { sent, fromHost } = boot();
    fromHost({ type: "ping", nonce: "abc123" });
    fromHost({ type: "ping", nonce: 5 });
    fromHost({ type: "ping", nonce: "n".repeat(65) });
    expect(sent.slice(1)).toEqual([{ event: "pong", nonce: "abc123" }]);
  });
  it("takes the theme, language and direction from the host and nothing unusual", () => {
    const { w, fromHost } = boot();
    const html = w.document.documentElement;
    fromHost({ type: "env", theme: "dark", lang: "nb", dir: "ltr" });
    expect([html.getAttribute("data-theme"), html.getAttribute("lang"), html.getAttribute("dir")]).toEqual(["dark", "nb", "ltr"]);
    fromHost({ type: "env", theme: "system", lang: "zh-CN", dir: "rtl" });
    expect([html.getAttribute("data-theme"), html.getAttribute("lang"), html.getAttribute("dir")]).toEqual([null, "zh-CN", "rtl"]);
    fromHost({ type: "env", theme: "<x>", lang: "en\"><script>", dir: "up" });
    expect([html.getAttribute("data-theme"), html.getAttribute("lang"), html.getAttribute("dir")]).toEqual([null, "zh-CN", "ltr"]);
  });
  it("does not turn an event that script made up into an action: only real input counts", () => {
    const { w, sent, fromHost, root } = boot();
    fromHost({ type: "set", html: '<button data-action="go">Go</button><input data-action="name" value="v">' });
    const before = sent.length;
    root.querySelector("button")!.dispatchEvent(new w.Event("click", { bubbles: true }));
    const input = root.querySelector("input")!;
    input.dispatchEvent(new w.Event("input", { bubbles: true }));
    input.dispatchEvent(new w.Event("change", { bubbles: true }));
    w.document.dispatchEvent(new w.KeyboardEvent("keydown", { key: "Escape" }));
    expect(sent.length).toBe(before); // jsdom's dispatchEvent makes events with isTrusted === false, as a page script would
  });
  it("takes the network and WebRTC constructors out of its window (defence in depth: no other script runs there)", () => {
    const { w } = boot();
    for (const name of ["RTCPeerConnection", "webkitRTCPeerConnection", "RTCSessionDescription", "RTCIceCandidate", "RTCDataChannel", "fetch", "XMLHttpRequest", "WebSocket", "EventSource", "WebTransport", "Worker", "SharedWorker"]) {
      expect((w as unknown as Record<string, unknown>)[name], name).toBeUndefined();
      expect(() => Object.defineProperty(w, name, { value: 1 }), name).toThrow();
    }
  });
  it("reports the violations the policy catches, at most 100", () => {
    const { w, sent } = boot();
    for (let i = 0; i < 150; i++) {
      const e = new w.Event("securitypolicyviolation") as Event & { effectiveDirective: string };
      Object.defineProperty(e, "effectiveDirective", { value: "img-src" });
      w.document.dispatchEvent(e);
    }
    const v = sent.filter((m) => m.event === "violation");
    expect(v.length).toBe(100);
    expect(v[0]).toEqual({ event: "violation", directive: "img-src" });
  });
});
