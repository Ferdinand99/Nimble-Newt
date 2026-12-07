# Extensions: design

Status: design note and first implementation (version 1 of the API). Nothing here is a promise about a store or
an ecosystem; it is the smallest safe foundation that lets people add commands and text tools.

## Goals and non-goals

- Let someone add **commands, menu items and text operations** with a few lines of JavaScript.
- **Safe by construction.** An extension is data and sandboxed script. It never runs native code, never touches the
  file system or the network, and can only do what its manifest asked for and the user allowed.
- **Cheap when unused.** No extension code is loaded at start-up. Manifests are read after the first paint and an
  extension's script starts the first time one of its commands runs.
- Non-goals for v1: language servers, native plugins (DLL/dylib), access to files or processes, an open store. (Side panels came with 0.5, see **Panels**; their markup is the extension's, their script is not. A small curated catalogue came with 0.5, see **The catalogue**.)

## Threat model

Extensions are written by third parties and may be hostile or buggy. The protection layers, from the outside in:

1. **No native code.** The Rust side only parses manifests and reads files from the extension's own folder. Nothing in
   an extension package is ever executed by the OS. (This rules out Notepad++-style DLL plugins on purpose.)
2. **A sandboxed iframe with a Web Worker inside, per extension.** The extension's script does not run in the iframe's
   window at all. The iframe is `<iframe sandbox="allow-scripts" src=...>` without `allow-same-origin`, so it has an
   opaque origin: no access to the app's DOM, storage, cookies or Tauri IPC. It runs only our own bootstrap, which starts
   a **dedicated Web Worker** from a `blob:` URL (the worker bootstrap that defines `nimble`, followed by the
   extension's script) and passes the well-formed messages between the worker and the app on. The document is **served
   by the app from its own URI scheme (`nnext`)** with the header
   `Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; worker-src blob:`, and the same policy as a
   meta tag in the document (the two policies apply together, so both must allow the worker). Nothing else is opened:
   there is no `connect-src`, `frame-src` or `img-src`, and `worker-src` is only `blob:`. An iframe with an inline
   document would inherit the app's own CSP and its inline scripts would be blocked in a release build, and the app CSP
   deliberately does not allow `'unsafe-inline'` for scripts; it only lists the scheme in `frame-src`.
   **The CSP is the primary barrier.** The sandbox policy is enforced from parsing on and cannot be removed by script,
   and a worker inherits it: `fetch`, XHR, WebSocket, EventSource, WebTransport, `importScripts`, `import()` and
   workers from any other URL are all refused, so the code has no way out except `postMessage` to the host. Both
   WebView2 (Chromium) and WKWebView (WebKit) enforce `sandbox` and CSP. The scheme only serves documents the app
   itself staged a moment before, under unguessable ids; everything else is a 404.
   **Defence in depth in the worker.** Before the extension's script runs, the worker bootstrap removes `fetch`,
   `XMLHttpRequest`, `WebSocket`, `EventSource`, `WebTransport`, `importScripts`, `Worker`, `SharedWorker` and
   `navigator.sendBeacon` from the worker's global and its prototype chain (they become non-configurable getters that
   return `undefined`), so the script has no reference to them. `import()` is syntax and cannot be removed, so the
   policy alone refuses it. A worker that the extension managed to create anyway would be **confined**: it can exist,
   but it inherits the same policy and has no WebRTC. Nothing depends on the lockdown alone: the end-to-end check also
   runs without it, and the sink still sees nothing.
   **Why a worker (NN-02).** Content Security Policy does not govern WebRTC, and the webview does not let the app
   switch it off. In a window, a script can always get `RTCPeerConnection` back from a fresh child frame, so an
   extension with `editor.read` could have sent text out through ICE/STUN/TURN traffic. A worker has **no WebRTC**
   (`RTCPeerConnection` only exists in `Window`; `RTCDataChannel` exists but cannot be constructed), **no DOM** and
   cannot create frames, so there is no child frame to recover the constructors from. This was checked in Chromium and
   WebKit with a hostile extension and a listener on 127.0.0.1: nothing arrived (see the end-to-end check below).
   **The extension shares the worker with our bootstrap**, so it can listen to every message, answer early, forge
   messages and loop. Nothing relies on its good behaviour: the iframe passes on only a well-formed request, reply,
   `ready` or `error` event (everything else the worker sends, including a forged `timeout`, `worker-failed`,
   `unresponsive`, `hold` or pong, is dropped), the app validates every message again and counts every one against the
   rate limit, and the iframe stops a worker that does not answer its heartbeat (see **Limits**).
   **What an extension can use.** Extension code has no `window` or `document`, because it runs in a worker. The
   language and the usual worker globals are there: `setTimeout`/`setInterval`, `Promise`, `JSON`, `TextEncoder`,
   `URL`, `crypto.getRandomValues` and so on. The network APIs listed above are not.
   **Browser versions.** The app runs on the system webview: Microsoft Edge WebView2 on Windows 10/11 (the evergreen
   runtime; the repository pins no minimum) and WKWebView on macOS 11 or later (`minimumSystemVersion` 11.0). The design
   needs blob workers and the CSP directive `worker-src`. A webview without `worker-src` falls back to `child-src`, then
   to `script-src`, which does not allow `blob:`, so the worker does not start and the extension fails to start with an
   error; it does not run unconfined. Which WebView2 and WKWebView versions have been tried by hand is not recorded
   here (the end-to-end check runs Playwright's Chromium 148 and WebKit 26.4).
   **Panels** are a second kind of sandbox document, for markup (see **Panels**). No script of the extension runs in them, so
   the way out that the worker closed (WebRTC from a child frame) is not reopened.
3. **A small message API with permissions.** The host answers only messages from that iframe's window, validates every
   argument and checks the call against the permissions in the manifest *and* the user's consent. Unknown methods fail.
4. **Limits.** Script size (1 MB), manifest size (16 KB), package size (5 MB, 200 files), message size (4 MB), a call
   rate (200 messages/s from the sandbox, of any kind, not only calls) and two clocks that really stop a runaway
   script, because they end with `worker.terminate()`, which stops even `while (true) {}` at once:
   - **A timeout for command handlers (10 s).** The iframe owns the clock. The app keeps its own, 2 s longer clock as a
     backstop in case the iframe never reports. Both stand still while a dialog drawn by the app for `ui.prompt` or
     `ui.pick` waits for the user.
   - **A heartbeat.** The command clock cannot see a script that answers its command early (the extension can read
     the command's id from its own message listener) and then loops, nor a loop at the top level, nor one left behind
     by a command that finished. So every 2 s the iframe pings the worker with a fresh random nonce, the worker
     bootstrap answers from a listener registered before the extension's script is parsed, and a ping that is still
     unanswered after 5 s (plus a grace of 250 ms) gets the worker terminated and the app told. A stuck worker does
     not read its queue, so the extension cannot answer for it, and the nonce is new for every ping, so a pong it has
     seen is no use for the next one. The result: a script that blocks the worker is stopped within about 8 seconds,
     wherever it blocks, and a long but legitimate synchronous step of up to about 5 s is left alone (steps should be
     asynchronous anyway). The heartbeat does not pause for dialogs: a worker that waits for the app is idle and
     answers.
   - Not covered: a script that keeps the worker responsive but busy (for example a loop that yields with
     `setTimeout`) or that uses a lot of memory. That is CPU and memory use, out of scope here; the user can disable the
     extension.

   Two more limits are enforced by the host, not by the extension's good manners:
   - **Storage writes (NN-05).** Every `storage.set` and `storage.remove` that changes the store rewrites (and syncs) the
     whole store file, up to 1 MB, so a count alone would still allow about 3 MB per second. The Rust side
     applies two sliding windows per extension together: at most 30 writes in any 10 seconds, and at most 8 MB
     actually written in any minute (the size of the file written counts, so a full 1 MB store can be rewritten about
     eight times a minute; a small store many more times). The worst case is about 11 GB a day of disk traffic, not a
     quota for normal use. Reads are not limited. A refused write fails with an error the extension can catch ("too
     many storage writes ..." or "storage write budget used up ..."); the extension is not stopped. Only writes that
     really happen are counted: a value refused for its size, a bad key or a `remove` of a key that is not there uses
     no budget. The log is kept in the backend per extension id, so restarting the extension does not reset it.
   - **Acting on the user's behalf only inside a command (NN-05).** All of `ui.*`, `editor.*` (reads and writes) and
     `clipboard.writeText` are answered only while a command of that extension, started through the app, is running.
     A call from a timer or a leftover promise *between commands* gets the error "ui calls are only allowed while a
     command of this extension is running" (or `editor`, `clipboard`), and nothing happens: no text appears on screen,
     the document and the clipboard are not touched and not read. v1 has no event handlers, so there is no other
     moment at which the API is legitimately called; if events are added later they will need their own rule. The
     host cannot tell *which* call belongs to the running command (a worker has no call context), so while a command
     runs, its own timers are served too; three limits narrow that: only one dialog (`ui.prompt` or `ui.pick`) of an
     extension can be open at a time, a command run may show at most 10 `ui.message` toasts, and while a dialog of the
     extension is open its document and clipboard writes (`editor.replaceSelection`, `insertText`, `replaceAll`,
     `clipboard.writeText`) are refused. The last one matters because the command clocks stand still while a dialog
     waits for the user, so without it the window would last as long as the dialog stays open. `storage.*` and
     `commands.register` are not gated: they change nothing the user sees and storage has the limits above. Note for
     authors: a `setTimeout` that fires after the command has returned can no longer show a toast or edit the text.

   A misbehaving extension is terminated (its iframe is destroyed) and disabled until the user turns it back on.
5. **User consent.** Installing shows the requested permissions in plain language; the user can disable or remove an
   extension at any time (Extensions… in the command palette).

What this does **not** protect against: an extension that does something unwanted *with the permissions it was
given* (for example rewriting the document it was asked to edit). Permissions are therefore narrow and named.
Browser side channels (timing, CPU use) are out of scope; the timeout and the kill switch limit the damage.

### Checking the sandbox

- `npm run test:sandbox` (Playwright, in `e2e/`) loads the real sandbox document in Chromium and WebKit, served with the
  real CSP header and in an iframe with an opaque origin, and runs a hostile extension in it: `fetch` (also `keepalive`
  and `no-cors`), XHR, WebSocket, EventSource, WebTransport, `importScripts`, `import()`, workers (also nested),
  `sendBeacon` and WebRTC. A listener on 127.0.0.1 (TCP and UDP) must see nothing, with the lockdown and also without it
  (the policy alone), and a control run with a looser policy must get through, so the test cannot pass by accident. It
  also checks that the network APIs are `undefined` for the extension, that `terminate()` ends an endless loop, that a
  script which answers its command early and then loops, loops at the top level, or loops after a finished command is
  terminated by the heartbeat and the app told, that a step of 1.2 s that blocks the worker is left alone, that forged
  messages do nothing, and that the three built-in extensions still work. It runs in CI as its own job.
- `e2e/panel.spec.ts` (same job) does the same for panels, with hostile **markup** and the real panel document, and a control that shows
  the reason there is no script in a panel window. See **Panels** and `e2e/README.md`.
- `examples/nn02-check` is an extension to install in the real app on macOS and Windows, which the automated check
  cannot cover (the `nnext` scheme in WKWebView and WebView2). It shows green when everything is blocked. See its README.

## Package format

An extension is a folder (or a `.nnext` file, which is a zip of that folder) with a `manifest.json` and a script:

```
hello/
  manifest.json
  main.js
```

```json
{
  "id": "com.example.hello",
  "name": "Hello",
  "version": "1.0.0",
  "description": "Says hello.",
  "author": "Ada Lovelace",
  "minAppVersion": "0.2.0",
  "main": "main.js",
  "permissions": ["editor.read", "ui", "ui.panel"],
  "contributes": {
    "commands": [{ "id": "sayHi", "title": "Say hi", "shortcut": "CmdOrCtrl+Alt+H" }],
    "menus": [{ "command": "sayHi", "menu": "tools" }],
    "panels": [{ "id": "main", "title": "Hello" }]
  }
}
```

Rules (checked by the Rust validator, with tests): `id` is reverse-DNS style, `^[a-z0-9]+(\.[a-z0-9-]+)+$`, at most 64
characters; `version` is semver; `main` is a plain file name in the folder; `permissions` come from the list below; command
ids are local (`sayHi`) and become `ext:<id>:<command>` in the app; titles are 1-60 characters; menus are `tools` or
`edit`; at most 50 commands; at most 4 panels, with ids by the same rule as commands and titles of 1-60 characters, and an
extension that declares panels must ask for `ui.panel`. Unknown manifest fields are rejected.

## Permissions (v1)

| Permission | Allows |
|---|---|
| `editor.read` | read the text, the selection, the language and the file name of the active tab (only while one of its commands runs) |
| `editor.write` | replace the selection or the whole text, insert text (one undoable change each; only while one of its commands runs) |
| `ui` | show a message (toast), ask for a line of text or a choice with a host-drawn dialog (only while one of its commands runs) |
| `ui.panel` | show a side panel with HTML and CSS of its own, in a sandboxed frame that runs no script of the extension, and be told what the user clicks or types in it (see **Panels**) |
| `clipboard.write` | put text on the clipboard (only while one of its commands runs) |
| `storage` | a small key-value store of its own (64 KB per key, 1 MB total; at most 30 writes per 10 seconds and 8 MB written per minute) |

There is deliberately no permission for files, network, processes, other extensions or app settings. Adding one later
needs a design of its own.

## The API inside the sandbox

A global `nimble` object, every call returns a promise:

```js
nimble.commands.register("sayHi", async () => {
  const sel = await nimble.editor.getSelection();          // { text, ranges: [{ from, to }] }
  await nimble.ui.message(`You selected ${sel.text.length} characters`);
});
nimble.editor.getText(); nimble.editor.getLanguage(); nimble.editor.getFileName();
nimble.editor.replaceSelection(text); nimble.editor.replaceAll(text); nimble.editor.insertText(text);
nimble.ui.message(text, kind?); nimble.ui.prompt({ title, placeholder, value }); nimble.ui.pick({ title, items });
nimble.clipboard.writeText(text);
nimble.panel.setContent(html); nimble.panel.onEvent(async (ev) => { /* ev: { type, panel, action, value, locale } */ });
nimble.storage.get(key); nimble.storage.set(key, value); nimble.storage.remove(key);
```

Wire format (app <-> sandbox, `postMessage`, JSON only): `{ id, method, params }` requests and `{ id, result | error }`
replies; the app starts a command with `{ id, method: "command.run", params: { command, context } }`. The iframe passes
these between the app and the worker on if they are well-formed (error text is cut to 300 characters), and the app
validates every message. Besides these there are a few
messages between the iframe and the app: `{ event: "ready" }`, `{ event: "error", message }`,
`{ event: "worker-failed", message }` (the worker could not start or its script does not parse),
`{ event: "timeout", id }` (the iframe terminated the worker because a command ran too long),
`{ event: "unresponsive" }` (the iframe terminated the worker because it did not answer its heartbeat) and, from the
app, `{ control: "hold" | "release" }` to pause and resume the command clock. Only `ready` and `error` events, requests
and replies can come from the worker; the iframe drops anything else it sends (see the threat model). The bootstrap
scripts (src/ext/bootstrap.ts) are the only code of ours in the sandbox: the iframe bootstrap relays and keeps the
clocks, the worker bootstrap answers the heartbeat, removes the network APIs and defines the frozen `nimble` object.

## Lifecycle

1. At start-up (after the first paint) the app lists installed extensions and reads their manifests. Their commands appear
   in the palette and menus; the scripts are **not** loaded.
2. The first time one of its commands runs, the host stages the sandbox document (with the script inside), creates the
   iframe, which starts the worker, and waits for the script to register its handlers (timeout 5 s), then runs the command.
3. If the worker fails to start or to parse, is too slow, or stops answering its heartbeat (the worker is terminated), the
   iframe is destroyed and the extension is disabled with a message.
4. Disabling or removing an extension destroys its iframe immediately and removes its commands from the palette.

## Panels

A panel is HTML and CSS from an extension, shown in the right side bar when the user opens it ("Word Count: Panel" in the
palette and the Tools menu; the header with the extension's name is drawn by the app, so a panel cannot pretend to be
something else). It needs the permission `ui.panel` and a `contributes.panels` entry in the manifest (at most 4; one can be open
at a time). Panels are never restored after a restart: the user opens one again, which starts the extension, and an extension
that is disabled or removed has no panel.

### No script of the extension runs in a panel

This is the central decision, and it is the NN-02 lesson applied to windows. A panel has to be a window, not a worker. A script in
a window can always create a child frame, and a frame made without a navigation (`document.createElement("iframe")`, `innerHTML`,
`srcdoc`, `about:blank`, `document.open()`) is **not** governed by `frame-src` or `child-src`: it is a new realm with its own
`RTCPeerConnection`, and CSP does not govern WebRTC. Removing the constructors from the panel's window does not help (the frame has
its own), and every way of making a frame would have to be found and closed one by one, which cannot be shown to be complete. The
check in `e2e/panel.spec.ts` ("why no script of the extension runs in a panel") runs a hostile script in a panel window under the panel's
own policy, with the constructors removed, and records what the engines do. So there is no script of the extension in the panel:

- The extension's code stays in its worker, which is the sandbox that has no DOM, no frames and no WebRTC. It builds the markup and hands
  it to the app with `nimble.panel.setContent(html)`.
- The panel's document runs one script, ours (`PANEL_BOOTSTRAP` in `src/ext/panelDoc.ts`), pinned by its hash in the policy. It shows
  the markup it is given, turns **real** clicks (`isTrusted`), typing and choices on elements marked `data-action="name"` into messages for
  the app, answers the app's heartbeat, passes on Escape and reports policy violations. A `<button data-action="refresh">` is a control;
  `data-value` is sent as its value; text fields send their text (once the user pauses), checkboxes, radios, selects, ranges, colours and dates send
  their choice.
- The app passes such an event to the extension's handler (`nimble.panel.onEvent`), and the handler calls `setContent` again to redraw.
  Redrawing replaces the markup, so focus and a half-typed value in a field are lost: authors should redraw on clicks and choices, not on every key.

### The layers, from the markup in

1. **The app cleans the markup** (DOMPurify, `src/ext/panelSanitize.ts`) before it leaves the app window: no script, frames, objects,
   forms, images, media, SVG, `<meta>`, `<link>`, `<base>` or `<template>`; no attribute that carries a URL (`href`, `src`, `srcset`, `action`,
   `formaction`, `ping`, `target`, `poster`, `data`, ...); no CSS escapes (a backslash: `u\rl(`, `\75 rl(` and `@\69mport` would hide a function name from a pattern) and no `url()`, `@import`, `image-set()`,
   `image()`, `src()` or `-webkit-text-security` in CSS (renamed, so a text field cannot be made to look like a password field); no `rel` or `autocomplete`; inputs only
   of harmless types (password, file, hidden and the like become plain text fields); at most 5000 elements, nested at most 64 deep; at most 256 KB sent, and at most 256K
   characters once cleaned (cleaning can make markup longer: `&` becomes `&amp;`), and a refusal is an error the extension's `setContent` call gets. `data-*`, `aria-*`, classes, `style`
   attributes and `<style>` elements stay.
2. **The panel filters it again** (the `filtered` function of the bootstrap), independently of the first: it parses the markup once in an
   inert template, removes the same elements and URL attributes and event handlers, takes the same things out of CSS, and puts the very nodes it checked in the
   page. A click on a link is cancelled. It reads nothing from the markup by its own name: forms are dropped by what they are (`instanceof`), and the
   prototype getters and methods it uses are taken before any markup exists, so a `<form name="createElement">` with controls named `localName` and `attributes`
   (which shadow those properties on the form and the document) cannot disable it, and a test shows the next update still renders.
   For CSS the policy is the barrier in any case: the escapes and functions above are also refused by `img-src`, `font-src` and `style-src`, which
   `e2e/panel.spec.ts` shows with the escaped spellings and about forty CSS routes (`filter`, `mask`, `clip-path`, `border-image`, `shape-outside`, `offset-path`,
   `image-set`, `cross-fade`, `@counter-style`, custom properties, `@font-face`, `@import`, `cursor`, `list-style-image`, SVG `feImage`).
3. **The policy of the panel document** (header from the app's URI scheme and a meta tag; `PANEL_CSP`, kept equal in Rust and TypeScript by a
   test, and the hash checked against the script by another):
   `default-src 'none'; script-src 'sha256-...'; style-src 'unsafe-inline'; connect-src 'none'; img-src 'none'; font-src 'none'; media-src 'none'; object-src 'none';
   manifest-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; form-action 'none'; base-uri 'none'`.
   Everything that loads or sends is `'none'`, spelled out so that nobody has to know the fallback chain; the one script is pinned by hash,
   so inline handlers, `javascript:` URLs, `eval` and any `<script>` in the markup are refused; only inline styles are allowed, which is what makes
   the markup styleable. Images are `'none'` (a panel draws with CSS and text; inline SVG is cleaned away), which also removes `data:` images.
4. **The iframe** is `sandbox="allow-scripts"` and nothing else: an opaque origin (no app DOM, storage, cookies or Tauri IPC), no forms, popups, top
   navigation, modals, downloads or pointer lock. `allow-scripts` is there for our own script only.
5. **The bootstrap defuses the window** as defence in depth (the network and WebRTC constructors are removed). No other script runs
   there, so this is never reached.

What the panel's own policy cannot refuse in WebView2 or WKWebView is a **navigation of the panel's own frame** (a link the user clicks,
`<meta http-equiv="refresh">`): there is no `navigate-to` in either engine. That one is stopped by layers 1 and 2 (no `href`, no `<meta>`, a click on a
link is cancelled) and, if both failed, by **the app's own `frame-src` rule** (the app's policy lists only the scheme that serves staged documents):
Chromium refuses the navigation, WebKit makes no request (it may open a bare TCP connection to the target when a link is clicked). Without that rule
the navigation reaches the server in both engines, which `e2e/panel.spec.ts` shows. The rule is the app's `frame-src` in `src-tauri/tauri.conf.json`: it allows every
staged document, not only the panel's own (a link to another staged document would navigate the frame), which is harmless because the ids of staged documents are
random per run and nothing in a panel can learn them; the e2e harness reads the rule from that file and a test pins its value, so loosening it is noticed. Connection hints are the same kind of gap: under the policy alone,
WebKit **looks up the hostname and opens a TCP connection** for `<link rel="preconnect">` without any user action (a DNS sink in the e2e harness sees the name, which can
carry data in its labels; nothing for `dns-prefetch`, links, refreshes or speculation rules, and Chromium nothing), and layers 1 and 2 remove `<link>`, `<meta>`
and `rel` before that: on the real path and on the panel's filter alone, no engine looks up anything. So "the policy alone holds" is true for everything that runs script, loads, frames or sends, and is not claimed for those;
the tests say which layer stops each vector instead of rounding it up.

### The result of the check that decided it

`e2e/panel.spec.ts` ("why no script of the extension runs in a panel") gives a hostile script the best case a scripted panel could have: it runs
in the panel window, pinned by hash under the panel's own policy, after the bootstrap removed the network and WebRTC constructors. Results, Chromium
and WebKit alike: `fetch`, XHR, WebSocket, EventSource, WebTransport, beacons, images, CSS, fonts, `<link>` preload and prefetch, script elements,
`import()`, `eval`, workers, shared workers, service workers, `window.open`, `top.location`, `parent.document`, `document.domain`, `localStorage`,
`sessionStorage`, `indexedDB`, cookies and the clipboard are all refused, and the frames it makes are cross-origin (the window cannot read into them).
A frame with a script of its own, a `javascript:`, `data:` or `blob:` frame and an inline handler are refused too, because the frame inherits the policy.
**But a frame made with `srcdoc` that contains the same script text is allowed to run it** (same text, same hash; a nonce would do the same, since a
script can read its own), and in that frame `RTCPeerConnection` exists. The script hands its secret to the frame with `postMessage`, and the frame
sends it out over ICE/STUN: the sink on 127.0.0.1 counted UDP packets in both engines. CSP does not govern WebRTC and `frame-src` does not apply to a
`srcdoc` frame, so the panel's policy has no rule that stops it, and a hostile extension would also be free to try other ways of making a frame than the
ones a test can list. That is why a panel cannot run extension script, and why the panel's script is the app's own bootstrap and nothing else.

### How a panel acts for the user (NN-05)

A panel is not an extension and has no API: the only messages the app takes from it are the reports above, validated one by one, and a
message from any other window or any other shape is dropped. What an extension can do for the user from a panel is exactly what a command
can do, because a click in a panel starts a **run of the extension's panel handler like a command the user started**:

- `ui.*`, `editor.*`, `clipboard.*` and `panel.setContent` are answered only while a run (a command or a panel event) is in progress; a
  timer or a leftover promise between runs gets the NN-05 error.
- The run has the same clocks (10 s, the heartbeat), the same limit on dialogs and toasts, and the same permissions: a panel event can call
  `editor.getText` only if the extension has `editor.read`, and write only with `editor.write`.
- Opening the panel starts one such run (`type: "open"`) so the extension can fill it. Nothing else starts a run by itself: there is no
  "the document changed" event in this version.
- Only a real user action counts (`isTrusted`; there is no script in the panel that could fake one), and an action that arrives while the
  extension is busy, or less than 300 ms after the last one, is **dropped**, not queued. Actions are refused in the read view of a Markdown tab
  and in a large file, as commands are.

### Limits and lifecycle

- Markup: 256 KB and 5000 elements, 64 levels deep; at most 10 `setContent` calls a second per extension; a `value` of 1000 characters.
- Messages from the panel's document count against the same rate limit (200/s) as the worker's; a panel that floods the app is removed.
- The app pings the panel's document every 2 s; one that has not answered after 5 s is removed. (The extension's code cannot hang a panel, since
  it does not run there; what a hostile markup can still cost is rendering time, which is the same CPU-and-memory class of problem the worker
  section calls out of scope. Close the panel, or disable the extension.)
- The panel is destroyed when the sidebar is closed or shows something else, when the extension is disabled, removed, updated or stopped for
  misbehaving. The staged document is released with it.
- Keyboard and screen readers: the frame has an accessible name ("Extension: Panel"), the controls are the ordinary controls of the markup
  (the authors' `aria-*` stay), Tab goes in and out of the frame, focus moves into the panel when it opens, and Escape inside it returns to the editor.
  The panel follows the app's theme, language and text direction.

## Installation and updates

- Installed extensions live in `<app data>/extensions/<id>/`. The Rust side installs from a folder or a `.nnext` zip:
  it extracts into a temporary folder with strict limits (no `..`, no absolute paths, no symlinks, no more than 200 files,
  5 MB), validates the manifest, then moves it into place (replacing an older version of the same id).
- **What was reviewed is what is installed (NN-07).** Reviewing a package (`ext_inspect`) unpacks it into a temporary
  folder and returns the manifest together with a SHA-256 hash over the path and content of every file. The install
  unpacks the package again (it may have changed on disk since) and is refused unless both the manifest and the hash
  are exactly what the user was shown, so a script swapped between the review and the install is caught, not only a
  changed manifest. There is no trustworthy source of an *expected* hash for a package the user picked from disk (no
  store, no signature), so this is a check against change, not against a malicious author: whoever hands out the
  package still decides what it contains, and the consent dialog is the only judgement of that.
- **Installed files are checked when the extension starts (NN-07).** The hash of the installed package is written to
  `.install.json` in the extension's folder. To start an extension, the backend reads every file of the folder once,
  hashes what it read and compares that with the record (the two files the app keeps itself, `.storage.json` and
  `.install.json`, are not part of it); the script and the permissions that are used come from those same bytes, not
  from a second read or from the manifest read at start-up. The extension is refused if a file was changed, added or
  replaced by a link since the install; this includes a hand-edited `manifest.json` that adds permissions.
- **A missing record is refused, not rebuilt.** Extensions installed before 0.4.1 have no record; the first time the
  app lists or installs extensions it gives each of them a record of what is on disk (trust on first use), once, and
  creates the flag file `.install-records` in the extensions folder. The flag is a file of its own, not a field of
  `state.json`, so a damaged or missing `state.json`, or one rewritten by an older version (which drops fields it does
  not know), never starts the migration again. If a folder cannot be read at that moment because of an I/O error (a
  file that another program holds open, for example) the flag is not created and the next start tries again for the
  extensions that still have no record; a folder that cannot be hashed for a lasting reason (a link in it, nested
  too deeply, too large) gets no record and stays refused. After the flag exists, an extension without a record, or
  with a damaged one, is refused: deleting `.install.json` does not make a tampered folder trusted again. An extension folder copied into the
  extensions folder by hand after that is refused as well. The user fixes any refused extension by installing it
  again from its package. Packages may not contain a file or folder named `.storage.json` or `.install.json` in any
  letter case (the app keeps those itself; Windows and macOS file systems ignore case; only ASCII letters are
  folded, so a few non-ASCII letters that some file systems fold onto those names are not caught, which at worst lets
  an extension break its own storage file). Starting an extension finds `manifest.json` and the `main` script by their
  exact name, or else by the only name that differs in ASCII letter case, because install looks them up through the
  file system. Limit: the record and the
  flag live in the extensions folder, so something that can write the whole extensions folder (not just one
  extension's folder) can still rewrite both; this guards against corruption and against edits inside one extension.
- **Updates are manual** (install the newer package over the old one, from a file or with **Update** in the catalogue; the version must be higher). Consent is asked
  again when the new version requests more permissions.
- Built-in examples ship with the app (not on disk) and use the same sandbox and API.

## The catalogue

**Browse catalogue…** in the Extensions sheet opens a curated list of extensions. Besides the update check and the remote images of a Markdown
document that the user allowed, it is the app's only network access; it happens only when the user opens that list or presses Install, and it is designed so that a server (or
anyone between the app and the server) can add nothing to what the curator signed.

### What it is

The catalogue is the repository `Ferdinand99/Nimble-Newt-Extensions`. Contributors add `extensions/<id>/<version>/` with the
extension's sources (`src/`) and an `entry.json` (permissions, SHA-256 and size of the package); a pull request is reviewed by
the curator, and CI builds the package from the sources and checks every field of `entry.json` against it (schema, hash, size
limits, permissions against the manifest, a published version never changes). When a change reaches `main`, a workflow builds
the packages and `index.json`, signs the index with the catalogue's own minisign key (kept in a repository secret) and
publishes the result to the `catalog` branch of that repository. The app reads these files from there.

### What the app requests, and when

| When | Request (plain `GET`, HTTPS) |
|---|---|
| The user opens **Browse catalogue…** | `https://raw.githubusercontent.com/Ferdinand99/Nimble-Newt-Extensions/catalog/index.json` and `index.json.minisig` |
| The user presses **Install** or **Update** on an entry | the `.nnext` file of that entry, from the same folder |

Nothing else is ever requested: not at start-up, not in the background, not when the sheet is closed, and not for extensions
that are already installed. There are no cookies, no `Referer`, no query string, no body and no account. The only headers are
`Host`, `Accept` and a generic `User-Agent` (`Mozilla/5.0 (compatible)`: no app name, no version, no platform), so the server
sees an IP address and the fact that the files were asked for, like for any download, and nothing the app could add. The list
of installed extensions never leaves the computer. The host is fixed in the program (`CATALOG_BASE_URL` in
`crates/core/src/catalog.rs`), the page cannot choose it, and the requests are made by the backend: the webview does not fetch
anything from the catalogue, so `connect-src` in the page's policy has no entry for it (a test pins that).

Why `raw.githubusercontent.com` and not GitHub Pages: the Pages site of the account is served from a custom domain, and
`ferdinand99.github.io/...` answers with a redirect to it (over plain HTTP at the time of writing), which the app would refuse
by design; a file of a branch has one final address on a host that belongs to GitHub, and publishing is a push of a generated
branch, not a deployment. The branch is replaced on every publish, so it carries no history. Packages live in the same folder,
because a release asset would be served after a redirect to another host.

### How a download is checked

In this order, and nothing of the index is used before the signature has been checked (`crates/core/src/catalog.rs`):

1. **Sizes and time.** `index.json` at most 512 KB, `index.json.minisig` at most 2 KB, a package at most the size its entry
   states (and 5 MB); the limits hold whether or not the server sends `Content-Length`. Each request has a time limit (15 s for the
   index files, 60 s for a package).
2. **No redirects, one address.** Every address is checked against the fixed one (same scheme, host and port, a path inside the
   folder, no user name, query or fragment, written the way the URL parser would write it), and a redirect of any kind, to
   another host or not, is an error.
3. **Signature.** A minisign signature (the scheme of the update signatures: Ed25519 over the BLAKE2b-512 hash of the file, and a
   second signature over the trusted comment) with the catalogue's own key, whose public half is compiled into the app
   (`CATALOG_PUBLIC_KEY`). It is not the key that signs updates, so a leak of one does not open the other. The older non-prehashed
   form is refused. A missing, malformed or non-verifying signature, a tampered index or another key all end here.
4. **Version bound to the signature.** The trusted comment is `nn-catalog<TAB>index:<N><TAB>generated:<date>` and `index.json`
   says the same `indexVersion` and `generated`, so a signature cannot be paired with another index that merely has a higher number
   inside (the same idea as `requireSignedVersion` for updates).
5. **Anti-rollback.** `indexVersion` is the number of seconds since 1970 at the time of the build. The app keeps the highest it has
   verified **per key id** in `catalog-state.json` in its data folder and refuses an index with a lower number, so a stale or replayed
   copy of an older, correctly signed index (one that still lists a version that was withdrawn) cannot be served. The record is
   written after a successful check and never lowered; if it cannot be written the catalogue is not used. Per key id, because a new
   key (the recovery from a lost key: a new version of the app with the new public key) must not be blocked by what was seen under
   the old one. The only use of the computer's clock is the other direction: an `indexVersion` more than a day ahead of the clock is
   refused, so that a signed index with a huge number (a mistake of the maintainer, or a stolen key) cannot raise the record out of
   reach of every genuine index. Whether an index is *older* is never decided by the clock; a computer whose clock is more than a day
   behind sees an "invalid" catalogue until the clock is right.
6. **Entries.** Every entry is validated on its own (id, version, texts, licence, permissions, address, 64 hex digits, 1 byte to 5 MB), an id
   and version may be listed once, at most 300 entries. An entry that breaks a rule (the signature covers it, so it is the curator's
   mistake) is **left out and counted**: the sheet says how many entries were left out, and the rest of the catalogue works. A
   permission this version does not know, or a `minAppVersion` above the running app, does not invalidate the entry either: it is
   shown as unavailable and cannot be installed. The texts follow the rules for every manifest (see **Rules for texts and manifests**
   below); a word in a name or author that mixes the Latin, Cyrillic and Greek alphabets is marked in the list. **When the newest version of an
   extension is among the entries that were left out, the extension is shown as "Not available (failed checks)" with that version, and
   the older version is not offered in its place** (it may be the one the newer version fixes); the sheet also says how many entries were
   left out. Every entry has a **licence** (`license`: an SPDX expression such as `MIT` or `Apache-2.0 OR MIT`, which the catalogue's CI
   checks against the SPDX list); the editor checks its form (letters, digits, dots, dashes, plus signs, brackets, single spaces, at most 128
   characters; an entry without one is left out) and shows it in the list next to the author.
7. **The package** is downloaded only for an entry of the index that is open, named by id and version (the page never supplies an
   address), must be exactly the size and SHA-256 of its signed entry, and is then **reviewed by the same code as a package from a
   file** (`ext_inspect`: unpacking limits, manifest rules). Its manifest must say what the index says (id, version, permissions);
   one that asks for more is refused. The user then sees the usual review screen with the permissions and installs through
   `ext_install` with the review hash (NN-07), and the file is deleted afterwards. The installed files get their own record and
   are checked when the extension starts, as for every extension.

### Rules for texts and manifests

`check_text` (`crates/core/src/extensions.rs`) is the rule for every name, author, description and title, in a manifest from a file
and in the catalogue alike: the length in characters, no control characters (a new line only in a description), not blank, and no
**invisible or reordering characters** (`is_invisible`): the soft hyphen, the Hangul and Khmer fillers, the Mongolian vowel separator,
the zero-width space, the line and paragraph separators, the embeddings, overrides and isolates (U+202A to U+202E, U+2066 to U+2069),
the word joiner and the invisible operators (U+2060 to U+206F), the byte-order mark, the interlinear annotation marks and the language
tags. A name cannot read `txt.exe` behind a right-to-left override or hide text.

Text that needs them is **not** refused: the zero-width non-joiner and joiner (U+200C, U+200D: Persian, Indic scripts, emoji sequences),
the left-to-right and right-to-left marks (U+200E, U+200F), the Arabic letter mark (U+061C) and the Mongolian variation selectors
(U+180B to U+180D). The editor's own `fa.json` uses the non-joiner in hundreds of lines. They can only join or reorder the text next to them,
and look-alikes cannot be refused anyway (many names are not Latin), so a word that mixes Latin, Cyrillic or Greek letters is marked in the
catalogue's list and a reviewer of the catalogue looks at it.

**The stricter rule applies when an extension is installed, updated or reviewed, and in the catalogue, not to what is already
installed.** An installed extension is read with the rules it was installed under (`parse_manifest(.., false)` for listing and starting it),
so a rule that becomes stricter in a later version never makes an installed extension disappear from the list or stop working. A test
installs one with the characters the new rule refuses and checks that it still lists and starts, and that the same text is refused for an
install.

The catalogue repository checks every entry with the same rules before anything is merged (`tools/rules.mjs`, a port of
`validate_manifest` and `check_text`). The two sides agree because both run `crates/core/tests/data/catalogue-rules.json` (202 cases:
what the program answers) against their code; when a rule changes, change both and the cases (copy the file).

### What it does not protect against

- **The curator.** Whoever holds the signing key (and the repository) decides what the catalogue contains; the review screen and
  the sandbox are the only judgement on the extension itself. Contributions are reviewed before they are merged, but the app cannot
  tell a good extension from a bad one.
- **Freshness inside the window.** Anti-rollback stops an index older than one this computer has seen. A computer that has never
  seen a newer one can be served an older genuine index (a first run, or after the data folder is wiped). The index has no expiry date.
- **Availability.** Whoever can block the host can make the catalogue unavailable; it then says so and nothing else changes.
- **Key loss.** If the key is lost or must be replaced, apps with the old public key can no longer use the catalogue until they are
  updated to a version with the new one (as for the update key).

### Setting up the key (maintainer)

The program carries the real public key (key id `81AA62B95B920723`). A build whose key is not a usable minisign Ed25519 public key
says "The catalogue isn't set up in this build" and makes no request. To set up or replace the key:

1. Make an Ed25519 key pair with a password: `minisign -G -p catalog.pub -s catalog.key` (minisign 0.x), or
   `minisign -G -E -p catalog.pub -s catalog.key` with minisign 2.x, whose default SLH-DSA keys the app and the publish workflow do not
   read. The second line of `catalog.pub` must start with `RW`. Keep `catalog.key` and the password in a password manager; never commit
   them.
2. In the catalogue repository: commit `catalog.pub`. Create the GitHub **environment `catalog-signing`** (Settings, Environments; deployment
   branches: `main` only) and add the two secrets **`CATALOG_SIGNING_KEY`** (the whole contents of `catalog.key`, three lines) and
   **`CATALOG_SIGNING_KEY_PASSWORD`** to it, as *environment* secrets, not repository secrets (a repository secret is available to every
   branch). The workflow signs, then verifies the signature against `catalog.pub`, so a wrong secret is caught there and not by users.
3. Here: put the second line of `catalog.pub` (a string that starts with `RW`) into `CATALOG_PUBLIC_KEY` in
   `crates/core/src/catalog.rs`, and release a version of the app with it.
4. Run the **Publish** workflow of the catalogue repository (or push to its `main`). The first publish creates the `catalog` branch.
5. Settings of the catalogue repository (by hand): a branch protection rule or ruleset for `main` (pull request and the "Validate the
   catalogue" check required, no force pushes), and *Allow GitHub Actions to create and approve pull requests* off.

How the signing key is kept from code that was downloaded: the publish workflow has two jobs. `build` has no secrets and a read-only
token (`npm ci --ignore-scripts`, tests, validation, the site). `publish` has the environment's secrets and a token that can write the
`catalog` branch, runs no Node and no npm, installs a pinned minisign after checking its SHA-256, checks that the archive from `build`
is the one `build` hashed (that only guards the handoff: `build` produces both), checks every entry of the index against the `entry.json` of
the same commit with `jq` and `sha256sum` (id, version, name, description, author, licence, permissions, size and hash, and that the entries are
the newest three versions of what `extensions/` holds, which is what reviewers approved), signs, and pushes. It runs only for `main`. A pull request is checked with
the tools of its base branch. If the `catalog` branch exists but has no readable `published.json`, the publish and the pull request checks fail instead of starting the record
over (it is only started when there is no `catalog` branch, the first publish). The catalogue repository keeps `published.json` (every id, version and hash ever published, only
growing) so a withdrawn version cannot come back with other bytes, and a publish is refused when its commit does not come after the commit
of the last publish.

**After a publish.** `raw.githubusercontent.com` caches each file for about five minutes, not always the two files together, so
for a few minutes after a publish the app can see the new `index.json` with the old signature (or an older index than one it has
seen). Both are refused and nothing from them is used; the sheet then adds "If the catalogue was just updated, try again in a few
minutes". A pointer file with versioned names was considered and not built: it is a third request and would be cached just the same,
and the failure is safe and rare.

### Tests

- `crates/core/src/catalog.rs`: a valid index; a changed index; another key; a changed trusted comment; the version in the comment
  against the one in the index; an older index; no, malformed and legacy signatures; oversize files; every kind of bad entry
  and address (`..`, encoded dots, other host, port, scheme, query, fragment, user name); package size and hash; manifest against
  entry; the anti-rollback record. A signature made by the real `minisign` program is accepted (CI requires the program).
  The test key is made inside the tests (a minisign writer with BLAKE2b, checked against the RFC 7693 vector and against the real
  program); there is no key in the repository.
- `src-tauri/src/catalog.rs`: the whole path against a mock server on this computer (a different name, plain HTTP, resolved to
  127.0.0.1): open, download, review and install; the exact requests and headers; a tampered index, a wrong key, an unreadable
  or missing signature; an older index, also after a restart; oversize bodies with and without `Content-Length` and endless ones; a
  redirect to another host, which gets no request; a package with another hash, size or manifest; entries that are not in the open
  index; entries that need a newer app; timeouts, errors and no server; a build without a key makes no request.
- `crates/core/tests/catalog_rules.rs`: 202 manifests with the answer of the program, which the catalogue repository runs against its
  own rules (see above).
- Also in `crates/core/src/catalog.rs` and `src-tauri/src/catalog.rs`: a real legacy signature (minisign `-l`) is refused by the flag
  of `verify_index` and not by accident of its shape; the anti-rollback record per key id; the version cap; an entry that is left out;
  a stale download removed at start; a name that mixes alphabets.
- `crates/core/tests/catalog_package.rs`: a package built by the catalogue repository's tools installs (the two sides write and read
  the zip format independently).
- `src/ext/catalogue.test.ts`, `src/ui/catalogue.test.ts`: what the sheet shows and does, for every failure kind.
- The **real app** in CI (Windows, macOS, Linux; the "Extension self-test" step of `ci.yml`, a build with the `test-hooks` feature, never
  a release build): `scripts/catalog-selftest-server.mjs` serves a signed index and two packages from 127.0.0.1 with a key it makes
  itself, the app is told where it is through `NIMBLE_CATALOG_SELFTEST`, and the real backend opens the index, downloads, reviews and
  installs one entry, and refuses the entry whose package has the signed size and other bytes (so the SHA-256 is what refuses it). The requests the server saw must be exactly four
  plain `GET`s with only `Host`, `Accept` and `User-Agent`. The release binary is checked not to contain the hook.

## Decisions taken and open questions

Taken, with the safest option as the default (tell me if you want any of them changed):

- No network access for extensions in v1. Hosts allow-lists are a possible later permission (`net:host`).
- No open marketplace; people share `.nnext` files or folders, or install from the curated catalogue (see **The catalogue**: a plain
  signed index on GitHub, checked with minisign like the updates). The catalogue does not update extensions by itself: the user
  presses Update.
- Extensions cannot add keyboard shortcuts silently: a manifest shortcut is only proposed; it is active when it does not
  clash with an app shortcut and the user confirms it at install time. (v1 implements the proposal, not the remapping UI.)

Open, to decide before widening the API:

- Whether panels may run script of the extension. 0.5 says no, and the design does not leave room for it quietly: see **Panels**.
- Whether extensions may read other files in the workspace folder (a `workspace.read` permission with a clear prompt).

## Built-in examples (v1)

- **Word Count**: words, characters and lines of the selection or the document, also in a side panel with a Refresh button (`editor.read`, `ui`, `ui.panel`). It is the demo for panels, and the self-test in CI opens its panel in the real app.
- **Markdown Helpers**: bold, italic, inline code, link and blockquote the selection (`editor.read`, `editor.write`).
- **Text Cleaner**: slugify the selection, straighten smart quotes, collapse spaces (`editor.read`, `editor.write`).
