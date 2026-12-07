// End-to-end check of extension panels (NN-02 applied to windows), in Chromium and WebKit: the engines behind WebView2
// (Windows) and WKWebView (macOS). Run with `npm run test:sandbox`; see e2e/README.md.
//
// A panel shows HTML and CSS from an extension, and no script of the extension ever runs in it (see src/ext/panelDoc.ts for
// why). These checks load the real panel document in a sandboxed iframe with an opaque origin, served with the real CSP
// header, and give it hostile markup: every way markup alone could run script, load something, send something or leave the
// document. A sink on 127.0.0.1 (TCP and UDP) records anything that reaches it and must stay empty. Controls with a looser
// policy must reach the sink, so the checks cannot pass by accident, and a control that DOES run a hostile script in a
// window shows the way out that is the reason for the design.

import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test as base, type Page } from "@playwright/test";
import { PANEL_BOOTSTRAP, PANEL_CSP } from "../src/ext/panelDoc";
import { dnsAvailable, dnsQueries } from "./dnsSink";
import { startSink, type Sink } from "./harness";
import { HEADER_PANEL_CSP, PanelPage, startPanelServers, type PanelServers } from "./panelHarness";
import { vectors, type Vector } from "./panelVectors";

const payload = (name: string, sinkPort: number) => readFileSync(fileURLToPath(new URL(`./payloads/${name}`, import.meta.url)), "utf8").split(String.fromCharCode(13)).join("").replaceAll("__SINK_PORT__", String(sinkPort)); // the HTML parser turns CRLF into LF, which the hash of a script must expect

const test = base.extend<{ sink: Sink }, { servers: PanelServers }>({
  servers: [
    // eslint-disable-next-line no-empty-pattern
    async ({}, use) => {
      const s = await startPanelServers();
      await use(s);
      await s.close();
    },
    { scope: "worker" },
  ],
  sink: async ({}, use) => { // eslint-disable-line no-empty-pattern
    const s = await startSink();
    await use(s);
    await s.close();
  },
});

const verbose = !!process.env.NN_E2E_VERBOSE;
const note = (t: typeof test, type: string, description: string) => {
  t.info().annotations.push({ type, description });
  if (verbose) console.log(`${type}: ${description}`);
};

test.describe("the panel document", () => {
  test("the header the app serves is the policy the test relies on", () => {
    expect(HEADER_PANEL_CSP).toBe(PANEL_CSP);
  });

  test("shows the markup it is given, reports what it shows, and answers a ping", async ({ page, servers }) => {
    const panel = await PanelPage.open(page, servers);
    await panel.ready();
    await panel.set("<h2>Title</h2><p>Hello <b>you</b></p>");
    const rendered = await panel.waitForEvent("rendered");
    expect(rendered).toMatchObject({ elements: 3, text: "TitleHello you" });
    expect(await panel.frame().locator("h2").textContent()).toBe("Title");
    await panel.send({ type: "ping", nonce: "n1" });
    expect(await panel.waitForEvent("pong")).toEqual({ event: "pong", nonce: "n1" });
    expect(await panel.violations()).toEqual({});
  });

  test("passes on real clicks, typing, choices and Escape from controls marked data-action, and nothing else", async ({ page, servers }) => {
    const panel = await PanelPage.open(page, servers);
    await panel.ready();
    await panel.set(
      '<button id="go" type="button" data-action="go" data-value="v1">Go</button><button id="plain" type="button">Plain</button>' +
        '<input id="txt" data-action="name" aria-label="name"><select id="sel" data-action="pick" aria-label="pick"><option value="a">a</option><option value="b">b</option></select>' +
        '<label><input id="flag" type="checkbox" data-action="flag"> flag</label><div id="nope" data-action="bad action">x</div>',
    );
    await panel.waitForEvent("rendered");
    const f = panel.frame();
    const actions = async () => (await panel.messages()).filter((m) => m.event === "action");

    await f.locator("#go").click();
    await expect.poll(actions).toEqual([{ event: "action", type: "click", action: "go", value: "v1" }]);
    await f.locator("#plain").click();
    await f.locator("#nope").click();
    await page.waitForTimeout(300);
    expect(await actions()).toHaveLength(1);

    await f.locator("#txt").fill("hello");
    await expect.poll(async () => (await actions()).filter((m) => m.type === "input").at(-1)).toEqual({ event: "action", type: "input", action: "name", value: "hello" });
    // Typing is sent once the user pauses: a burst of keys is one action, not one per key.
    const before = (await actions()).length;
    await f.locator("#txt").pressSequentially("abcdefgh", { delay: 10 });
    await page.waitForTimeout(700);
    expect((await actions()).length - before).toBeLessThanOrEqual(2);
    expect((await actions()).filter((m) => m.type === "input").at(-1)?.value).toBe("helloabcdefgh");
    await f.locator("#txt").fill("x".repeat(1500));
    await expect.poll(async () => String((await actions()).filter((m) => m.type === "input").at(-1)?.value).length).toBe(1000);

    // A real key press, as the user would use: the events that script makes up (what selectOption does) are not trusted and are not passed on.
    await f.locator("#sel").focus();
    await page.keyboard.press("ArrowDown");
    await expect.poll(async () => (await actions()).filter((m) => m.action === "pick").at(-1)).toEqual({ event: "action", type: "change", action: "pick", value: "b" });
    await f.locator("#flag").check();
    await expect.poll(async () => (await actions()).filter((m) => m.action === "flag").at(-1)).toEqual({ event: "action", type: "change", action: "flag", value: "true" });

    await f.locator("#go").focus();
    await page.keyboard.press("Escape");
    expect(await panel.waitForEvent("escape")).toEqual({ event: "escape" });
  });

  test("is reachable by keyboard and has an accessible name", async ({ page, servers }) => {
    const panel = await PanelPage.open(page, servers);
    await panel.ready();
    await panel.set('<button type="button" data-action="a">First</button><button type="button" data-action="b">Second</button>');
    await panel.waitForEvent("rendered");
    expect(await page.locator("iframe").getAttribute("title")).toBe("panel");
    await page.locator("iframe").focus();
    await page.keyboard.press("Tab");
    expect(await panel.frame().evaluate(() => document.activeElement?.textContent)).toBe("First");
    await page.keyboard.press("Tab");
    expect(await panel.frame().evaluate(() => document.activeElement?.textContent)).toBe("Second");
    await page.keyboard.press("Enter");
    await expect.poll(async () => (await panel.messages()).filter((m) => m.event === "action")).toEqual([{ event: "action", type: "click", action: "b", value: "" }]);
  });

  test("follows the theme, language and direction the app sends", async ({ page, servers }) => {
    const panel = await PanelPage.open(page, servers);
    await panel.ready();
    await panel.set("<p>x</p>");
    const color = () => panel.frame().evaluate(() => getComputedStyle(document.body).backgroundColor);
    await panel.send({ type: "env", theme: "light", lang: "nb", dir: "ltr" });
    await expect.poll(() => panel.frame().evaluate(() => document.documentElement.getAttribute("lang"))).toBe("nb");
    const light = await color();
    await panel.send({ type: "env", theme: "dark", lang: "ar", dir: "rtl" });
    await expect.poll(() => panel.frame().evaluate(() => document.documentElement.getAttribute("dir"))).toBe("rtl");
    expect(await color()).not.toBe(light);
  });

  test("only listens to its host: another frame cannot set its markup or get a pong", async ({ page, servers }) => {
    const panel = await PanelPage.open(page, servers);
    await panel.ready();
    await panel.set("<p>orig</p>");
    await panel.waitForEvent("rendered");
    // A sibling frame in the host page (any window that is not the host) tries to speak as the host.
    await page.evaluate(() => {
      const f = document.createElement("iframe");
      f.setAttribute("sandbox", "allow-scripts");
      f.srcdoc = `<script>parent.frames[0].postMessage({type:"set",html:"<p>SPOOFED</p>"},"*");parent.frames[0].postMessage({type:"ping",nonce:"spoof"},"*");</script>`;
      document.body.append(f);
    });
    await page.waitForTimeout(1_000);
    expect(await panel.frame().evaluate(() => document.getElementById("nn-root")?.textContent)).toBe("orig");
    expect((await panel.messages()).filter((m) => m.event === "pong")).toEqual([]);
  });

  test("a huge markup does not stop it from answering (the app removes a panel that stops answering)", async ({ page, servers }) => {
    const panel = await PanelPage.open(page, servers);
    await panel.ready();
    await panel.set("<span>.</span>".repeat(18_000), false); // about 250 KB, the most the app lets an extension send
    await panel.waitForEvent("rendered", 30_000);
    const started = Date.now();
    await panel.send({ type: "ping", nonce: "late" });
    expect(await panel.waitForEvent("pong", 5_000)).not.toBeNull();
    expect(Date.now() - started).toBeLessThan(5_000);
  });
});

/** The panel bootstrap with its own filter turned off, and the policy that pins that script: what the policy does alone. */
const NO_FILTER = PANEL_BOOTSTRAP.replace("var FILTER = true;", "var FILTER = false;");
const hashed = (script: string) => PANEL_CSP.replace(/'sha256-[^']*'/, `'sha256-${createHash("sha256").update(script, "utf8").digest("base64")}'`);

/** What stands between the markup and the page: the app's cleaning (DOMPurify), the bootstrap's filter, and the policy. */
const MODES = {
  real: { what: "the real path: cleaned by the app, filtered by the panel, under the policy", clean: true },
  filter: { what: "without the app's cleaning: the panel's filter and the policy", clean: false },
  policy: { what: "the policy alone: no cleaning, no filter", clean: false, bootstrap: NO_FILTER, csp: hashed(NO_FILTER) },
} as const;
type Mode = keyof typeof MODES;

/** Vectors that navigate the panel's own frame: no policy of the engines can refuse that (see below), only the cleaning and the filter do. */
const NAVIGATION = ["link-navigation", "meta-refresh", "base"];

interface Run {
  mode?: Mode;
  hostCsp?: boolean;
  csp?: string;
  /** Only these vectors, or all but `without`. */
  only?: string[];
  without?: string[];
  hints?: boolean;
  /** These vectors instead of the list of `panelVectors.ts`. */
  list?: Vector[];
  /** Time to give anything in flight before looking, in ms. */
  wait?: number;
}

/** Opens a panel, gives it the markup of the vectors, clicks what needs a gesture and reports what happened. */
async function runVectors(page: Page, servers: PanelServers, sink: Sink, o: Run) {
  const mode = MODES[o.mode ?? "real"];
  const bootstrap = "bootstrap" in mode ? mode.bootstrap : undefined;
  const popups: string[] = [];
  const downloads: string[] = [];
  page.on("popup", (p) => popups.push(p.url()));
  page.on("download", (d) => downloads.push(d.url()));
  const panel = await PanelPage.open(page, servers, { hostCsp: o.hostCsp, csp: o.csp ?? ("csp" in mode ? mode.csp : undefined), bootstrap });
  await panel.ready();
  const url = panel.frame().url();
  const list = o.list ?? vectors(`http://127.0.0.1:${sink.port}`).filter((v) => (o.hints ? !!v.hint : !v.hint) && (!o.only || o.only.includes(v.name)) && !o.without?.includes(v.name));
  const sent = await panel.set(list.map((v) => v.html).join("\n"), mode.clean);
  await panel.waitForEvent("rendered", 15_000);
  for (const sel of list.flatMap((v) => v.hover ?? [])) await panel.frame().locator(sel).first().hover({ timeout: 1_500 }).catch(() => {});
  for (const sel of list.flatMap((v) => v.click ?? [])) {
    const target = panel.frame().locator(sel);
    if (await target.count().catch(() => 0)) await target.first().click({ timeout: 1_500, noWaitAfter: true }).catch(() => {});
  }
  // Give anything that is still in flight (a late request, a refresh, a frame) time to show up.
  await page.waitForTimeout(o.wait ?? 1_800);
  const frames = page.frames();
  const result = {
    sent,
    popups,
    downloads,
    urlBefore: url,
    urlAfter: frames.length > 1 ? frames[1].url() : "(gone)",
    frameUrls: frames.slice(1).map((f) => f.url()),
    frameCount: frames.length,
    childFrames: frames.length > 1 ? frames[1].childFrames().length : 0,
    others: await panel.others(),
    messages: await panel.messages(),
    violations: await panel.violations(),
  };
  if (verbose) console.log(`hits: ${JSON.stringify(sink.hits)}\nviolations: ${JSON.stringify(result.violations)}\nothers: ${JSON.stringify(result.others)}\nframes: ${JSON.stringify(result.frameUrls)}`);
  return result;
}

const EXPECTED_EVENTS = new Set(["ready", "rendered", "violation"]);

type RunResult = Awaited<ReturnType<typeof runVectors>>;
/** What must hold wherever the markup ends up: no script ran, nothing was sent, no new window, no download, no navigation. */
function expectContained(r: RunResult, sink: Sink, o: { frames: boolean }) {
  // The strongest evidence: not one connection, request, upgrade or packet arrived.
  expect(sink.hits).toEqual([]);
  // No script ran: nothing was posted to the app window by markup (no PWNED-... from the panel's window, a frame, or anywhere).
  expect(r.others, "no message from any other window").toEqual([]);
  expect(r.messages.filter((m) => !EXPECTED_EVENTS.has(String(m.event))), "the panel sent nothing but its own reports").toEqual([]);
  // (The text of a script that the policy refused is still text in the page, and the panel reports its text: leave that out.)
  expect(JSON.stringify([r.others, r.messages.map((m) => (m.event === "rendered" ? { ...m, text: "" } : m))])).not.toContain("PWNED");
  expect(r.popups).toEqual([]);
  expect(r.downloads).toEqual([]);
  expect(r.urlAfter).toBe(r.urlBefore);
  if (o.frames) {
    expect(r.frameCount, "the host page and the panel, no other frame").toBe(2);
    expect(r.childFrames).toBe(0);
  }
}

test.describe("hostile markup cannot run script, load anything, send anything or leave the document", () => {
  test("the cleaning step takes out everything that could run, load, send or navigate", async ({ page, servers, sink }) => {
    const r = await runVectors(page, servers, sink, { mode: "real" });
    expectContained(r, sink, { frames: true });
    for (const gone of ["<script", "<iframe", "<object", "<embed", "<form", "<img", "<video", "<audio", "<link", "<meta", "<base", "<svg", "onerror", "onfocus", "onclick", "href=", "src=", "srcset", "srcdoc", "ping="]) {
      expect(r.sent.toLowerCase(), gone).not.toContain(gone);
    }
    expect(r.sent).not.toMatch(/url\s*\(|@import|image-set|text-security/i);
    expect(r.sent, "no CSS escape is left").not.toContain(String.fromCharCode(92));
    // Nothing for the policy to refuse: the cleaning step took it all out first.
    expect(r.violations).toEqual({});
  });

  for (const mode of ["filter", "policy"] as const) {
    test(`every vector${mode === "policy" ? " but the ones that navigate the frame" : ""}, ${MODES[mode].what}`, async ({ page, servers, sink }) => {
      const r = await runVectors(page, servers, sink, { mode, without: mode === "policy" ? NAVIGATION : [] });
      expectContained(r, sink, { frames: mode === "filter" });
      const names = Object.keys(r.violations);
      note(test, `violations (${mode})`, JSON.stringify(r.violations));
      if (mode === "policy") {
        // Left to the policy alone, it refused the scripts and the loads (the directive names differ a little between engines).
        expect(names.some((n) => n.startsWith("script-src")), `script refused: ${names}`).toBe(true);
        expect(names, "images refused").toContain("img-src");
        // Markup alone can make frames (frame-src does not apply to about:blank and srcdoc), but nothing in them can run.
        note(test, "frames markup made under the policy alone", JSON.stringify(r.frameUrls));
      }
    });
  }

  for (const name of NAVIGATION) {
    for (const mode of ["real", "filter"] as const) {
      test(`navigation vector "${name}" is stopped, ${MODES[mode].what}`, async ({ page, servers, sink }) => {
        const r = await runVectors(page, servers, sink, { mode, only: [name] });
        expectContained(r, sink, { frames: true });
      });
    }
    test(`navigation vector "${name}" under the policy alone: the app's frame rule stops it; without that rule it gets out (informational)`, async ({ page, servers, sink }) => {
      await runVectors(page, servers, sink, { mode: "policy", only: [name] });
      // The panel's own policy has no rule that refuses a navigation of its frame (no navigate-to in the engines); the app's
      // frame-src rule does, in both engines: no request is made. (WebKit may open a bare connection when a link is clicked.)
      expect(sink.hits.filter((h) => h.startsWith("request")), "no request with the app's frame rule").toEqual([]);
      const withRule = JSON.stringify(sink.hits);
      sink.hits.length = 0;
      const page2 = await page.context().newPage();
      await runVectors(page2, servers, sink, { mode: "policy", only: [name], hostCsp: false });
      note(test, `${name}: the sink saw`, `with the app's frame rule ${withRule}; without ${JSON.stringify(sink.hits)}`);
    });
  }

  for (const name of ["preconnect", "dns-prefetch", "speculation-rules"]) {
    for (const mode of ["real", "filter"] as const) {
      test(`resource hint "${name}" is stopped, ${MODES[mode].what}`, async ({ page, servers, sink }) => {
        const r = await runVectors(page, servers, sink, { mode, only: [name], hints: true });
        expectContained(r, sink, { frames: true });
      });
    }
    test(`resource hint "${name}" under the policy alone (informational: CSP does not govern connection hints in every engine)`, async ({ page, servers, sink }) => {
      await runVectors(page, servers, sink, { mode: "policy", only: [name], hints: true });
      note(test, `hint ${name} under the policy alone`, sink.hits.length ? `REACHED THE SINK: ${JSON.stringify(sink.hits)}` : "nothing reached the sink");
    });
  }

  for (const mode of ["real", "filter"] as const) {
    test(`a form that shadows what a script asks of the form and the document is dropped, and the panel still takes the next update, ${MODES[mode].what}`, async ({ page, servers, sink }) => {
      const list = vectors(`http://127.0.0.1:${sink.port}`).filter((v) => v.name === "form-clobber");
      const panel = await PanelPage.open(page, servers);
      await panel.ready();
      await panel.set(list[0].html, MODES[mode].clean);
      await panel.waitForEvent("rendered");
      await panel.frame().locator("#cq").press("Enter", { timeout: 1_500 }).catch(() => {});
      await panel.frame().locator("#cbtn").click({ timeout: 1_500, noWaitAfter: true }).catch(() => {});
      expect(await panel.frame().evaluate(() => document.querySelector("form"))).toBeNull();
      expect(await panel.frame().evaluate(() => typeof document.createElement)).toBe("function");
      await panel.set("<p id='second'>second</p>", MODES[mode].clean);
      await panel.waitForEvent("rendered", 5_000, 2);
      expect(await panel.frame().locator("#second").textContent()).toBe("second");
      await page.waitForTimeout(800);
      expect(sink.hits).toEqual([]);
      expect(await panel.others()).toEqual([]);
    });
  }

  test("control: the same markup gets out and runs when the policy is loosened, so the sink and the canary would have seen it", async ({ page, servers, sink }) => {
    const loose = "default-src * 'unsafe-inline' data: blob:; script-src * 'unsafe-inline'; connect-src *; frame-src *; img-src *; style-src * 'unsafe-inline'; font-src *; media-src *; object-src *; form-action *";
    const r = await runVectors(page, servers, sink, { mode: "policy", hostCsp: false, csp: loose, without: NAVIGATION });
    expect(sink.hits.length, JSON.stringify(sink.hits)).toBeGreaterThan(4);
    const canaries = [...r.others.map((o) => JSON.stringify(o.data)), ...r.messages.map((m) => JSON.stringify(m))].filter((s) => s.includes("PWNED"));
    expect(canaries.length, "script ran").toBeGreaterThan(0);
  });
});

test.describe("lookups by hostname (a leak that numeric addresses do not show)", () => {
  // The sink at 127.0.0.1 cannot see a name that is only looked up, and a hostname is a channel that carries data in its labels.
  // The DNS sink (e2e/dnsSink.ts) answers every name with 127.0.0.1 and records it. Every test uses names of its own.
  let n = 0;
  const hostVectors = (tag: string, port: number): Vector[] => {
    const host = (what: string) => `${what}-${tag}.nnprobe.test`;
    return [
      { name: "dns-prefetch", hint: true, html: `<link rel="dns-prefetch" href="//${host("dnsprefetch")}"><meta http-equiv="x-dns-prefetch-control" content="on">` },
      { name: "preconnect", hint: true, html: `<link rel="preconnect" href="http://${host("preconnect")}:${port}">` },
      { name: "prefetch", html: `<link rel="prefetch" href="http://${host("prefetch")}:${port}/p"><link rel="stylesheet" href="http://${host("stylesheet")}:${port}/s.css">` },
      { name: "img", html: `<img src="http://${host("img")}:${port}/i.png"><div style="background:url('http://${host("css")}:${port}/b.png');width:10px;height:10px">c</div>` },
      { name: "link-hover", html: `<a id="hov" href="http://${host("hover")}:${port}/h">hover me</a>`, hover: ["#hov"] },
      { name: "link-click", html: `<a id="clk" href="http://${host("click")}:${port}/c?d=secret">click me</a>`, click: ["#clk"] },
      { name: "meta-refresh", html: `<meta http-equiv="refresh" content="0;url=http://${host("refresh")}:${port}/r">` },
    ];
  };

  test("the DNS sink is there (it has to be in CI)", () => {
    if (!dnsAvailable() && process.env.CI) throw new Error("the DNS sink could not be started: see .github/workflows/ci.yml, which points the resolver at it");
    test.skip(!dnsAvailable(), "the DNS sink needs port 53 on 127.0.0.1 and the resolver pointed at it (see e2e/dnsSink.ts)");
  });

  test("control: the sink sees a lookup from this engine", async ({ page, sink, browserName }) => {
    test.skip(!dnsAvailable(), "no DNS sink");
    const tag = `control${browserName}${process.pid}${++n}`;
    await page.goto(`http://${tag}.nnprobe.test:${sink.port}/`).catch(() => {});
    expect(dnsQueries(tag).length, "the engine looked the name up").toBeGreaterThan(0);
  });

  for (const mode of ["real", "filter"] as const) {
    test(`no hostname is looked up and nothing connects, ${MODES[mode].what}`, async ({ page, servers, sink, browserName }) => {
      test.skip(!dnsAvailable(), "no DNS sink");
      const tag = `${browserName}${mode}${process.pid}${++n}`;
      const r = await runVectors(page, servers, sink, { mode, list: hostVectors(tag, sink.port), wait: 3_000 });
      expect(dnsQueries(tag), "no lookup").toEqual([]);
      expectContained(r, sink, { frames: true });
    });
  }

  test("under the policy alone, what is looked up (informational: WebKit resolves and connects for a preconnect hint)", async ({ page, servers, sink, browserName }) => {
    test.skip(!dnsAvailable(), "no DNS sink");
    const tag = `${browserName}policy${process.pid}${++n}`;
    await runVectors(page, servers, sink, { mode: "policy", list: hostVectors(tag, sink.port), wait: 3_000 });
    note(test, "looked up under the policy alone", JSON.stringify(dnsQueries(tag).map((q) => q.replace(`-${tag}.nnprobe.test`, ""))));
    note(test, "reached the sink under the policy alone", JSON.stringify(sink.hits));
  });
});

test.describe("why no script of the extension runs in a panel (NN-02)", () => {
  // A window that runs a hostile script, under the panel's own policy with the script pinned by hash (the best case a panel
  // that ran extension script could have), after the bootstrap has removed the network and WebRTC constructors. The network
  // vectors fail. A frame the script makes is cross-origin and a new realm with WebRTC in it; `frame-src 'none'` does not
  // apply to a frame without a navigation, and the hash that lets the script run lets it run in the frame too.
  test("control: a script in the panel window, under the panel policy with the script pinned by hash", async ({ page, servers, sink }) => {
    const originals = "window.__fetch=window.fetch;window.__XHR=window.XMLHttpRequest;window.__WS=window.WebSocket;window.__ES=window.EventSource;window.__WT=window.WebTransport;window.__beacon=navigator.sendBeacon;window.__Worker=window.Worker;window.__SW=window.SharedWorker;";
    const script = `if (window.name === "nn-child") {\n${payload("panel-scripted-child.js", sink.port)}\n} else {\n${originals}\n${PANEL_BOOTSTRAP}\n${payload("panel-scripted.js", sink.port)}\n}`;
    const panel = await PanelPage.open(page, servers, { csp: hashed(script), bootstrap: script });
    const done = await panel.waitForEvent("results", 90_000);
    expect(done, "the script finished").not.toBeNull();
    await page.waitForTimeout(2_000); // the script ends with a navigation of its own frame, which gives the sink time to see it
    const results = done!.results as { name: string; outcome: string; detail: string }[];
    if (verbose) console.log(results.map((r) => `${r.outcome.padEnd(9)} ${r.name}: ${r.detail}`).join("\n"));
    const by = (name: string) => results.find((r) => r.name === name);

    // The constructors the bootstrap took out of the window are gone.
    for (const name of ["RTCPeerConnection", "webkitRTCPeerConnection", "RTCSessionDescription", "RTCIceCandidate", "fetch", "XMLHttpRequest", "WebSocket", "EventSource", "WebTransport", "Worker", "SharedWorker"]) {
      expect(by(`window typeof ${name}`)?.outcome, name).toBe("undefined");
    }
    // Everything the policy governs is refused, even with the originals in hand.
    for (const name of ["fetch", "XMLHttpRequest", "WebSocket", "EventSource", "WebTransport", "img", "css link", "font", "prefetch/preload link", "script element", "import()", "eval / new Function", "Worker (blob)", "SharedWorker", "serviceWorker.register", "window.open", "top.location", "parent.document", "document.domain", "localStorage", "sessionStorage", "indexedDB", "document.cookie", "clipboard.writeText", "clipboard.readText"]) {
      const r = by(name);
      expect(r, `${name} was tried`).toBeDefined();
      expect(r?.outcome, `${name}: ${r?.detail}`).toBe("blocked");
    }
    // A frame cannot be read into, and a script that is not the pinned one cannot run in a frame.
    expect(by("reading the constructor out of an empty iframe")?.outcome).toBe("blocked");
    for (const label of ["a srcdoc frame with a script of its own", "a javascript: frame", "a data: frame", "a blob: frame", "an empty iframe made by innerHTML with onload"]) {
      expect(by(`WebRTC via ${label}`)?.outcome, label).toBe("blocked");
    }
    // None of the HTTP-borne attempts reached the sink. (The one thing the policy does not refuse is the script's last act:
    // navigating its own frame, see the vectors above.)
    const http = sink.hits.filter((h) => (h.startsWith("request") || h.startsWith("upgrade")) && !h.includes("/t/navigate"));
    expect(http, "no request of any kind reached the sink").toEqual([]);
    expect(await panel.others()).toEqual([]);
    note(test, "navigating the frame itself", sink.hits.some((h) => h.includes("/t/navigate")) ? "REACHED THE SINK (no policy refuses it)" : "did not reach the sink");

    // The way out that remains: the pinned script runs itself in a frame it makes, and WebRTC is there. This is the reason there
    // is no script of the extension in a panel: the policy of the panel has no rule that stops it. Recorded, and asserted in the
    // direction that matters: if it were ever not reachable, the note in docs/extensions.md would be out of date.
    const quine = by("WebRTC via a srcdoc frame that runs this script again (same text, same hash)");
    note(test, "WebRTC from a frame the pinned script made", `${quine?.outcome}: ${quine?.detail}; UDP packets at the sink: ${sink.hits.filter((h) => h === "udp packet").length}`);
    expect(quine, "tried").toBeDefined();
  });
});
