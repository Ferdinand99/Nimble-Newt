// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { cleanPanelHtml, defang } from "./panelSanitize";
import { PANEL_BOOTSTRAP } from "./panelDoc";
import { LIMITS } from "./protocol";

const clean = (html: string) => cleanPanelHtml(html).html;

describe("cleanPanelHtml", () => {
  it("keeps ordinary markup, data-* and aria-* attributes, classes and styles", () => {
    const html = '<h2 class="t" style="color:red">Hi</h2><table><tbody><tr><th scope="row">a</th><td>1</td></tr></tbody></table><button type="button" data-action="go" aria-label="Go">Go</button><style>p{color:blue}</style>';
    expect(clean(html)).toBe(html);
  });
  it("counts the elements", () => {
    expect(cleanPanelHtml("<div><p>a</p><p>b</p></div>").elements).toBe(3);
  });
  it("removes script, frames, objects, forms, media, svg, meta, link and base", () => {
    const html = [
      "<script>x()</script>", "<iframe src=a></iframe>", "<iframe srcdoc='<b>x</b>'></iframe>", "<object data=a></object>", "<embed src=a>", "<form action=a><input name=n></form>",
      "<img src=a onerror=x()>", "<video src=a></video>", "<audio src=a></audio>", "<svg onload=x()><a/></svg>", "<math></math>", "<meta http-equiv=refresh content='0;url=a'>",
      "<link rel=stylesheet href=a>", "<base href=a>", "<template><b>t</b></template>", "<dialog open>d</dialog>", "<canvas></canvas>", "<marquee>m</marquee>",
    ].join("");
    const out = clean(html + "<p>kept</p>");
    for (const gone of ["script", "iframe", "object", "embed", "<form", "<img", "video", "audio", "svg", "math", "meta", "<link", "<base", "template", "dialog", "canvas", "marquee", "onerror", "onload", "srcdoc"]) {
      expect(out.toLowerCase(), gone).not.toContain(gone);
    }
    expect(out).toContain("<p>kept</p>");
  });
  it("removes event handlers and every attribute that carries a URL", () => {
    const out = clean('<div onclick="x()" onmouseover=x() href="https://e.example/" src="a" srcset="a" action="a" formaction="a" ping="a" target="_blank" background="a" poster="a" data="a" xlink:href="a" id="i" class="c" title="t">x</div><a href="javascript:x()" data-action="go">l</a><button formaction="a">b</button>');
    expect(out).toBe('<div id="i" class="c" title="t">x</div><a data-action="go">l</a><button>b</button>');
  });
  it("keeps harmless input types and turns the rest into text fields", () => {
    expect(clean('<input type="checkbox" data-action="c"><input type="range"><input type="number"><input type="color">')).toBe('<input type="checkbox" data-action="c"><input type="range"><input type="number"><input type="color">');
    for (const type of ["file", "image", "password", "hidden", "submit", "reset", "FILE"]) {
      expect(clean(`<input type="${type}" src="a">`), type).toBe('<input type="text">');
    }
  });
  it("takes the fetching parts out of CSS in style elements and attributes", () => {
    const out = clean('<style>@import url("https://e.example/a.css");p{background:url(https://e.example/b.png);background:image-set(a 1x);width:expression(x)}</style><p style="background:URL (https://e.example/c)">x</p>');
    expect(out).not.toMatch(/@import|url\s*\(|image-set|expression\s*\(/i);
    expect(out).toContain("@blocked");
    expect(defang("a{b:url(x)}@IMPORT 'y';")).toBe("a{b:blocked(x)}@blocked 'y';");
  });
  it("refuses CSS escapes and the functions that fetch, however they are spelled", () => {
    const bs = String.fromCharCode(92);
    const spellings = [`u${bs}rl(`, `${bs}75 rl(`, `@${bs}69mport`, `${bs}69mage-set(`, "URL(", "-webkit-image-set(", "image(", "src(", "cross-fade(url(x)", "-webkit-text-security"];
    for (const x of spellings) {
      const out = clean(`<style>a{b:${x}"https://e.example/x")}</style><p style="b:${x}x)">y</p>`);
      expect(out, x).not.toContain(bs);
      expect(out, x).not.toMatch(/(?:url|image-set|image|src)\s*\(|@import|text-security/i);
    }
    expect(defang(`@${bs}69mport "x"; u${bs}rl(x)`)).toBe("@69mport \"x\"; blocked(x)");
  });
  it("takes out rel and autocomplete, which a panel does not use", () => {
    expect(clean('<a rel="preconnect" data-action="a">x</a><input autocomplete="cc-number" type="text">')).toBe('<a data-action="a">x</a><input type="text">');
  });
  it("refuses cleaned markup that is longer than the panel takes, and says so", () => {
    // 60 000 ampersands are 60 KB, well under the app's byte limit, and become five times as long when they are serialised.
    expect(() => cleanPanelHtml("&".repeat(60_000))).toThrow(/too large/);
    expect(cleanPanelHtml("&".repeat(10_000)).html.length).toBeLessThan(LIMITS.panelCleanChars);
  });
  it("the panel takes as many characters as the app lets through", () => {
    expect(PANEL_BOOTSTRAP).toContain(`var MAX_HTML = ${LIMITS.panelCleanChars};`);
  });
  it("does not let a forgotten closing tag or a comment hide anything", () => {
    for (const html of ["<p><!--<script>x()</script>--></p>", "<p title='</p><script>x()</script>'>", "<noscript><p title='</noscript><script>x()</script>'></noscript>", "<style></style><script>x()</script>", "<p>a</p></div></body></html><script>x()</script>"]) {
      expect(clean(html), html).not.toMatch(/<script/i);
    }
  });
  it("refuses markup with too many elements or nested too deeply, with a message the extension can read", () => {
    expect(() => cleanPanelHtml("<i></i>".repeat(LIMITS.panelElements + 1))).toThrow(/too many elements/);
    expect(cleanPanelHtml("<i></i>".repeat(LIMITS.panelElements)).elements).toBe(LIMITS.panelElements);
    expect(() => cleanPanelHtml("<div>".repeat(LIMITS.panelDepth + 2))).toThrow(/nested too deeply/);
    expect(cleanPanelHtml("<div>".repeat(LIMITS.panelDepth - 1)).elements).toBe(LIMITS.panelDepth - 1);
  });
  it("is stable: cleaning clean markup changes nothing", () => {
    const once = clean('<ul><li data-action="a">x</li></ul><input type="password"><p style="background:url(a)">y</p>');
    expect(clean(once)).toBe(once);
  });
});
