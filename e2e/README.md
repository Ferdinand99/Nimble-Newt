# End-to-end checks: the extension sandbox and the Markdown view

`sandbox.spec.ts` loads the real sandbox document (the output of `sandboxDocument` in `src/ext/document.ts`, which is
what the app stages) in a sandboxed iframe with an opaque origin, served with the real CSP header (read from
`src-tauri/src/sandbox.rs`). It runs a hostile extension in it, plus the three built-in extensions, in **Chromium and
WebKit**, the engines behind WebView2 and WKWebView. A sink on 127.0.0.1 (TCP and UDP) records anything that reaches it
and must stay empty. A control run with a looser policy must reach the sink, so the check cannot pass by accident.

It does not run the app itself, so the `nnext` scheme in the real webviews is not covered. For that, install
`examples/nn02-check` in the app on macOS and Windows (see its README).

## The Markdown view

`markdown.spec.ts` builds the real front end with Vite and serves it with the app's content security policy (read from
`src-tauri/tauri.conf.json`), with a small stand-in for the Tauri backend that serves a few files and records every call.
It checks the Edit, Split and Read views, the status bar switch, the shortcuts, the view each tab remembers (and the
session), that a 1 MB document stays responsive in Split, and the safety rules: no script or event handler runs, remote
images are not requested before "Show images", local images go through the backend, and links never navigate the window.

## EditorConfig

`editorconfig.spec.ts` uses the same real front end and stand-in backend with a `.editorconfig` that sets two-space indentation,
CRLF line endings, trimming and a final newline for a file that has LF. It checks the indentation the file opens with and that its
line ending is left alone, the **EditorConfig** label and the **Convert to EditorConfig** button in the status bar (the conversion
happens only when it is clicked), that a save writes the trimmed text with a final newline and that the editor shows the same text,
and that the switch in the settings turns it all off and on again.

## Git changes

`git.spec.ts` uses the same real front end and stand-in backend, which says that one file is in the last commit on a branch and another is not, and compares the text line by line (the real comparison and the repository reading are tested in Rust). It checks the branch in the status bar and its tooltip, that the strip in the margin appears only for the file in the last commit, that changed and added lines get markers that are really drawn (with a size, at the height of their line), that the text is sent after a pause and not on every key, that taking the changes back removes the markers, and that the switch in the settings turns the markers and the branch off and on again.

## Spell checking

`spell.spec.ts` uses the same real front end and stand-in backend, with a tiny list of misspelled words (the real checker and its dictionaries are tested in Rust). It checks that misspelled words in a Markdown tab get a wavy underline that is really drawn and that the code in the Markdown is not sent, that the right-click menu offers corrections and **Add to dictionary**, that typing underlines a word after a pause and not on every key, that a code file is only checked when **Also check code** is on (and then only its comments), that the language is picked in the status bar and checking can be switched off for a tab, that an interface language without a dictionary checks nothing until one is picked in the status bar, and that the switch in the settings turns it all off and on again.

## Two tabs side by side

`split.spec.ts` uses the same real front end and a stand-in backend that keeps the session in the page's session storage, so a reload is a restart of the app. It checks that dragging a tab to the right half shows two different tabs that can both be edited, the drop zones while a tab is dragged, the keyboard (Move to the Other Side, Focus the Other Side, Close Split View, the divider with the arrow keys), that the side that has the focus drives the status bar, that one tab on both sides is one text with one undo history, that Save All writes the text of both sides, and that a restart brings back both sides, the focus and the text that was not saved.

## Run it

In CI it is the job `Sandbox (Playwright, Chromium and WebKit)`; it installs only those two browsers.

Locally, with the browsers installed:

```
npm ci
npx playwright install chromium webkit
npm run test:sandbox
```

or without installing anything, in the Playwright image (use the tag that matches `@playwright/test` in package.json):

```
docker run --rm --ipc=host -v "$PWD":/work -w /work mcr.microsoft.com/playwright:v1.60.0-noble \
  sh -c "npm ci --ignore-scripts && npm run test:sandbox"
```

Set `NN_E2E_VERBOSE=1` to print what every attempt of the hostile extension did.

The payloads are in `e2e/payloads/`: `attack.js` (every way out it could think of, aimed at the sink), `spin.js` (commands that
never return or take a while), `evade.js` (answering a command early and then looping, a loop left behind by a finished
command, a long synchronous step, forged messages) and `toplevel.js` (a loop at the top level). The attack runs twice, with
the real worker bootstrap and without its lockdown part, so the policy is shown to hold on its own.

## Compare with Saved Version

`compare.spec.ts` uses the same real front end and stand-in backend, with a "disk" the test can change. It checks that the command
opens the file on disk (read only) next to the buffer, that the apply button changes the buffer and writes nothing, that an
untitled tab does not offer the command and the backend is told to grey out the native menu entry, and that a file that changed
or was deleted on disk is said so in a notice.

## Editing in the large-file viewer

`largeEdit.spec.ts` uses the same real front end, but its calls for the large file go to the real Rust code: `lf_bridge`
(`crates/core/examples/lf_bridge.rs`) runs the same functions the app's large-file commands run
(`nimble_core::largeedit::registry`) and answers over standard input and output. Only the Tauri wrappers around them (each
moves the call to a blocking thread) are not in the loop: driving the real commands would need the app's webview runtime,
which a browser test does not have. A file is generated for every test (`NN_E2E_LARGE_MB` MiB, 8 by default) and read back from disk
after each save. It checks editing a line in place, splitting and joining lines, deleting a line, the modified marker, that a
save writes exactly those edits (and the view then shows the saved file), undo and redo, Replace All in one undo step, and
that a file another program changed is not overwritten without asking (Cancel writes nothing, Overwrite writes the edited
version), and that a file rewritten in place cannot take the edits but they can be exported as a patch.

Build the bridge first (CI does): `cargo build -p nimble-core --example lf_bridge`, or point `NN_LF_BRIDGE` at it. Without it
the spec is skipped, except in CI, where it fails. Run it with a file above the 256 MB limit with `NN_E2E_LARGE_MB=300`.
