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

While a file has unsaved edits, follow mode is not available: following reads the file again, and the edits refer to the
file as it was opened.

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
nothing when they would not fit.

## Saving

Saving never writes into the original file:

1. Before anything is written, the file on disk is compared with the one that was opened (or last saved): its size, its
   modification time, its identity (device and inode, or volume and file index on Windows) and a CRC of 17 sampled 4 KB
   blocks. When anything differs, the save stops and asks: **Overwrite** it with the edited version, **Save As** another
   file, or **Cancel** (the edits stay).
2. The free space on the drive is checked against the exact size of the new file (plus 8 MB). Not enough: nothing is
   written, and the message says so.
3. A new file with a random name is created next to the target (never through an existing name or link). The file's own
   lines are copied from the original, the edited lines are encoded, and the line index of the new file is built while it
   is written, so it need not be indexed again.
4. While copying, the save reads the whole original once, also the parts that were deleted, and checks its CRC-32
   against the one computed when the file was indexed. A file that another program changed in place while it was open
   (even when its size and time look the same) is never mixed into the result: the save stops and nothing is written.
5. The new file is flushed to the disk (`fsync`; on macOS `F_FULLFSYNC`) and gets the permissions of the file it
   replaces.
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
it (`.name.<random>.nimble-tmp`), never a cut-off file.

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
- `e2e/largeEdit.spec.ts`: the real front end in Chromium and WebKit, editing, saving and replacing in a generated file
  through the real Rust code (see `e2e/README.md`).
