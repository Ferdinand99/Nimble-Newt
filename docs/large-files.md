# Large files

Files above 256 MB open in the large-file viewer instead of the editor. The viewer never loads the whole file: it reads
the head to detect the encoding and line ending, then indexes the file in the background (one checkpoint per 1000 lines)
and reads the lines it shows in pages. Search, go to line and **follow** (like `tail -f`) work while it indexes.

Every encoding the editor knows works here, UTF-16 LE and BE included (with or without a byte order mark). In UTF-16 a
line break is a two-byte code unit at an even offset, and every offset the viewer uses stays on a code unit boundary.

## Editing

Once the whole file is indexed (the bar at the bottom says so), lines can be edited:

- **Double-click a line**, or press `Enter` or `F2` on the current line (the one last clicked, gone to or found), to edit
  it in place. `Escape` drops what was typed; clicking elsewhere or moving to another line keeps it.
- In the line: `Enter` splits it at the caret, `Backspace` at the start joins it with the line above, `Delete` at the
  end joins it with the line below, `↑` and `↓` move to the next line, `Ctrl/Cmd+Shift+K` deletes it.
- **Undo** and **Redo** (`Ctrl/Cmd+Z`, `Ctrl+Y` or `Cmd+Shift+Z`) take edits back one at a time; a Replace All is one
  step. Saving starts a new history: the saved file is what the edits are made to from then on.
- **Replace** (`Ctrl+H`, `Cmd+Alt+F` on macOS) adds a replace row to the find bar: **Replace** replaces the match that
  was found and finds the next one, **Replace All** replaces every match in the file. With a regular expression, `$1` and
  `${name}` in the replacement refer to groups.
- Lines that were changed and are not saved yet have a mark in the margin, and the tab shows the modified dot.
- **Save** and **Save As** write the edits (see below). Line ending and encoding conversions are not offered for large
  files.

Some lines cannot be edited in a one-line field, and the viewer says so instead of opening them: lines longer than 1 MB
(or cut in the view because they are longer than 4 MB), lines with a carriage return inside them (a one-line field would
lose it), and lines with bytes that are not valid in the file's encoding (editing them would replace those bytes).
Deleting such a line is fine, and Replace All leaves them alone and says how many it skipped. A UTF-16 file with an odd
number of bytes can only be read.

Editing and follow mode do not go together. Starting an edit, a Replace or an Undo stops follow mode; follow mode cannot
be started while there are unsaved edits, because following reads the file again and the edits refer to the file as it
was opened.

Every time the file is read again (follow mode picked up new lines, or a rotated log), the viewer's view of it gets a new
generation number. An edit, an Undo or Redo, a Replace All and a save carry the generation the lines on screen came from,
and are refused, changing nothing, when the file was read again since: an edit never lands on the lines of another
version. A Replace All that was scanning while the file was read again is refused the same way; run it again. The undo
history of a file without unsaved edits starts over when the file is read again.

### What stays as it was

Lines that were not edited are copied byte for byte when the file is saved: their line endings, a byte order mark, and
bytes that are not valid in the encoding stay exactly as they were. An edited line keeps the line ending it had; a new
line gets the line ending of the line it was split from or put next to, or the file's own (the one most of its head uses)
otherwise. The last line keeps having no line break when it had none. Saving a file whose edits were all undone writes
the same bytes it had.

### Edits are kept in memory, not across a restart

The edits live in memory until they are saved. They are not part of the restored session: they refer to lines of one
exact version of the file, which may be different (or gone) when the app starts again, and keeping a copy safely would
mean storing up to 64 MB per file. Closing a tab with edits asks to save them, and quitting asks too, also when the
session is restored.

## Memory

However large the file, memory stays bounded:

| What | At most |
|---|---|
| Typed and changed text, in the document and in the undo history together | 64 MB (every line counts 48 bytes besides its text) |
| Pieces (runs of the file's lines and typed lines) in the document and the history | 400,000, about 40 bytes each plus 8 for the line lookup |
| Undo steps | 10,000 |
| Line index | 8 bytes per 1000 lines (800 KB for a 10 GB file of 100-byte lines) |
| Reading, searching, saving | a few buffers of 8 MB or less, and one line of at most 4 MB at a time |

That is about 110 MB at most for the edits of a file of any size. When an edit would pass a limit, the oldest undo steps
are dropped first; when that is not enough the edit is refused with a message and nothing changes. Save the file to go
on. Search, count and Replace All stream through the file; Replace All collects the changed lines first and changes
nothing when they would not fit. Its undo step keeps only the lines it changed, and a typed line that is both in the text
and in the undo history is stored once (its text is shared and allocated to its exact length).

## Saving

Saving never writes into the original file:

1. Before anything is written, the file on disk is compared with the one that was opened, last saved or last read again
   by follow mode: its size, its modification time, its identity (device and inode, or volume and file index on Windows)
   and a CRC of 17 sampled 4 KB blocks. Data appended after the file was last read counts as a change too. When anything
   differs, the save stops and asks: **Overwrite** it with the edited version (data appended since it was read is then
   left out), **Save As** another file, or **Cancel** (the edits stay). Save As that picks the file itself asks the same.
2. The free space on the drive is checked against the exact size of the new file (plus 8 MB). Not enough: nothing is
   written, and the message says so.
3. A new file with a random name is created next to the target (never through an existing name or link), readable by
   the current user only while it is written (mode 0600 on Linux and macOS). The file's own
   lines are copied from the original, the edited lines are encoded, and the line index of the new file is built while it
   is written, so it need not be indexed again.
4. While copying, the save reads the whole original once, also the parts that were deleted, and checks its CRC-32
   against the one computed when the file was indexed. A file that another program changed in place while it was open
   (even when its size and time look the same) is never mixed into the result: the save stops and nothing is written
   (see below for what happens to the edits then).
5. The new file is flushed to the disk (`fsync`; on macOS `F_FULLFSYNC`) and gets the permissions of the file it
   replaces (for a new file, those of the file it was made from), just before the rename.
6. The file is compared with the one that was opened once more, then the new file is renamed over it in one step, and
   the folder is flushed where the system allows it.

| System | Replacing the file | Flushing the folder |
|---|---|---|
| Linux | `rename(2)`; the viewer's open handle keeps reading the old file until it lets go | `fsync` on the folder |
| macOS | `rename(2)`, as on Linux | `fsync` on the folder, best effort |
| Windows | a rename by handle with POSIX semantics (`FileRenameInfoEx`, replace if it exists), which works while the viewer has the original open (NTFS, Windows 10 1709 and later). Where the file system does not support it (FAT, some network shares), `MoveFileEx` with `MOVEFILE_WRITE_THROUGH`; replacing the original that is open then fails, and the message suggests Save As | `FlushFileBuffers` on the folder, best effort |

On any error (no room, a failed write, a changed file, cancelling the save) the original stays as it was, the temporary
file is removed, and the edits are kept, so the save can be tried again or the text saved somewhere else. A crash or a
power cut while saving leaves either the original or the complete new file, and at worst a stray temporary file next to
it (`.name.<random>.nimble-tmp`, readable by the current user only), never a cut-off file. On Windows a read-only file is
refused with a message that says so (Save As writes it elsewhere). If the file was written but cannot be read again
afterwards, the save counts as done and the tab opens the file anew.

### When another program rewrote the file

Many programs save by rewriting a file in place (a shell redirect, most Windows programs). Then the lines the edits
refer to are gone, and the edits cannot be saved into that file or under another name: the CRC check of step 4 refuses,
nothing is written, and the file shows a banner that it was changed in place. The edits stay, read-only, and
**Export Edits…** (in the banner, and in the message of the refused save) writes them out, built from the edits alone,
against the line numbers of the version that was opened. It is there for any file with unsaved edits, not only after a
refusal. There are two forms:

- **As a Patch (ed Script)**: an `ed` script (`c`, `d` and `a` commands with the new lines, last change first, a typed
  line that is a lone `.` written the way `diff -e` writes it). Next to it, `NAME.base.txt` names the version it applies
  to: file name, size, line count and CRC-32 of the opened version, encoding, byte order mark and line ending. Apply it to
  a copy of exactly that version with `patch -e copy.log edits.ed` (GNU patch runs `ed`, which has to be installed) or
  with `ed -s copy.log` (feed it the script, then `w` and `q`). On Windows, use WSL (or MSYS2 with `pacman -S ed`):
  Git for Windows has `patch` but no `ed`, so `patch -e` fails there.
- **As Text**: a UTF-8 text file with the same header, then every change with its line range in the opened version and
  the full new text (each new line after `> `), to apply by hand with any editor on any system, last change first.

An export never replaces the document's own file, and an existing `NAME.base.txt` is replaced only after asking.

Things to know before applying the patch:

- An `ed` script has no context. Applied to any other version than the one in the note (for example the rewritten file
  that is now on disk) it changes the wrong lines, without a warning. Check the size, line count and CRC-32 first
  (the note gives the CRC-32 in hex and in decimal: `crc32 FILE` prints the hex value, `cksum -a crc32b FILE` with GNU
  coreutils 9.6 or later the decimal one).
- `ed` ends the file with a line break, and a last line that had none gets a plain LF when lines are added after it
  (a save would give it the file's own ending). Otherwise the result is byte for byte what Save would have written.
- `ed` works on bytes split at every 0x0A, and the script is UTF-8 for a UTF-16 file: convert a UTF-16 copy to UTF-8
  first (`iconv -f UTF-16 -t UTF-8`), apply, and convert it back. With a UTF-8 byte order mark, `ed` sees the mark as part
  of line 1 (a change of line 1 drops it, lines put before line 1 go before it): remove the mark from the copy first and
  put it back afterwards.

A symbolic link stays a link: the file it points to is replaced. Like any save that writes a new file, it ends hard links
to the file, and on Windows the new file gets the permissions its folder gives new files.

## Tests

- `crates/core/src/largeedit/tests.rs`: random edits, undo, redo, Replace All, Replace and saves in nine encodings
  (UTF-8 with and without BOM, Windows-1252, ISO-8859-1, Shift_JIS, UTF-16 LE and BE with and without BOM) checked
  against a naive model of the file, including search and count over the edited text and the line index built while
  saving; byte-for-byte saves; outside changes (appended, changed in place with the time put back, touched, deleted);
  failed writes at several points; a save killed in a child process at random moments and in the middle of writing (the
  file is always the original or the complete new file); memory limits; and a generated file edited and checked line by
  line (64 MB in CI; `NN_BIG_MB=3072 cargo test -p nimble-core --release -- --ignored big_file` for a bigger one).
- `crates/core/src/largefile.rs`: the index and the readers in every encoding, UTF-16 included.
- `crates/core/tests/large_edit_review.rs`: an independent property test with a model of its own, written against the
  public API only, and the races with follow mode (the file read again while Replace All scans, after an append and after
  a rotation; Redo after a refresh), a save after follow mode picked up growth, the limits, a full drive (CI mounts a small
  file system for it) and a file rewritten in place.
- The module tests also cover the generation checks, the patch export (applied with a small `ed` in the test and compared
  with the model), a detached file, Replace All keeping only the changed lines for undo, the private temporary file, and a
  file that cannot be read again after its save.
- `crates/core/tests/large_edit_export.rs`: the patch export applied with the real GNU `patch -e` and `ed` (CI installs
  them) and compared with what Save writes, over random edits and typed lines that look like ed commands; the base note
  and the text export; every write with a stale generation; a detached document; the modes of a file made by Save As.
- `e2e/largeEdit.spec.ts`: the real front end in Chromium and WebKit, editing, saving, replacing and exporting in a
  generated file through the real Rust code (see `e2e/README.md`).
