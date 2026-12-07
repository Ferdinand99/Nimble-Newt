// Cleans the markup an extension gives its panel before the app sends it to the panel's document (DOMPurify).
//
// This is defence in depth, not the barrier: the policy of the panel document (PANEL_CSP) refuses scripts, event
// handlers, and every load and send, whatever the markup says, and the test in e2e/ shows it holds with this step
// left out. What this step adds is hygiene and a size limit the document cannot cheat on: no script, frames, objects,
// forms, media, SVG, `<meta>`, `<link>` or `<base>`; no attribute that carries a URL (a panel has no links, images or
// forms, so nothing needs one); no `style` text that fetches (`url()`, `@import`); inputs of a few harmless types; at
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
  "referrerpolicy", "crossorigin", "list",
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

/** Takes the fetching parts out of CSS text. The policy refuses them anyway. */
export function defang(css: string): string {
  return css.replace(/@import/gi, "@blocked").replace(/url\s*\(/gi, "blocked(").replace(/image-set\s*\(/gi, "blocked(").replace(/expression\s*\(/gi, "blocked(");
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
  return { html: body.innerHTML, elements };
}
