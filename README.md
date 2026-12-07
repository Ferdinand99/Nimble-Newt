<div align="center">

<img src="assets/app-icon.svg" alt="Nimble Newt icon" width="128">

# Nimble Newt

**A fast, modern text editor for Windows and macOS.**
Notepad++ simplicity, a clean Apple-inspired design, and a small native app built with Rust and Tauri.

[![CI](https://github.com/Ferdinand99/Nimble-Newt/actions/workflows/ci.yml/badge.svg)](https://github.com/Ferdinand99/Nimble-Newt/actions/workflows/ci.yml)
[![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-blue.svg)](LICENSE)
[![Website](https://img.shields.io/badge/website-hedgerow.tools%2FNimble--Newt-black.svg)](https://hedgerow.tools/Nimble-Newt/)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/editor-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/editor-light.png">
  <img src="docs/screenshots/editor-light.png" alt="Nimble Newt editing a Rust file" width="800">
</picture>

</div>

> The screenshots are taken from a real Linux build (Xvfb), which is why a native menu bar sits above the tabs.
> **TODO:** replace them with screenshots from the Windows and macOS builds (macOS uses an overlay title bar with the traffic lights in the tab bar).

## Contents

- [Features](#features) · [Download](#download) · [Updates](#updates) · [Privacy](#privacy) · [Shortcuts](#keyboard-shortcuts)
- [Build from source](#build-from-source) · [Architecture](#architecture) · [Performance](#performance)
- [Translating](#translating) · [Roadmap](#roadmap) · [License](#license)

## Features

- **Tabs and sessions.** Many tabs, drag to reorder, close / close others / close to the right. **Unsaved tabs (including "Untitled") survive quitting and restarting**, like Notepad++: their content lives in the app's data folder, never next to your files. Cursor position and scroll are restored too. Switch it off in Settings.
- **Open and save.** Open from the menu, by drag and drop, with "Open with…" or as the default app for common file types. Modified marker on tabs, atomic saves (a crash never truncates your file), and a prompt to reload when a file changes on disk.
- **Encodings and line endings.** Detects UTF-8 (with/without BOM), UTF-16 LE/BE and about 35 legacy code pages (Windows-125x, ISO-8859, Shift-JIS, GBK, Big5, EUC-KR, KOI8…). Shown in the status bar; click to convert, or to reopen the file with another encoding. LF / CRLF / CR likewise. Characters that the target encoding cannot represent are reported, never silently lost.
- **EditorConfig.** `.editorconfig` files are followed: indentation when a file opens, trimming of trailing whitespace and the final newline when it saves, and line ending and encoding for new files. An existing file is never converted behind your back: when the config asks for another line ending or encoding, a button in the status bar offers the conversion. The status bar shows when a config applies, and a switch in Settings turns it off. The files are only read, never written, and a broken one is ignored with a message. See [docs/editorconfig.md](docs/editorconfig.md).
- **Spell checking.** Misspelled words in Markdown and plain text are underlined; right-click one for corrections, **Add to dictionary** (kept in a plain text file per language) or **Ignore**. Dictionaries for English (US and UK) and Norwegian Bokmål are part of the program: nothing is downloaded and no text leaves the computer. Only the part of the text on screen is checked, so big files stay fast; web addresses, paths, code names and, in Markdown, code and front matter are skipped. The language is picked per tab in the status bar; by default it follows the interface language, and when there is no dictionary for that language nothing is checked until you pick one. Code is checked only when you switch on **Also check code** (comments and strings only), and a switch in Settings turns it all off. See [docs/spellcheck.md](docs/spellcheck.md).
- **Git changes.** Inside a Git repository the status bar shows the branch, and the margin marks the lines you added, changed or removed since the last commit, updated while you type. It only reads the repository: Nimble Newt never starts Git or any program from a repository, writes nothing and uses no network. Plain repositories only (a `.git` folder; linked work trees and submodules get no markers). Off for files over 2 MB, for files that are not in the last commit, and with a switch in Settings. See [docs/git.md](docs/git.md).
- **Syntax highlighting** for 96 languages, loaded on demand: chosen from the file name, shebang or (for untitled tabs) the content, and switchable from the status bar. Define **your own languages** (keywords, comments, strings) in Settings.
- **Search and replace.** In-file find/replace with regex, case and whole-word options and live match counts. **Find in Files**: regex, glob filters, `.gitignore` aware, binary files skipped, clickable results, and a **Replace All preview** with per-file opt-out before anything is written.
- **Editing.** Multiple cursors (Ctrl/Cmd+click, Ctrl/Cmd+D, Ctrl/Cmd+Alt+Up/Down), column selection (Alt+drag or Alt+Shift+arrows) and **column editing** with number sequences, duplicate / move / delete / join / sort / dedupe lines, toggle comments, auto-indent, bracket matching and closing, code folding, visible whitespace, word wrap, zoom, and **word completion** from the document.
- **Macros.** Record (Ctrl/Cmd+Alt+R), play (Ctrl/Cmd+Alt+P), repeat several times or to the end of the file, and save named macros.
- **Bookmarks and highlights.** Bookmarks in the gutter (Ctrl/Cmd+F2, F2 / Shift+F2) that survive a restart, and five highlight colours for occurrences.
- **Compare.** Compare two tabs or files side by side with live editing and apply-change buttons (F7 / Shift+F7 to step); very large comparisons use a Rust diff and a hunk list. **Compare with Saved Version** (Tools, Compare, or the palette) shows what is on disk next to the text in the editor: the apply buttons copy a change from the file into the tab, so nothing is written until you save. It says so when the file changed or was deleted on disk meanwhile, and it is not offered for a tab that has no file yet. See [docs/compare.md](docs/compare.md).
- **Split view and document map.** Two tabs side by side (or one above the other), both editable, each with its own cursor and scrolling; the side that has the focus decides what the status bar and the commands act on. Drag a tab to the left or right half of the editor, or use **Move to the Other Side** (palette and the tab's menu) and **Focus the Other Side** (`F6`). The same tab can be shown on both sides too: it is one text with one undo history. The layout and every unsaved text survive a restart. Large files and the Markdown reading views have the whole area to themselves. See [docs/split-view.md](docs/split-view.md). Also an optional minimap and a **function list / outline** panel (Ctrl/Cmd+Shift+O).
- **Folder as workspace.** Open a folder to get a file tree and a filename filter (Ctrl/Cmd+Shift+E).
- **Very large files.** Files above 256 MB open instantly in a viewer that indexes in the background, with search, go to line and **follow** (tail) for growing logs, in every encoding including UTF-16. Once indexed, lines can be edited in place (double-click a line), deleted and replaced, with undo; your edits are kept as an overlay on the file (a piece table) and the file is never loaded whole, and saving writes a new file next to it and swaps it in, so a crash or a full disk never leaves a cut-off file. See [docs/large-files.md](docs/large-files.md). Smaller files are fully editable.
- **Markdown view.** Markdown files can be shown three ways: **Edit** (the editor), **Split** (editor and rendered document side by side, updated while you type, scrolling together) and **Read** (the rendered document only). Switch in the status bar, with `Ctrl/Cmd+Shift+V` (Read) and `Ctrl/Cmd+K V` (Split), or from the palette; every tab remembers its view. CommonMark plus GitHub tables, task lists, strikethrough and autolinks, code coloured like in the editor, light and dark theme. Safe by default: HTML in the file is sanitised, remote images load only after you click **Show images** and confirm, and only from public https addresses; local images are read only from the document's folder, and links open in your browser (links to other `.md` files open in a tab). See [docs/markdown-view.md](docs/markdown-view.md).
- **Tools.** Format and minify JSON / XML, Base64 / URL / HTML / hex encoding, MD5 / SHA checksums for text or files, timestamp conversion and UUIDs, from a tools panel.
- **Extensions.** Small sandboxed add-ons that contribute commands, text tools and panels in the sidebar (a panel shows markup that the app cleans; no extension script ever runs in it), with explicit permissions and no file or network access ([docs/extensions.md](docs/extensions.md)). Three are built in: Word Count, Markdown Helpers and Text Cleaner. **Browse catalogue…** lists reviewed extensions from a repository that is signed with its own key: opening the list fetches two small files, nothing else is sent, and an install still shows the permissions and checks the package against the signed list first. Every entry states its licence (an SPDX expression), shown in the list (see [The catalogue](docs/extensions.md#the-catalogue)).
- **Command palette** (Ctrl/Cmd+Shift+P) with every action, and **quick open** for recent files.
- **Settings.** Theme (system / light / dark), interface language (26, chosen automatically from the system or set by hand), font size, tabs or spaces, default encoding and line ending, word wrap, whitespace, session restore, EditorConfig, Git changes, spell checking, automatic updates.
- **Status bar.** Line/column, selection, the Git branch, indentation, the spelling language, language, encoding and line endings, and an EditorConfig label while a config applies; everything but the branch is clickable.
- **Automatic updates** from GitHub Releases, with signature verification (see [Updates](#updates)).
- **Accessible by default.** Keyboard navigation everywhere, visible focus, `prefers-reduced-motion`, `prefers-contrast` and `prefers-reduced-transparency` respected, syntax colours that meet WCAG AA contrast.

## Download

Get the latest installer from the [Releases page](https://github.com/Ferdinand99/Nimble-Newt/releases/latest):

| Platform | File |
|---|---|
| Windows 10/11 (x64) | `.exe` (NSIS) or `.msi` |
| macOS 11+ (Apple Silicon and Intel) | `.dmg` (universal) |

The macOS build is signed and notarized. The Windows build is not code-signed yet ([docs/signing.md](docs/signing.md)), so SmartScreen warns on first launch: click **More info → Run anyway**.

## Updates

Nimble Newt **updates itself**. At start and then every 6 hours it checks
`https://github.com/Ferdinand99/Nimble-Newt/releases/latest/download/latest.json`. When a newer version exists, a small **Update x.y.z** pill appears in the status bar; click it to read the release notes, **Download and Install** with a progress bar, then **Restart to Update**. Your tabs, including unsaved ones, come back after the restart; the one exception is unsaved edits in the large-file viewer, which the app asks about (**Save All**, **Don't Save** or **Cancel**) before it downloads an update and again before the restart.

- **Check for Updates…** is in the app menu (macOS) or Help menu (Windows); the automatic check can be turned off in Settings → Updates.
- Every update is verified against the public key built into the app; a download with a wrong or missing signature is never installed, and you get a clear message (offline, invalid signature, unreadable manifest).
- Setting up the signing key and the GitHub secrets is a one-time maintainer task: see [docs/updates.md](docs/updates.md).

## Privacy

Nimble Newt has no accounts, telemetry or analytics. It makes network requests in only three cases, all plain downloads:

- **Updates:** the check described above (at start and every 6 hours, and from **Check for Updates…**); it can be turned off in Settings.
- **The extension catalogue:** only when you open **Browse catalogue…** (the signed index and its signature) or press **Install** or **Update** on an entry (that one package). Nothing is requested at start-up or in the background, and the list of your installed extensions never leaves the computer. Details in [The catalogue](docs/extensions.md#the-catalogue).
- **Remote images in a Markdown document:** only after you click **Show images** and confirm ([Markdown view](docs/markdown-view.md)).

Everything else, including spell checking, the Git margin and comparing, works on your own files and never touches the network.

## Keyboard shortcuts

On macOS `Ctrl` is `⌘` (Command). Editor-level keys (multi-cursor, line operations) work in the editor itself; everything is also in the command palette.

| Action | Windows | macOS |
|---|---|---|
| New Tab | `Ctrl+N` | `⌘N` |
| Open File… | `Ctrl+O` | `⌘O` |
| Open Recent File… | `Ctrl+P` | `⌘P` |
| Save | `Ctrl+S` | `⌘S` |
| Save As… | `Ctrl+Shift+S` | `⌘⇧S` |
| Save All | `Ctrl+Alt+S` | `⌘⌥S` |
| Close Tab | `Ctrl+W` | `⌘W` |
| Reopen Closed Tab | `Ctrl+Shift+T` | `⌘⇧T` |
| Undo | `Ctrl+Z` | `⌘Z` |
| Redo | `Ctrl+Y` | `⌘⇧Z` |
| Select All | `Ctrl+A` | `⌘A` |
| Find… | `Ctrl+F` | `⌘F` |
| Replace… | `Ctrl+H` | `⌥⌘F` |
| Find Next | `F3` | `F3` |
| Find Previous | `Shift+F3` | `⇧F3` |
| Find in Files… | `Ctrl+Shift+F` | `⌘⇧F` |
| Go to Line… | `Ctrl+G` | `⌘L` |
| Duplicate Line | `Ctrl+Shift+D` | `⌘⇧D` |
| Delete Line | `Ctrl+Shift+K` | `⌘⇧K` |
| Move Line Up | `Alt+↑` | `⌥↑` |
| Move Line Down | `Alt+↓` | `⌥↓` |
| Toggle Line Comment | `Ctrl+/` | `⌘/` |
| Toggle Block Comment | `Ctrl+Shift+A` | `⌘⇧A` |
| Select Next Occurrence | `Ctrl+D` | `⌘D` |
| Add Cursor Above | `Ctrl+Alt+↑` | `⌘⌥↑` |
| Add Cursor Below | `Ctrl+Alt+↓` | `⌘⌥↓` |
| Command Palette… | `Ctrl+Shift+P` | `⌘⇧P` |
| Markdown: Toggle Read View | `Ctrl+Shift+V` | `⌘⇧V` |
| Markdown: Toggle Split View | `Ctrl+K V` | `⌘K V` |
| Toggle Word Wrap | `Alt+Z` | `⌥Z` |
| Zoom In | `Ctrl+=` | `⌘=` |
| Zoom Out | `Ctrl+-` | `⌘-` |
| Reset Zoom | `Ctrl+0` | `⌘0` |
| Focus the Other Side | `F6` | `F6` |
| Next Tab | `Ctrl+Tab` | `⌃Tab` |
| Previous Tab | `Ctrl+Shift+Tab` | `⌃⇧Tab` |
| Settings… | `Ctrl+,` | `⌘,` |
| Add cursor | `Ctrl+Click` | `⌘Click` |
| Column selection | `Alt+Drag`, `Alt+Shift+Arrows` | `⌥Drag`, `⌥⇧Arrows` |

## Build from source

Requirements: [Rust](https://rustup.rs) (stable), Node.js 22+, and the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your OS (WebView2 on Windows, Xcode command line tools on macOS; on Linux `libwebkit2gtk-4.1-dev` and friends).

```sh
npm ci
npm run tauri dev            # run with hot reload
npm run build:unsigned       # installers in target/release/bundle/ (no updater key needed)
```

`npm run tauri build` also produces the signed updater artifacts and therefore needs `TAURI_SIGNING_PRIVATE_KEY` (see [docs/updates.md](docs/updates.md)); `build:unsigned` switches those off for local builds.

Checks used by CI:

```sh
cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
npm run typecheck && npm run lint && npm test
```

## Architecture

```
crates/core/    Rust library, no GUI: encoding detection/conversion (encoding_rs, chardetng), line endings,
                atomic file IO, EditorConfig (ec4rs), Git branch and changes (gix, read only), spell checking (Spellbook, bundled dictionaries),
                large-file indexing and editing (piece table, atomic save), extension manifests and catalogue verification (minisign),
                session store, folder search/replace (ignore, regex, globset), update logic
src-tauri/      Tauri 2 shell: commands, native menu, file associations, single instance, updater plugin, catalogue and Markdown image downloads
src/            TypeScript frontend (Vite): CodeMirror 6 editor, UI, commands, locales
docs/           design system, update setup, code signing, extensions and the catalogue, EditorConfig, Git changes, spell checking,
                compare, split view, large files, Markdown view
```

**Why no UI framework?** The UI is a handful of long-lived pieces (tab bar, status bar, a few dialogs) around a single CodeMirror view that owns the hard part. Plain TypeScript with a small `h()` helper keeps the bundle small, startup fast and the code easy to follow; a framework would add weight without removing meaningful complexity. Languages are lazy-loaded, so a start only pays for the grammar of the file you are looking at.

**Design.** Colours, type, spacing, radii and motion come from the [Vigilant Vole](https://github.com/Ferdinand99/Vigilant-Vole) design system; see [docs/design-system.md](docs/design-system.md).

## Performance

Start-up is measured from the first line of `run()` to the first painted frame with content (`app_ready`), by the app itself. In a build made with the `test-hooks` cargo feature, `NIMBLE_STARTUP_REPORT=<file> nimble-newt` writes `{"startup_ms", "frontend_ms", "stages"}` and exits; the released binaries do not contain that code. CI builds such a binary next to the installers, runs it five times per platform and prints min/median plus the sizes of the release binary and the installers in the job summary of every build.

Honest numbers so far, from the Linux build in a headless sandbox with software rendering (Xvfb, WebKitGTK), release profile:

| Case | Start-up |
|---|---|
| Restoring a session / opening a file | ≈ 0.65–0.8 s |
| First ever launch (empty profile, WebKit creates its caches) | ≈ 2 s |
| Release binary (Linux, stripped, LTO) | 8.7 MB |

This is **not yet the < 300 ms target**: roughly 0.3 s is process and webview start, about 0.4 s is the page (script load, session restore, two painted frames) and the sandbox has no GPU. The window is shown as soon as the chrome is ready, before tabs are restored. Windows and macOS numbers come from the CI job summaries; see the latest [CI run](https://github.com/Ferdinand99/Nimble-Newt/actions/workflows/ci.yml).

## Translating

UI strings live in `src/locales/<code>.json`; English is the source and there are 25 translations (ar, cs, da, de, es, fa, fi, fr, he, hu, it, ja, ko, nb, nl, pl, pt-BR, pt-PT, ro, ru, sv, tr, uk, zh-CN, zh-TW). Arabic, Persian and Hebrew mirror the interface; code and file content stay left-to-right. Native menu labels use the same files (`menu.*` and `cmd.*` keys). The translations were machine-written and have not been reviewed by native speakers, so corrections are very welcome.

To fix or add a language: edit or copy `en.json`, translate the values (keep `{placeholders}`), add it to `LOCALES` in `src/lib/i18n.ts` and to the list in `src-tauri/src/menu.rs`. `npm test` fails unless every language has exactly the English keys and the same placeholders.

## Roadmap

Not done yet:

- Access to other files for extensions
- Windows code signing ([docs/signing.md](docs/signing.md))

## Security

The October 2026 security review (what was found, fixed and left open) is in [docs/security-review-2026-10.md](docs/security-review-2026-10.md).

## Support

Hedgerow is built in spare time and is free to use. If you find it useful, you can support it through [GitHub Sponsors](https://github.com/sponsors/Ferdinand99) or [Ko-fi](https://ko-fi.com/ferdinand99). Thank you.

## License

[GNU AGPL-3.0-only](LICENSE). The Inter typeface is included under the SIL Open Font License (`public/fonts/Inter-LICENSE.txt`); the design system and icons originate in [Vigilant Vole](https://github.com/Ferdinand99/Vigilant-Vole); see the applicable LICENSE files and release history for license terms.

The spell checking dictionaries are third-party word lists under their own licences (English: SCOWL; Norwegian Bokmål: Ordbanken (CC BY 4.0), CLARINO word lists (CLARIN PUB +BY), words from Språkrådet and the word list of the spell-norwegian project, GNU GPL version 2 or later, used under version 3), recorded with their sources in [docs/spellcheck.md](docs/spellcheck.md). The licence texts of the Rust crates and npm packages inside the app, and of the dictionaries, are in [THIRD-PARTY-NOTICES](THIRD-PARTY-NOTICES), which every installer ships next to the AGPL text (in the `.deb` also as `/usr/share/doc/nimble-newt/THIRD-PARTY-NOTICES`). The file is made by `scripts/notices.sh` (cargo-about, pinned) and CI fails when it is out of date or when a dependency has a licence that is not on the allowlist in `about.toml`. After changing a dependency, run `npm ci && scripts/notices.sh` and commit the result.
