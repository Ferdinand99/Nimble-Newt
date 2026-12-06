# Git in the margin and the branch in the status bar

When a file is inside a Git repository, Nimble Newt shows the name of the branch in the status bar and marks the lines you changed since the last commit in the margin. It only **reads** the repository. It never starts Git (or any other program) and never writes to the repository.

It supports **plain repositories only**: a real `.git` folder in the folder of the file or in one above it. It does not follow anything a repository points to (other folders, links, other repositories), which is what keeps it from being sent to another computer or to files nobody looked at. Linked work trees, submodules and repositories with shared objects, a moved work tree, references in the reftable format or links inside `.git` get no markers and a short message.

## What you see

- **Status bar.** The branch `HEAD` points to (`main`, `feature/x`). When `HEAD` points straight at a commit, the first characters of the commit and "(detached)". In a repository without a commit yet, the branch name and "(no commits yet)". The tooltip says whether the margin has markers for this file and, when it has none, why. The branch is shown for every file in a repository that could be read, also when the file itself gets no markers. Characters in a branch name that change how text is drawn (the direction of text, invisible and control characters) are left out, and a very long name is cut.
- **Margin.** A thin strip next to the line numbers, only for a file that has a version in the last commit.
  - A green bar: the line was added.
  - A blue bar: the line was changed.
  - A small red triangle above a line: lines were removed there (below the last line when the lines were removed from the end).

  The shapes differ as well as the colours, and every marker has a tooltip. The markers follow the text while you type and are worked out again about 0.3 s after you stop typing. They are measured against the last commit, not against the saved file: saving does not clear them, committing does (the next time the window gets the focus, or the tab is shown again).
- **Settings → Files → Show Git changes** turns the markers and the branch off for every tab. Nothing is read then.

The margin has no markers (and the tooltip of the branch says why) when the file is not in the last commit (a new file, an ignored file, a repository with no commits), when the file in the last commit is binary or a link, or when it is too big (below). A message appears, once for the tab, when the repository is not used at all.

## What is supported, and what is not

A repository is used when, starting in the folder of the file and going up, the first `.git` is a **folder** (not a file, not a link) that has a `HEAD` file and `objects` and `refs` folders, and:

- the repository and the folder around it belong to the user of the program (as with Git when `safe.directory` does not list it; on Windows drives that cannot tell who owns a file, such as FAT and exFAT volumes, count as not belonging to the user), and are not on a network drive or network file system (NFS, SMB, CIFS, AFS, AFP, WebDAV, autofs: found by the type of the drive or file system);
- it has no `commondir` or `gitdir` file (those make a linked work tree), no `objects/info/alternates` with anything in it (shared objects), no `core.worktree` in `config` or `config.worktree`, whatever the value, and no `extensions.refStorage` other than `files` (the reftable format of Git 2.45 and later);
- it has no `tags`, `heads` or `remotes` entry directly in `.git` (a plain repository has none; `gix` would look there for a branch that is missing, see below);
- a `multi-pack-index` in `objects/pack` names only packs of that folder: every name is `pack-<id>.idx`, and that index and its `.pack` are in the folder;
- no part of the path from the folder around `.git` down to a file that is read is a symbolic link (or, on Windows, a junction), and neither is any entry of `objects`, of a loose-object folder in it (`objects/00` to `objects/ff`) or `index`. The links are looked at, never followed. A loose-object folder named with an upper-case letter (`objects/1A`) is not supported: Git never makes one, and where the file system ignores case (macOS, Windows) it is the folder `gix` reads as `objects/1a`;
- `objects` and its loose-object folders have at most 200 000 entries in all (Git packs loose objects when there are about 6 700); a repository with more gets the "too large" message. An entry that is gone between the listing and the look at it (a `git gc` or `repack` running alongside) is passed over, and a repository that fails the checks is checked once more right away, so such a moment does not switch the markers off.

A `.git` that is a file starting with `gitdir:` (linked work trees, submodules), or is a link, gets the message "linked work trees and submodules". A repository with shared objects, `core.worktree`, the reftable format, a `multi-pack-index` that names other files, `tags`, `heads` or `remotes` in `.git`, or links inside `.git` gets the message "this repository's configuration". A repository owned by someone else or on a network drive gets its own message. A folder called `.git` that is not a repository (no `HEAD`, `objects` or `refs`) is passed over, and the search goes on above it; a repository further up is not looked at once a repository was found.

Nothing named by the repository is followed, so there is no path to another computer to judge: no `gitdir:` line, no `commondir`, no `core.worktree`, no link, no alternates. The only text checked is the path of the file's own folder, which must not start with `\\`, `//`, `/net`, `/Network` or `/afs`.

### What is read, and how it is kept to that

Read: `.git/HEAD`, the branch file `HEAD` names (and the ones it points to), `.git/config` and `.git/config.worktree` if they exist, `.git/packed-refs` (when the branch is not a loose file), the list of `.git/objects/pack`, the `multi-pack-index` there and the packs it names, the list of `.git/objects` and of its loose-object folders, and the objects (loose and in packs) on the way: the commit that `HEAD` names, the trees on the path to the file, and the one file, with the objects a packed object is stored as a change of (which can be loose objects). `gix` also looks at whether `.git/index` is there (it does not read it).

`HEAD` and the branch are resolved by the program itself, from the loose reference files and `packed-refs`; `gix` is only given the id of the commit and asked for objects. When a branch is missing, `gix` would look for it in more places than Git does (`.git/tags/<name>`, `.git/heads/<name>`, `.git/remotes/<name>` and `.git/remotes/<name>/HEAD`) and read what it finds without a limit, so it is never asked, and a repository that has those folders is not supported either. A branch that is neither a loose file nor in `packed-refs` has no commits yet.

Not read, and nothing that depends on it is used: the index, `.gitattributes`, `.gitignore`, hooks, the system, global and user configuration, `include` and `includeIf` in the configuration, replacement objects (`refs/replace`), the environment variables Git reads (`GIT_DIR`, `GIT_CONFIG_*`, `GIT_OBJECT_DIRECTORY` and so on), and `safe.directory`.

The program looks at those files itself (`crates/core/src/git_guard.rs`) before `gix` does, and then opens exactly the `.git` folder it looked at, with `open_path_as_is`: `gix` takes the path as the git folder and never turns to another folder (it does that otherwise, when it does not accept a `.git`, and would read a folder that nobody looked at). The checks:

- every file that is read is a regular file, opened without waiting (a pipe or device would make the lookup wait for ever), and not bigger than 64 KB (`HEAD`, a branch), 1 MB (the configuration) or 256 MB (`packed-refs`); the pack folder has at most 4096 entries, all regular files; every loose object is a regular file, and one that is looked up directly (the commit, a tree, the file) is at most 64 MB. A loose object that is only the base of a change in a pack has no size limit of its own: `gix` maps it into memory without reading it all, and what it may unpack is limited to 64 MB (see Limits);
- the configuration is read with the parser `gix` uses, for `core.worktree`, in every way it can be written;
- after opening, the git folder `gix` reports is the one that was checked, and it has no common folder of its own;
- the names in a `multi-pack-index` are read with the parser `gix` uses and must be packs of the folder (`gix` would otherwise open whatever a name says, an absolute path or one with `..` included).

A test (Linux, `git::traced` in `crates/core/src/git.rs`) runs lookups in repositories of every supported kind under `strace` and fails when anything inside `.git` is opened, looked at or listed that the checks did not look at first, or when a path names another computer. CI runs it with `strace` installed and does not let it skip.

What this does not cover: the checks and `gix` open the same files one after the other, so something that swaps a file between the two (a program on this computer that is racing the editor) is not caught; such a program could do worse without the editor.

## Limits

- A file bigger than 2 MB (the version in the last commit, or the text in the editor) gets no markers. A message says so once for the tab. When the text gets smaller again the markers come back.
- A repository whose pack files are together bigger than 4 GB is switched off with the same kind of message. Looking up one file does not depend on the size of the repository (only the objects on the path to the file are read), so this is a guard and not a cost estimate.
- An object stored as a chain of more than 512 changes in a pack (Git makes chains of at most 50 and allows 4095), or objects whose chains add up to more than 1024 in one lookup, are not read: such a chain is slow to put together, and a few kilobytes of pack can make one take minutes. The memory one object may take while it is put together, the objects it is a change of included, is 64 MB.
- Files in the large-file viewer and tabs without a file have none.
- Only the last commit (`HEAD`) is compared with. Changes that are staged but not committed are not told apart from other changes, and the index is not read.
- If the repository does not answer within 5 seconds (a cold disk, an overloaded drive), the tab goes without markers and a message says so once. It is asked again later: after 1 minute, then after 5 minutes, then every 15 minutes, whenever the tab is shown or the window gets the focus, and never while an earlier call has not come back. In the program, a second lookup in a repository that is still being read (two tabs of one repository, switched quickly) waits for the first one to finish; after 6 seconds it gives up and has no markers, and by then the tab has had the 5 second message.
- A partial clone that lacks the object has no markers (nothing is ever fetched), and repositories that use a SHA-256 object format or something else the reader does not know are treated as unreadable.
- On Windows and macOS, where `Readme.md` and `README.md` are the same file, a file whose name differs from the one in the commit only in case still matches (when exactly one entry does). On other systems names are compared as they are. A file name that Git stores in another Unicode form than the file system uses (macOS) is not matched.

## Line endings and encodings

The version in the last commit is decoded with the encoding the tab has for the file on disk (the detected one, or the one you chose with Reopen with Encoding), the same way the tab itself was read, and a byte order mark is ignored. Line endings are ignored on both sides: a file with `\r\n` in the work tree and `\n` in the commit (`core.autocrlf`), or the other way round, has no changed lines. No filters from `.gitattributes` are applied (that would run programs; see below): the stored bytes are compared.

A missing final line break counts as a change of the last line, as in `git diff` ("No newline at end of file"): a file that has one in the work tree and not in the commit, or the other way round, has its last line marked as changed.

## Why no program can be started

Git runs programs for many things that a repository's own files can ask for: `core.fsmonitor`, `core.sshCommand`, `core.pager`, `core.editor`, `core.hooksPath` and hooks, `diff.external`, `filter.*.clean/smudge/process` (named in `.gitattributes`), `credential.helper`, `gpg.program`, `uploadpack.packObjectsHook`, aliases, and remote URLs of the form `ext::`. Opening a repository you got from somewhere else in an editor must not run any of that. This is how it is kept so:

1. **No `git` program.** The `git` command is never used; the code reads the repository itself with [`gix`](https://github.com/GitoxideLabs/gitoxide) (gitoxide, pure Rust, MIT OR Apache-2.0).
2. **Few features.** `gix` is used with `default-features = false` and only `sha1`. Off: attributes and filters, credential helpers and prompts, the network clients and transports (HTTP, SSH), status, the index, blob diff and merge, signing, work tree changes, and the editor and command helpers.
3. **Isolated options.** The repository is opened with `Permissions::isolated()` (see `open_options` in `crates/core/src/git.rs`): no configuration from outside the repository, no environment variables, no `include`, and, the one place where `gix` would run `git` itself (asking an installation for its configuration), switched off. Two settings are given through the API, so the repository's own configuration cannot change them: the most memory one object may take (64 MB, delta bases included) and no replacement objects.
4. **Nothing but a lookup is called.** The code opens the repository, reads `HEAD`, walks the trees to one file and reads that blob. No other part of `gix` is used.
5. **A test with a trap.** `crates/core/tests/git_no_spawn.rs` (Linux and macOS) and `crates/core/tests/git_no_spawn_windows.rs` (Windows) build a repository whose configuration, attributes, hooks and `include` file name a program at every place Git would run one, put a fake `git` (and `ssh`, an editor, a pager, a credential helper, a signing program, a filter, a file system monitor) first in `PATH`, set every environment variable that makes Git run something, and then look files up. Each program leaves a line in a log file; the test fails when the log exists. The Windows version makes the fakes as `.exe` (copies of the test program) and as `.cmd` and `.bat` files, sets `PATHEXT`, and puts a fake Git for Windows where `gix` looks for `git.exe`. Both fail, as they should, when the lookup is opened with the git installation's configuration switched on: checked on a Linux, a macOS and a Windows runner, where the fake `git` is called with `config -lz --show-origin`.
6. **A check of the system calls.** Run the Unix test binary under `strace -f -e trace=execve,execveat` (see the top of the test file for the steps). The result of the check made for this feature: one `execve`, the test binary itself, and no other process.
7. **The crates.** `cargo tree -e features` shows what is compiled: `gix-object` without `signature`, `gix-diff` without `blob`, and `gix` without `command`, `attributes`, `credentials`, `blocking-network-client` or any transport. That leaves three places that can start a program, all in code that this module does not reach: `gix-transport` (with `gix-command`), which starts `ssh` or `git-upload-pack` when a remote is connected to; `gix-command` itself; and `gix-path`, which can start `git` (for the configuration of an installation, switched off by point 3) or a shell. `gix-protocol`, which pulls in `gix-transport`, is a mandatory dependency of `gix` 0.91: the features cannot remove it. Nothing in this module connects to a remote, runs a command line or asks for a shell. Run `grep -rn "Command::new\|\.spawn()"` over the sources of the crates in `cargo tree` to see the same list.
8. **A guard in CI.** `scripts/check-gix-features.mjs` runs on `cargo tree -p nimble-newt -p nimble-core --target all -e features` (the app, because Cargo works out the features of a package for the whole build of the app, and every target) and fails when a `gix` crate or feature appears that is not on the reviewed list. `scripts/test-gix-features-fail.sh` proves that a feature switched on from `src-tauri` is seen, and that the check fails because of that feature.

## Damaged and hostile repositories

The files of a repository are input from outside, so the reader is tested with:

- a `.git` that is empty, points nowhere, or is binary garbage; a `HEAD` that is garbage, empty, a link to a device, or names a missing branch; a branch that points to nothing; a configuration that cannot be parsed; an unknown object format; missing objects; loose objects that are garbage, cut short or empty;
- files that are too big (`HEAD`, a branch, `commondir`, `config`, `packed-refs`, a `.git` file, a loose object) and pipes in place of `HEAD`, a branch, the configuration, `packed-refs`, `commondir`, a pack index and a loose object: each gives "no markers" within seconds, and the oversized ones are refused before `gix` is opened;
- a branch that is missing, with a 6 GB file, a pipe or a link to another folder where `gix` would also look for it (`.git/tags`, `.git/heads`, `.git/remotes`): an answer within seconds, nothing read from there; a fresh repository still shows its branch with "no commits yet";
- a `multi-pack-index` that names `/net/...`, `../...`, `\\server\share\...`, a pack that is not in the folder, or a pack whose index or pack file is gone; a packed object stored as a change of a loose object whose folder or file is a link, or a pipe, or in a loose-object folder named in upper case; a reftable repository; packs and loose objects that disappear while they are listed;
- a pack of a few hundred bytes (made by the test, not kept as a file) in which the blob is a chain of deltas on a base that claims 6 GB: without the memory limit this allocates the 6 GB, with it the lookup fails in milliseconds; and a chain of 700 small deltas, which is refused, next to one of 20, which is read; the budget of changes for one lookup;
- a folder laid out like a bare repository (with a work tree on another computer in its configuration, alternates, a pipe as `HEAD`, a huge branch file) around a `.git` that is a file, a link, a folder with a `commondir`, or not a repository: the folder is never opened, whatever `gix` thinks of the `.git`;
- a pack folder with thousands of entries, `alternates`, every spelling of `core.worktree` (key on the header line, continued lines, quoting, several sections, `config.worktree`), a `commondir` or `gitdir` file, and symbolic links to local folders and to the places where other computers are connected (`/net`, `//host`) in `.git`, `HEAD`, `config`, `refs`, `objects`, a branch, `packed-refs`, `objects/pack`, `alternates`, `index`, and a loose object folder: each is not supported, and `gix` is never opened;
- a good repository inside a hostile one (alternates, a pipe or a huge file where `HEAD` is): the inner one is used;
- many rounds of flipping, cutting and inserting bytes in random files of a repository with loose and packed objects (the fuzz-style test).

In these cases the result is "no markers" and no panic. This is a list of what was tried and not a proof: a flaw in `gix` on input that nobody tried could still end the program, because a panic in a release build ends it (`panic = "abort"`). That is why the likely inputs are tested and the dangerous ones (sizes, pipes, redirects) are checked before `gix` sees them, instead of being caught afterwards.

## Where the work happens

The repository is read in a background thread of the backend, never in the page. The `HEAD` version of each open file is kept in memory (at most 24 files, 2 MB each) so typing only sends the text and compares it. The answer of a lookup (branch, whether there are markers) is kept as long as every file that decides it is the same (a hash of `.git/HEAD`, the branch files and the configuration, and the time and size of `packed-refs`), so a tab that is shown again does not open the repository again. Only answers that follow from the commit are kept (a file in it, not in it, not text, too big): a repository that was unreadable, too big or not trusted is looked at again every time, because it can be fine the next time without a file changing. The opened repository itself cannot be kept: `gix` without its `parallel` feature is not safe to share between threads.

The repository is looked at again when the tab is shown (at most every 2 seconds), when the window gets the focus, when a file is saved under another name, and when the setting is switched on. Typing is debounced: the text is sent once, 0.3 s after the last key, and an answer for text that has changed since is thrown away. The comparison is the same line diff the compare view uses for large files, with a time limit of 0.4 s.

## How it is built

- `crates/core/src/git.rs`: the lookup (`GitCache::refresh`), the comparison (`GitCache::marks`) and the limits. `crates/core/src/git_guard.rs`: finding the repository and looking at its files before `gix` opens them.
- `src-tauri/src/lib.rs`: the commands `git_refresh`, `git_marks` and `git_forget`.
- `src/app/git.ts`: when to ask, the answers for the active tab, the messages; `src/editor/gitGutter.ts`: the strip in the margin; `src/ui/statusbar.ts`: the branch.
- Tests: the Rust tests in `git.rs` and `git_guard.rs` (real repositories made with the `git` program: tracked, untracked, no commits, detached, linked work tree, submodule, binary, big, encodings, line endings, case, damaged, corrupted, hostile and unsupported repositories, a repository owned by another user (only when the tests run as root)), the two trap tests, the front end tests (`src/app/git.test.ts`, `src/editor/gitGutter.test.ts`, `src/lib/git.test.ts`) and `e2e/git.spec.ts` in Chromium and WebKit.
