# Git in the margin and the branch in the status bar

When a file is inside a Git repository, Nimble Newt shows the name of the branch in the status bar and marks the lines you changed since the last commit in the margin. It only **reads** the repository. It never starts Git (or any other program), never writes to the repository and never uses the network.

## What you see

- **Status bar.** The branch `HEAD` points to (`main`, `feature/x`). When `HEAD` points straight at a commit, the first characters of the commit and "(detached)". In a repository without a commit yet, the branch name and "(no commits yet)". The tooltip says whether the margin has markers for this file and, when it has none, why. The branch is shown for every file in a repository that could be read, also when the file itself gets no markers.
- **Margin.** A thin strip next to the line numbers, only for a file that has a version in the last commit.
  - A green bar: the line was added.
  - A blue bar: the line was changed.
  - A small red triangle above a line: lines were removed there (below the last line when the lines were removed from the end).

  The shapes differ as well as the colours, and every marker has a tooltip. The markers follow the text while you type and are worked out again about 0.3 s after you stop typing. They are measured against the last commit, not against the saved file: saving does not clear them, committing does (the next time the window gets the focus, or the tab is shown again).
- **Settings → Files → Show Git changes** turns the markers and the branch off for every tab. Nothing is read then.

The margin has no markers (and the tooltip of the branch says why) when the file is not in the last commit (a new file, an ignored file, a repository with no commits), when the file in the last commit is binary or a link, or when it is too big (below).

## Limits

- A file bigger than 2 MB (the version in the last commit, or the text in the editor) gets no markers. A message says so once for the tab. When the text gets smaller again the markers come back.
- A repository whose pack files are together bigger than 4 GB is switched off with the same kind of message. Looking up one file does not depend on the size of the repository (only the objects on the path to the file are read), so this is a guard and not a cost estimate.
- Files in the large-file viewer and tabs without a file have none.
- Only the last commit (`HEAD`) is compared with. Changes that are staged but not committed are not told apart from other changes, and the index is not read.
- A file that Git would not show you either is not shown here: a repository owned by another user is ignored (see below), a partial clone that lacks the object has no markers (nothing is ever fetched), and repositories that use a SHA-256 object format or something else the reader does not know are treated as unreadable.

## Line endings and encodings

The version in the last commit is decoded with the encoding the tab has for the file on disk (the detected one, or the one you chose with Reopen with Encoding), the same way the tab itself was read, and a byte order mark is ignored. Line endings are ignored on both sides: a file with `\r\n` in the work tree and `\n` in the commit (`core.autocrlf`), or the other way round, has no changed lines, and a missing final line break is not a change. No filters from `.gitattributes` are applied (that would run programs; see below): the stored bytes are compared.

## What is read, and what is not

Read: the `.git` file or folder (also for linked work trees and submodules), `HEAD`, the references (loose and packed), the repository's own `config` (for the settings that decide how the files are laid out, such as the object format and where the work tree is), and the objects (loose and in packs): the commit that `HEAD` names, the trees on the path to the file, and the one file.

Not read, and nothing that depends on it is used: the index, `.gitattributes`, `.gitignore`, hooks, the system, global and user configuration, `include` and `includeIf` in the configuration, the environment variables Git reads (`GIT_DIR`, `GIT_CONFIG_*`, `GIT_OBJECT_DIRECTORY` and so on), and `safe.directory`. A repository that belongs to another user (or whose work tree does) is ignored, the way Git refuses it without `safe.directory`; nothing in it is opened.

Never done: starting a program, writing a file (no index, no lock, no object, no reference), a network connection.

## Why no program can be started

Git runs programs for many things that a repository's own files can ask for: `core.fsmonitor`, `core.sshCommand`, `core.pager`, `core.editor`, `core.hooksPath` and hooks, `diff.external`, `filter.*.clean/smudge/process` (named in `.gitattributes`), `credential.helper`, `gpg.program`, `uploadpack.packObjectsHook`, aliases, and remote URLs of the form `ext::`. Opening a repository you got from somewhere else in an editor must not run any of that. This is how it is kept so:

1. **No `git` program.** The `git` command is never used; the code reads the repository itself with [`gix`](https://github.com/GitoxideLabs/gitoxide) (gitoxide, pure Rust, MIT OR Apache-2.0).
2. **Few features.** `gix` is used with `default-features = false` and only `sha1`. Off: attributes and filters, credential helpers and prompts, the network clients and transports (HTTP, SSH), status, the index, blob diff and merge, signing, work tree changes, and the editor and command helpers.
3. **Isolated options.** The repository is opened with `Permissions::isolated()` (see `open_options` in `crates/core/src/git.rs`): no configuration from outside the repository, no environment variables, no `include`, and, the one place where `gix` would run `git` itself (asking an installation for its configuration), switched off.
4. **Nothing but a lookup is called.** The code opens the repository, reads `HEAD`, walks the trees to one file and reads that blob. No other part of `gix` is used.
5. **A test with a trap.** `crates/core/tests/git_no_spawn.rs` builds a repository whose configuration, attributes, hooks and `include` file name a program at every place Git would run one, puts a fake `git` (and `ssh`, an editor, a pager, a credential helper, a signing program, a filter, a file system monitor) first in `PATH`, sets every environment variable that makes Git run something, and then looks files up. Each program leaves a line in a log file; the test fails when the log exists. The test fails, as it should, when the lookup is opened with the git installation's configuration switched on (checked while writing it: the fake `git` is called with `config -lz --show-origin`).
6. **A check of the system calls.** Run the test binary under `strace -f -e trace=execve,execveat` (see the top of the test file for the steps). The result of the check made for this feature: one `execve`, the test binary itself, and no other process.
7. **The crates.** `cargo tree -e features` shows what is compiled: `gix-object` without `signature`, `gix-diff` without `blob`, and `gix` without `command`, `attributes`, `credentials`, `blocking-network-client` or any transport. That leaves three places that can start a program, all in code that this module does not reach: `gix-transport` (with `gix-command`), which starts `ssh` or `git-upload-pack` when a remote is connected to (`gix-protocol` pulls it in even without the network features); `gix-command` itself; and `gix-path`, which can start `git` (for the configuration of an installation, switched off by point 3) or a shell. Nothing in this module connects to a remote, runs a command line or asks for a shell. Run `grep -rn "Command::new\|\.spawn()"` over the sources of the crates in `cargo tree` to see the same list.

## Damaged repositories

The files of a repository are input from outside, so the reader is tested with a `.git` that is empty, that points nowhere, that is binary garbage, a `HEAD` that is garbage or names a missing branch, a branch that points to nothing, a configuration that cannot be parsed, an unknown object format, missing objects, loose objects that are garbage, cut short or empty, and (the fuzz-style test) many rounds of flipping, cutting and inserting bytes in random files of a repository with loose and packed objects. In every case the result is "no markers" and no panic. A panic in a dependency would end the program in a release build (`panic = "abort"`), which is why this is tested rather than caught.

## Where the work happens

The repository is read in a background thread of the backend, never in the page. The `HEAD` version of each open file is kept in memory (at most 24 files, 2 MB each) so typing only sends the text and compares it; the repository is looked at again when the tab is shown (at most every 2 seconds), when the window gets the focus, when a file is saved under another name, and when the setting is switched on. Typing is debounced: the text is sent once, 0.3 s after the last key, and an answer for text that has changed since is thrown away. The comparison is the same line diff the compare view uses for large files, with a time limit of 0.4 s.

## How it is built

- `crates/core/src/git.rs`: the lookup (`GitCache::refresh`), the comparison (`GitCache::marks`) and the limits.
- `src-tauri/src/lib.rs`: the commands `git_refresh`, `git_marks` and `git_forget`.
- `src/app/git.ts`: when to ask, the answers for the active tab, the messages; `src/editor/gitGutter.ts`: the strip in the margin; `src/ui/statusbar.ts`: the branch.
- Tests: the Rust tests in `git.rs` (real repositories made with the `git` program: tracked, untracked, no commits, detached, linked work tree, submodule, binary, big, encodings, line endings, damaged and corrupted repositories, a repository owned by another user (only when the tests run as root)), `crates/core/tests/git_no_spawn.rs`, the front end tests (`src/app/git.test.ts`, `src/editor/gitGutter.test.ts`, `src/lib/git.test.ts`) and `e2e/git.spec.ts` in Chromium and WebKit.
