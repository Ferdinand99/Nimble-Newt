// Cleans the markup an extension gives its panel before the app sends it to the panel's document (DOMPurify).
//
// This is defence in depth, not the barrier: the policy of the panel document (PANEL_CSP) refuses scripts, event
// handlers, and every load and send, whatever the markup says, and the test in e2e/ shows it holds with this step
// left out. What this step adds is hygiene and a size limit the document cannot cheat on: no script, frames, objects,
// forms, media, SVG, `<meta>`, `<link>` or `<base>`; no attribute that carries a URL (a panel has no links, images or
// forms, so nothing needs one); no CSS escapes (a backslash) and no `url()`, `@import`, `image-set()`, `image()`, `src()` or `-webkit-text-security` in `style` text; no `rel` or `autocomplete`; inputs of a few harmless types; at
// most `LIMITS.panelElements` elements nested at most `LIMITS.panelDepth` deep. `data-*` and `aria-*` stay: `data-action`
// is how a control talks to the extension, `aria-*` is for screen readers. `style` elements and attributes stay, so the
// markup can be styled.

import DOMPurify, { type Config, type DOMPurify as Purifier } from "dompurify";
import { LIMITS } from "./protocol";

const FORBID_TAGS = [
  "script", "link", "meta", "base", "title", "noscript", "template", "slot", "head", "body", "html",
  "iframe", "frame", "frameset", "object", "embed", "applet", "portal", "fencedframe",
  "form", "img", "picture", "video", "audio", "source", "track", "canvas", "map", "area",
  "dialog", "marquee", "svg", "math", "keygen",
];

const FORBID_ATTR = [
  "href", "src", "srcset", "sizes", "data", "action", "formaction", "ping", "target", "background", "poster", "srcdoc", "xlink:href",
  "is", "nonce", "slot", "part", "exportparts", "autofocus", "form", "formtarget", "formmethod", "formenctype", "accesskey",
  "contenteditable", "popover", "popovertarget", "popovertargetaction", "draggable", "inert", "usemap", "loading", "fetchpriority",
  "referrerpolicy", "crossorigin", "list", "rel", "autocomplete",
];

/** The `type` of an `<input>` that is kept; any other (file, image, password, hidden, submit, ...) becomes a plain text field. */
const INPUT_TYPES = new Set(["text", "search", "email", "url", "tel", "number", "checkbox", "radio", "range", "color", "date", "time", "datetime-local", "month", "week", "button"]);

const CONFIG: Config & { RETURN_DOM: true } = {
  USE_PROFILES: { html: true },
  FORBID_TAGS,
  FORBID_ATTR,
  ALLOW_DATA_ATTR: true,
  ALLOW_ARIA_ATTR: true,
  FORCE_BODY: true,
  RETURN_DOM: true,
};

/**
 * Takes the fetching parts out of CSS text, after the second look in the panel does the same (`defang` in panelDoc.ts). CSS escapes
 * are refused outright: a panel has no use for them, and `u\rl(`, `\75 rl(` or `@\69mport` would hide a function name from any
 * pattern. Then what fetches (`url()`, `image-set()`, `image()`, `src()`, `@import`) is renamed, and so is `-webkit-text-security`,
 * which turns a text field into a password look-alike. The policy refuses all of it anyway; this is not the barrier.
 */
export function defang(css: string): string {
  return css
    .replaceAll(String.fromCharCode(92), "")
    .replace(/@import/gi, "@blocked")
    .replace(/(url|image-set|image|src|expression)\s*\(/gi, "blocked(")
    .replace(/text-security/gi, "blocked");
}

let purifier: Purifier | null = null;
function setUp(): Purifier {
  if (purifier) return purifier;
  const p = DOMPurify(window);
  p.addHook("uponSanitizeAttribute", (_node, data) => {
    if (data.attrName === "style") data.attrValue = defang(data.attrValue);
  });
  p.addHook("afterSanitizeAttributes", (node) => {
    if (!(node instanceof Element) || node.localName !== "input") return;
    const type = (node.getAttribute("type") ?? "text").toLowerCase();
    if (!INPUT_TYPES.has(type)) node.setAttribute("type", "text");
  });
  return (purifier = p);
}

export interface CleanPanelHtml {
  html: string;
  elements: number;
}

/** The cleaned markup and the number of elements in it. Throws an `Error` the extension can read when it is too big. */
export function cleanPanelHtml(html: string): CleanPanelHtml {
  const body = setUp().sanitize(html, CONFIG);
  if (!body) return { html: "", elements: 0 };
  for (const style of body.querySelectorAll("style")) style.textContent = defang(style.textContent ?? "");
  const elements = body.getElementsByTagName("*").length;
  if (elements > LIMITS.panelElements) throw new Error(`the panel has too many elements (at most ${LIMITS.panelElements})`);
  let deepest = 0;
  const walk = (el: Element, depth: number) => {
    deepest = Math.max(deepest, depth);
    if (deepest > LIMITS.panelDepth) return;
    for (const c of el.children) walk(c, depth + 1);
  };
  walk(body, 0);
  if (deepest > LIMITS.panelDepth) throw new Error(`the panel is nested too deeply (at most ${LIMITS.panelDepth} levels)`);
  // What the panel is sent is what it will refuse above its own limit: `&` becomes `&amp;`, so markup under the app's byte limit can grow.
  const out = body.innerHTML;
  if (out.length > LIMITS.panelCleanChars) throw new Error(`the cleaned panel is too large (at most ${LIMITS.panelCleanChars} characters)`);
  return { html: out, elements };
}
