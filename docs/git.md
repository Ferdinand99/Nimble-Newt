# Git in the margin and the branch in the status bar

When a file is inside a Git repository, Nimble Newt shows the name of the branch in the status bar and marks the lines you changed since the last commit in the margin. It only **reads** the repository, and only a repository on this computer. It never starts Git (or any other program) and never writes to the repository. It makes no network connection of its own: a path that would lead to another computer is refused before anything is opened there (see "Redirects"), with the limits given there.

## What you see

- **Status bar.** The branch `HEAD` points to (`main`, `feature/x`). When `HEAD` points straight at a commit, the first characters of the commit and "(detached)". In a repository without a commit yet, the branch name and "(no commits yet)". The tooltip says whether the margin has markers for this file and, when it has none, why. The branch is shown for every file in a repository that could be read, also when the file itself gets no markers. Characters in a branch name that change how text is drawn (the direction of text, invisible and control characters) are left out, and a very long name is cut.
- **Margin.** A thin strip next to the line numbers, only for a file that has a version in the last commit.
  - A green bar: the line was added.
  - A blue bar: the line was changed.
  - A small red triangle above a line: lines were removed there (below the last line when the lines were removed from the end).

  The shapes differ as well as the colours, and every marker has a tooltip. The markers follow the text while you type and are worked out again about 0.3 s after you stop typing. They are measured against the last commit, not against the saved file: saving does not clear them, committing does (the next time the window gets the focus, or the tab is shown again).
- **Settings → Files → Show Git changes** turns the markers and the branch off for every tab. Nothing is read then.

The margin has no markers (and the tooltip of the branch says why) when the file is not in the last commit (a new file, an ignored file, a repository with no commits), when the file in the last commit is binary or a link, or when it is too big (below). A message appears, once for the tab, when the repository is not used at all (see Limits).

## Limits

- A file bigger than 2 MB (the version in the last commit, or the text in the editor) gets no markers. A message says so once for the tab. When the text gets smaller again the markers come back.
- A repository whose pack files are together bigger than 4 GB is switched off with the same kind of message. Looking up one file does not depend on the size of the repository (only the objects on the path to the file are read), so this is a guard and not a cost estimate.
- A file that is stored as a chain of more than 512 changes in a pack (Git itself makes chains of at most 50, and allows 4095) is not read: such a chain is slow to put together, and a few kilobytes of pack can make one take minutes.
- Files in the large-file viewer and tabs without a file have none.
- Only the last commit (`HEAD`) is compared with. Changes that are staged but not committed are not told apart from other changes, and the index is not read.
- A repository owned by another user is not used, as with Git when `safe.directory` does not list it; a message says so. On Windows this also happens on drives that cannot tell who owns a file (FAT and exFAT volumes such as USB sticks, many network shares). Git for Windows treats them the same way.
- A repository that reaches outside this computer is not used, and a message says so (see "Redirects" below). A repository on a network drive or network file system (NFS, SMB, AFP, WebDAV, autofs), and one under `/net`, `/Network` or `/afs`, counts as outside this computer.
- If the repository does not answer within 5 seconds (a cold disk, an overloaded server drive), the tab goes without markers and a message says so once. It is asked again later: after 1 minute, then after 5 minutes, then every 15 minutes, whenever the tab is shown or the window gets the focus.
- A partial clone that lacks the object has no markers (nothing is ever fetched), and repositories that use a SHA-256 object format or something else the reader does not know are treated as unreadable.
- On Windows and macOS, where `Readme.md` and `README.md` are the same file, a file whose name differs from the one in the commit only in case still matches (when exactly one entry does). On other systems names are compared as they are.
- A file name that Git stores in another Unicode form than the file system uses (macOS) is not matched.

## Line endings and encodings

The version in the last commit is decoded with the encoding the tab has for the file on disk (the detected one, or the one you chose with Reopen with Encoding), the same way the tab itself was read, and a byte order mark is ignored. Line endings are ignored on both sides: a file with `\r\n` in the work tree and `\n` in the commit (`core.autocrlf`), or the other way round, has no changed lines. No filters from `.gitattributes` are applied (that would run programs; see below): the stored bytes are compared.

A missing final line break counts as a change of the last line, as in `git diff` ("No newline at end of file"): a file that has one in the work tree and not in the commit, or the other way round, has its last line marked as changed.

## What is read, and what is not

Read: the `.git` file or folder (also for linked work trees and submodules), `HEAD`, the references (loose and packed), the repository's own `config` (for the settings that decide how the files are laid out, such as the object format and where the work tree is), and the objects (loose and in packs): the commit that `HEAD` names, the trees on the path to the file, and the one file.

Not read, and nothing that depends on it is used: the index, `.gitattributes`, `.gitignore`, hooks, the system, global and user configuration, `include` and `includeIf` in the configuration, replacement objects (`refs/replace`), the environment variables Git reads (`GIT_DIR`, `GIT_CONFIG_*`, `GIT_OBJECT_DIRECTORY` and so on), and `safe.directory`. A repository that belongs to another user (or whose work tree or git folder does) is ignored, the way Git refuses it without `safe.directory`; none of its files are read.

Never done: starting a program, writing a file (no index, no lock, no object, no reference).

### Which repository, and redirects: only on this computer

The repository of a file is the innermost one: the first `.git` on the way up from the file's folder that has a `HEAD` and either `objects` and `refs` or a `commondir` (a `.git` file is followed to the folder it names). That repository is opened directly, not found by a second search, so what was checked is what is opened. A `.git` further up is not looked at, and one in the way that is not a repository (an empty folder, a file that is not a link) is passed over.

The files of a repository can point to other places: a `.git` file (`gitdir: ...`) to a repository kept elsewhere, `commondir` and `gitdir` of a linked work tree, `core.worktree`, symbolic links, and `objects/info/alternates` to objects of another repository. Files from a download can use that to make a program open a path on another computer, and on Windows opening such a path connects to it and sends the user's credentials. So, before `gix` opens anything:

- Every path the repository names, and every symbolic link on the way to a file that is read, is judged **on paper first**. A link is read, not followed, and the path it leads to is judged in the same way (up to 40 links). A path that starts with `\\`, `//` (UNC, `\\?\UNC\`, `\\.\`), `/net`, `/Network` or `/afs` is refused without asking the file system about it: those are the places where Windows and macOS connect to a server when the path is looked at. Relative paths are cleaned up (`..` removed) first, so `../../net/host` is caught too.
- A path that passes is then checked against the file system it is on: on Windows a network drive (found by the type of the drive) is refused, on Linux and macOS a network file system (NFS, SMB, CIFS, AFS, autofs, AFP, WebDAV; found by the type reported for the nearest folder that exists). The same is done for the repository, its git folder and its work tree.
- `core.worktree` is read from `config` and `config.worktree` with the parser `gix` itself uses (a key on the line of the section header, a value continued on the next line, partly quoted values, several sections), and every value must pass the same tests. `gix` looks at the folder that key names while it opens a repository, and no option stops it, so the check has to come first. The work tree used for finding the file in the commit is always the folder with the `.git`, not what the key says.
- `objects/info/alternates` is refused whatever it says (an empty file is fine). A repository that uses alternates is not used.
- The files `gix` is going to read are looked at: `.git`, `HEAD`, the branch `HEAD` names, `commondir`, `config` and `config.worktree`, `packed-refs`, the index and the pack folder. Each must be a regular file of a sensible size (a pipe, a device or a huge file would make the lookup wait for ever or use all the memory): 64 KB for `.git`, `HEAD`, a branch and `commondir`, 1 MB for the configuration, 256 MB for `packed-refs`, at most 4096 entries in the pack folder. A loose object that is about to be read gets the same check (64 MB).
- Redirects to other places on this computer are followed, like Git does: a work tree that keeps its repository somewhere else, a linked work tree, a `.git` or a branch file that is a link to a file on this computer.

A repository that is refused gives no markers and no branch, and a message once for the tab. One that cannot be read (a broken `.git`) gives no markers and no branch and no message.

What this does not cover: the checks and `gix` open the same files one after the other, so something that swaps a file between the two (a program on this computer that is racing the editor) is not caught; such a program could do worse without the editor. A path that is on a network file system that this program does not know by its type is not recognised either.

## Why no program can be started

Git runs programs for many things that a repository's own files can ask for: `core.fsmonitor`, `core.sshCommand`, `core.pager`, `core.editor`, `core.hooksPath` and hooks, `diff.external`, `filter.*.clean/smudge/process` (named in `.gitattributes`), `credential.helper`, `gpg.program`, `uploadpack.packObjectsHook`, aliases, and remote URLs of the form `ext::`. Opening a repository you got from somewhere else in an editor must not run any of that. This is how it is kept so:

1. **No `git` program.** The `git` command is never used; the code reads the repository itself with [`gix`](https://github.com/GitoxideLabs/gitoxide) (gitoxide, pure Rust, MIT OR Apache-2.0).
2. **Few features.** `gix` is used with `default-features = false` and only `sha1`. Off: attributes and filters, credential helpers and prompts, the network clients and transports (HTTP, SSH), status, the index, blob diff and merge, signing, work tree changes, and the editor and command helpers.
3. **Isolated options.** The repository is opened with `Permissions::isolated()` (see `open_options` in `crates/core/src/git.rs`): no configuration from outside the repository, no environment variables, no `include`, and, the one place where `gix` would run `git` itself (asking an installation for its configuration), switched off. Two settings are given through the API, so the repository's own configuration cannot change them: the most memory one object may take (64 MB, delta bases included) and no replacement objects.
4. **Nothing but a lookup is called.** The code opens the repository, reads `HEAD`, walks the trees to one file and reads that blob. No other part of `gix` is used.
5. **A test with a trap.** `crates/core/tests/git_no_spawn.rs` (Linux and macOS) and `crates/core/tests/git_no_spawn_windows.rs` (Windows) build a repository whose configuration, attributes, hooks and `include` file name a program at every place Git would run one, put a fake `git` (and `ssh`, an editor, a pager, a credential helper, a signing program, a filter, a file system monitor) first in `PATH`, set every environment variable that makes Git run something, and then look files up. Each program leaves a line in a log file; the test fails when the log exists. The Windows version makes the fakes as `.exe` (copies of the test program) and as `.cmd` and `.bat` files, sets `PATHEXT`, and puts a fake Git for Windows where `gix` looks for `git.exe`. Both fail, as they should, when the lookup is opened with the git installation's configuration switched on (checked while writing them: the fake `git` is called with `config -lz --show-origin`).
6. **A check of the system calls.** Run the Unix test binary under `strace -f -e trace=execve,execveat` (see the top of the test file for the steps). The result of the check made for this feature: one `execve`, the test binary itself, and no other process.
7. **The crates.** `cargo tree -e features` shows what is compiled: `gix-object` without `signature`, `gix-diff` without `blob`, and `gix` without `command`, `attributes`, `credentials`, `blocking-network-client` or any transport. That leaves three places that can start a program, all in code that this module does not reach: `gix-transport` (with `gix-command`), which starts `ssh` or `git-upload-pack` when a remote is connected to; `gix-command` itself; and `gix-path`, which can start `git` (for the configuration of an installation, switched off by point 3) or a shell. `gix-protocol`, which pulls in `gix-transport`, is a mandatory dependency of `gix` 0.91: the features cannot remove it. Nothing in this module connects to a remote, runs a command line or asks for a shell. Run `grep -rn "Command::new\|\.spawn()"` over the sources of the crates in `cargo tree` to see the same list.
8. **A guard in CI.** `scripts/check-gix-features.mjs` runs on `cargo tree -p nimble-newt -p nimble-core --target all -e features` (the app, because Cargo works out the features of a package for the whole build of the app, and every target) and fails when a `gix` crate or feature appears that is not on the reviewed list. `scripts/test-gix-features-fail.sh` proves that a feature switched on from `src-tauri` is seen.

## Damaged and hostile repositories

The files of a repository are input from outside, so the reader is tested with:

- a `.git` that is empty, points nowhere, or is binary garbage; a `HEAD` that is garbage, empty, a link to a device, or names a missing branch; a branch that points to nothing; a configuration that cannot be parsed; an unknown object format; missing objects; loose objects that are garbage, cut short or empty;
- files that are too big (`HEAD`, a branch, `commondir`, `config`, `packed-refs`, a `.git` file, a loose object) and pipes in place of `HEAD`, a branch, the configuration, `packed-refs`, the index, `commondir`, a pack index and a loose object: each gives "no markers" within seconds, none waits for ever, and the oversized ones are refused before `gix` is opened;
- a pack of a few hundred bytes (made by the test, not kept as a file) in which the blob is a chain of deltas on a base that claims 6 GB: without the memory limit this allocates the 6 GB, with it the lookup fails in milliseconds; and a chain of 700 small deltas, which is refused, next to one of 20, which is read;
- a pack folder with thousands of entries, `alternates`, and redirects to network paths in every file that can hold one, in every way the configuration can spell `core.worktree`, and as symbolic links in `.git`, `HEAD`, `config`, `refs`, `objects`, a branch, `packed-refs`, `objects/pack` and the index;
- a good repository inside a hostile one (alternates, a pipe or a huge file where `HEAD` is): the inner one is used;
- many rounds of flipping, cutting and inserting bytes in random files of a repository with loose and packed objects (the fuzz-style test).

In these cases the result is "no markers" and no panic. This is a list of what was tried and not a proof: a flaw in `gix` on input that nobody tried could still end the program, because a panic in a release build ends it (`panic = "abort"`). That is why the likely inputs are tested and the dangerous ones (sizes, pipes, redirects) are checked before `gix` sees them, instead of being caught afterwards.

## Where the work happens

The repository is read in a background thread of the backend, never in the page. The `HEAD` version of each open file is kept in memory (at most 24 files, 2 MB each) so typing only sends the text and compares it. The answer of a lookup (branch, whether there are markers) is kept as long as every file that decides it is the same (a hash of `.git` files, `HEAD`, the branch files, `commondir` and the configuration, and the time and size of `packed-refs`), so a tab that is shown again does not open the repository again. Only answers that follow from the commit are kept (a file in it, not in it, not text, too big): a repository that was unreadable, too big or not trusted is looked at again every time, because it can be fine the next time without a file changing. The opened repository itself cannot be kept: `gix` without its `parallel` feature is not safe to share between threads.

The repository is looked at again when the tab is shown (at most every 2 seconds), when the window gets the focus, when a file is saved under another name, and when the setting is switched on. Typing is debounced: the text is sent once, 0.3 s after the last key, and an answer for text that has changed since is thrown away. The comparison is the same line diff the compare view uses for large files, with a time limit of 0.4 s.

## How it is built

- `crates/core/src/git.rs`: the lookup (`GitCache::refresh`), the comparison (`GitCache::marks`) and the limits. `crates/core/src/git_guard.rs`: finding the repository and looking at its files before `gix` opens them.
- `src-tauri/src/lib.rs`: the commands `git_refresh`, `git_marks` and `git_forget`.
- `src/app/git.ts`: when to ask, the answers for the active tab, the messages; `src/editor/gitGutter.ts`: the strip in the margin; `src/ui/statusbar.ts`: the branch.
- Tests: the Rust tests in `git.rs` and `git_guard.rs` (real repositories made with the `git` program: tracked, untracked, no commits, detached, linked work tree, submodule, binary, big, encodings, line endings, case, damaged, corrupted, hostile and redirected repositories, a repository owned by another user (only when the tests run as root)), the two trap tests, the front end tests (`src/app/git.test.ts`, `src/editor/gitGutter.test.ts`, `src/lib/git.test.ts`) and `e2e/git.spec.ts` in Chromium and WebKit.
