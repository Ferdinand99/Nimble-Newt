/**
 * The document of an extension panel, and the one script that runs in it.
 *
 * A panel shows markup and CSS from an extension in a side panel. **No script of the extension ever runs in it.** The
 * extension's code stays in its worker (see bootstrap.ts); it hands the panel finished HTML through the host, and the
 * panel tells the host what the user clicked or typed. This is the NN-02 lesson applied to windows: a script in a window
 * can always make a child frame (`about:blank` and `srcdoc` frames are created without a navigation, so `frame-src` does
 * not apply to them) and take `RTCPeerConnection` from the frame's fresh realm, and CSP does not govern WebRTC. There is
 * no way to prove a window with script closed (see e2e/panel.spec.ts, which shows the leak in a control), so the only
 * script in a panel document is the bootstrap below, pinned by its hash in the policy. Inline event handlers,
 * `javascript:` URLs, `eval`, and any `<script>` in the extension's markup are refused by the policy.
 *
 *   host (app window)  <->  panel document (sandboxed iframe, opaque origin)  = PANEL_BOOTSTRAP + the extension's markup
 *
 * The bootstrap is written as a string (the document embeds it, and the hash of its exact text is in the policy), as
 * plain ES5-style code. It is small on purpose: it puts the host's (already cleaned) markup into the page, after a filter
 * of its own, turns real
 * clicks and typing on elements marked `data-action` into messages for the host, answers the host's pings, passes on
 * Escape and reports policy violations (so the self-test in the real app can see that the policy is enforced).
 */

export const PANEL_BOOTSTRAP = `
(function () {
  "use strict";
  var host = window.parent;
  var root = document.getElementById("nn-root");
  var html = document.documentElement;
  var MAX_HTML = 262144;
  var MAX_VALUE = 1000;
  var ACTION = /^[A-Za-z][A-Za-z0-9_-]{0,39}$/;
  var FILTER = true; // only the checks in e2e/ turn this off, to show what the policy does alone
  var send = function (m) { host.postMessage(m, "*"); };
  // Everything the markup could shadow is taken out of the prototypes before any markup exists: a <form name="createElement">
  // (or a control named "localName" or "attributes" inside one) shadows properties of the form, and of the document it is
  // in, so no property of an element or of the document that came from markup is read in this script by its own name.
  var doc = document;
  var getter = function (proto, name) { return Object.getOwnPropertyDescriptor(proto, name).get; };
  var createEl = Document.prototype.createElement;
  var getAttr = Element.prototype.getAttribute;
  var setAttr = Element.prototype.setAttribute;
  var closest = Element.prototype.closest;
  var contains = Node.prototype.contains;
  var removeAttr = Element.prototype.removeAttribute;
  var removeEl = Element.prototype.remove;
  var getLocalName = getter(Element.prototype, "localName");
  var getAttributes = getter(Element.prototype, "attributes");
  var getMapLength = getter(NamedNodeMap.prototype, "length");
  var mapItem = NamedNodeMap.prototype.item;
  var getAttrName = getter(Attr.prototype, "name");
  var getContent = getter(HTMLTemplateElement.prototype, "content");
  var setInner = Object.getOwnPropertyDescriptor(Element.prototype, "innerHTML").set;
  var textDesc = Object.getOwnPropertyDescriptor(Node.prototype, "textContent");
  var findAll = DocumentFragment.prototype.querySelectorAll;
  var BACKSLASH = String.fromCharCode(92);

  // Defence in depth, and not the barrier: there is no script here but this one, so these are never reached. The
  // network and WebRTC constructors are removed from the window anyway.
  var gone = function () { return undefined; };
  ["RTCPeerConnection", "webkitRTCPeerConnection", "mozRTCPeerConnection", "RTCSessionDescription", "RTCIceCandidate",
   "RTCDataChannel", "RTCRtpSender", "RTCRtpReceiver", "RTCRtpTransceiver", "RTCDtlsTransport", "RTCIceTransport",
   "RTCSctpTransport", "RTCCertificate", "fetch", "fetchLater", "XMLHttpRequest", "WebSocket", "WebSocketStream",
   "EventSource", "WebTransport", "Worker", "SharedWorker"].forEach(function (n) {
    try { Object.defineProperty(window, n, { get: gone, set: function () {}, configurable: false, enumerable: false }); } catch (e) {}
  });
  try { Object.defineProperty(navigator, "sendBeacon", { get: gone, configurable: false }); } catch (e) {}

  // A second, independent cleaning of the markup, after the host's (DOMPurify). The policy stops everything but a
  // navigation of this frame itself (a link the user clicks, a <meta http-equiv="refresh">): CSP has no way to refuse
  // that in WebView2 or WKWebView (checked in e2e/), so what could navigate is taken out here, and a click on a link is
  // cancelled. The markup is parsed once, in an inert template, and the very nodes that were checked are put in the page.
  // Forms go first, by what they are (instanceof), then everything else by name through the captured getters.
  var BLOCK = /^(script|meta|base|link|iframe|frame|frameset|object|embed|applet|portal|fencedframe|form|img|picture|video|audio|source|track|canvas|map|area|dialog|svg|math|template|noscript|slot|title|head|body|html|keygen)$/;
  var DROP = /^(on.*|href|src|srcset|action|formaction|formmethod|formtarget|formenctype|formnovalidate|form|ping|target|background|poster|srcdoc|xlink:href|data|is|nonce|slot|part|exportparts|popover|popovertarget|popovertargetaction|rel|autocomplete)$/;
  // CSS escapes are refused (a panel has no use for them, and they hide a function name from a filter), then what fetches
  // or turns a field into a password look-alike is renamed. The policy governs CSS anyway; this is the second look.
  function defang(css) {
    return css.split(BACKSLASH).join("").replace(/@import/gi, "@blocked").replace(/(url|image-set|image|src|expression)[(]/gi, "blocked(").replace(/text-security/gi, "blocked");
  }
  function filtered(markup) {
    var t = createEl.call(doc, "template");
    setInner.call(t, markup);
    var content = getContent.call(t);
    var all = findAll.call(content, "*");
    for (var i = 0; i < all.length; i++) {
      var el = all[i];
      var tag = getLocalName.call(el);
      if (el instanceof HTMLFormElement || BLOCK.test(tag)) { removeEl.call(el); continue; }
      var names = [];
      var map = getAttributes.call(el);
      for (var j = 0, n = getMapLength.call(map); j < n; j++) names.push(getAttrName.call(mapItem.call(map, j)));
      for (var k = 0; k < names.length; k++) {
        var name = names[k].toLowerCase();
        if (DROP.test(name)) removeAttr.call(el, names[k]);
        else if (name === "style") setAttr.call(el, names[k], defang(getAttr.call(el, names[k])));
      }
      if (tag === "style") textDesc.set.call(el, defang(textDesc.get.call(el)));
    }
    return content;
  }
  if (FILTER) {
    root.addEventListener("click", function (e) {
      if (e.target instanceof Element && closest.call(e.target, "a,area")) e.preventDefault();
    }, true);
  }

  var violations = 0;
  document.addEventListener("securitypolicyviolation", function (e) {
    if (violations++ < 100) send({ event: "violation", directive: String(e.effectiveDirective || e.violatedDirective || "").slice(0, 40) });
  });

  // What kind of event a control sends: typing in a text field is "input", a choice (select, checkbox, radio, range,
  // colour, date) is "change", anything else (a button, a div) is "click".
  var TEXT = /^(text|search|email|url|tel|number)$/;
  var CHOICE = /^(checkbox|radio|range|color|date|time|datetime-local|month|week)$/;
  function kindOf(el) {
    var tag = getLocalName.call(el);
    if (tag === "textarea") return "input";
    if (tag === "select") return "change";
    if (tag === "input") {
      var t = String(getAttr.call(el, "type") || "text").toLowerCase();
      if (TEXT.test(t)) return "input";
      if (CHOICE.test(t)) return "change";
    }
    return "click";
  }
  function valueOf(el) {
    var t = String(getAttr.call(el, "type") || "").toLowerCase();
    if (t === "checkbox" || t === "radio") return el.checked ? "true" : "false";
    var tag = getLocalName.call(el);
    var v = tag === "input" || tag === "textarea" || tag === "select" ? el.value : getAttr.call(el, "data-value");
    return typeof v === "string" ? v.slice(0, MAX_VALUE) : "";
  }
  // The element with a data-action that an event is about, if it sends this kind of event.
  function target(e, kinds) {
    if (!e.isTrusted || !(e.target instanceof Element)) return null;
    var el = closest.call(e.target, "[data-action]");
    if (!el || !contains.call(root, el)) return null;
    var action = getAttr.call(el, "data-action");
    if (!ACTION.test(action)) return null;
    var kind = kindOf(el);
    return kinds.indexOf(kind) < 0 ? null : { el: el, action: action, kind: kind };
  }
  function report(type, action, value) { send({ event: "action", type: type, action: action, value: value }); }

  root.addEventListener("click", function (e) {
    var t = target(e, ["click"]);
    if (t) report("click", t.action, valueOf(t.el));
  });
  // Typing is sent once the user pauses, so the host's limit on actions never swallows the last value.
  var typing = null;
  var typingTimer = 0;
  function flushTyping() {
    clearTimeout(typingTimer);
    if (typing) report("input", typing.action, typing.value);
    typing = null;
  }
  root.addEventListener("input", function (e) {
    var t = target(e, ["input"]);
    if (!t) return;
    if (typing && typing.action !== t.action) flushTyping();
    typing = { action: t.action, value: valueOf(t.el) };
    clearTimeout(typingTimer);
    typingTimer = setTimeout(flushTyping, 350);
  });
  root.addEventListener("change", function (e) {
    var t = target(e, ["input", "change"]);
    if (!t) return;
    if (t.kind === "input") flushTyping();
    report("change", t.action, valueOf(t.el));
  });
  document.addEventListener("keydown", function (e) {
    if (e.isTrusted && e.key === "Escape") send({ event: "escape" });
  });

  window.addEventListener("message", function (e) {
    var m = e.data;
    if (e.source !== host || !m || typeof m !== "object") return;
    if (m.type === "set") {
      if (typeof m.html !== "string" || m.html.length > MAX_HTML) return;
      if (FILTER) root.replaceChildren(filtered(m.html)); else root.innerHTML = m.html;
      send({ event: "rendered", elements: root.getElementsByTagName("*").length, text: String(root.textContent).slice(0, 300) });
    } else if (m.type === "env") {
      if (m.theme === "light" || m.theme === "dark") html.setAttribute("data-theme", m.theme); else html.removeAttribute("data-theme");
      if (typeof m.lang === "string" && /^[A-Za-z]{2,3}(-[A-Za-z0-9]{2,8})*$/.test(m.lang)) html.setAttribute("lang", m.lang);
      html.setAttribute("dir", m.dir === "rtl" ? "rtl" : "ltr");
    } else if (m.type === "ping" && typeof m.nonce === "string" && m.nonce.length <= 64) {
      send({ event: "pong", nonce: m.nonce });
    }
  });
  send({ event: "ready" });
})();
`;

/**
 * The policy of every panel document: the header the scheme handler sends (src-tauri/src/sandbox.rs, kept equal by a
 * test) and the meta tag in the document. Only the pinned bootstrap may run; only inline styles are allowed; every
 * other kind of load or send, and frames, workers, forms and `<base>`, are `'none'`. The hash is the one of `PANEL_BOOTSTRAP`:
 * a test checks it, and says what it must be after the script is changed.
 */
export const PANEL_CSP =
  "default-src 'none'; script-src 'sha256-boO7QWi7mJ9EO5O5qZ0xnrwy5NUt44JNS3mkmMIvmSc='; style-src 'unsafe-inline'; connect-src 'none'; img-src 'none'; font-src 'none'; media-src 'none'; object-src 'none'; manifest-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; form-action 'none'; base-uri 'none'";

/** The look of a panel: the app's tokens (same names with an `nn-` prefix, light and dark), and plain defaults for common elements. */
export const PANEL_STYLE = `
:root{color-scheme:light dark;--nn-bg:light-dark(#ececf0,#111113);--nn-card:light-dark(#ffffff,#161618);--nn-field:light-dark(#ffffff,#1b1b1e);--nn-fill:light-dark(rgba(118,118,128,.12),rgba(118,118,128,.22));--nn-line:light-dark(rgba(0,0,0,.08),rgba(255,255,255,.08));--nn-control-border:light-dark(rgba(0,0,0,.22),rgba(255,255,255,.26));--nn-text:light-dark(#1d1d1f,#f5f5f7);--nn-muted:light-dark(#6e6e73,#a1a1a6);--nn-brand:light-dark(#6656e8,#8b7dff);--nn-on-brand:#ffffff;--nn-ok-text:light-dark(#1f7a35,#30d158);--nn-warn-text:light-dark(#8f5000,#ffd60a);--nn-bad-text:light-dark(#d70015,#ff6961)}
:root[data-theme=light]{color-scheme:light}
:root[data-theme=dark]{color-scheme:dark}
html,body{margin:0;background:var(--nn-bg);color:var(--nn-text);font:13px/1.5 system-ui,-apple-system,"Segoe UI",Roboto,sans-serif}
#nn-root{display:block;padding:12px;overflow-wrap:anywhere}
h1,h2,h3,h4{margin:.6em 0 .3em;line-height:1.25}h1{font-size:1.25em}h2{font-size:1.1em}h3,h4{font-size:1em}
p,ul,ol,pre,table{margin:.5em 0}
button,input,select,textarea{font:inherit;color:inherit;background:var(--nn-field);border:1px solid var(--nn-control-border);border-radius:6px;padding:4px 8px}
button{cursor:pointer;background:var(--nn-fill)}button:disabled{opacity:.5;cursor:default}
button:focus-visible,input:focus-visible,select:focus-visible,textarea:focus-visible,[data-action]:focus-visible{outline:2px solid var(--nn-brand);outline-offset:1px}
table{border-collapse:collapse;width:100%}th,td{border-bottom:1px solid var(--nn-line);padding:4px 6px;text-align:start}
code,pre,kbd{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:.92em}pre{background:var(--nn-card);padding:8px;border-radius:6px;overflow:auto}
hr{border:0;border-top:1px solid var(--nn-line)}
.muted{color:var(--nn-muted)}
`;

/**
 * The document of a panel, as the app stages it. `bootstrap` and `csp` can be replaced for the checks in e2e/ (a
 * control with a looser policy, a document without the pinned script). `meta` leaves the policy out of the document, so that only
 * the header of the scheme handler applies it (the self-test in the real app stages such a document).
 */
export function panelDocument(bootstrap: string = PANEL_BOOTSTRAP, csp: string = PANEL_CSP, meta = true): string {
  return [
    '<!doctype html><html lang="en" dir="ltr"><head><meta charset="utf-8">',
    meta ? `<meta http-equiv="Content-Security-Policy" content="${csp}">` : "",
    '<meta name="color-scheme" content="light dark"><title></title>',
    `<style>${PANEL_STYLE}</style></head><body><main id="nn-root"></main>`,
    `<script>${bootstrap}</script></body></html>`,
  ].join("");
}
