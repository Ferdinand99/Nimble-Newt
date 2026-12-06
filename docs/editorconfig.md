# EditorConfig

Nimble Newt follows [EditorConfig](https://editorconfig.org) files. A `.editorconfig` next to your files (or in any folder above them) sets the indentation, line endings, encoding and saving rules of the files below it, so the editor behaves the same for everyone who works on a project.

## What is used, and when

When a file is **opened**:

| Property | Effect |
| --- | --- |
| `indent_style` | Tabs or spaces for the tab. |
| `indent_size`, `tab_width` | The width of one indent step (and of a tab). `indent_size = tab` uses `tab_width`. Sizes from 1 to 16 are supported. |

What a file does not set stays as it was: the indentation is still guessed from the text.

### Line endings and encoding: never converted behind your back

`end_of_line` and `charset` decide the line ending (`lf`, `crlf`, `cr`) and encoding (`utf-8`, `utf-8-bom`, `utf-16le`, `utf-16be`, `latin1`) of **new** files. A file that already exists keeps the line ending, encoding and byte order mark it has, because saving it with others would rewrite every line (or add or drop the BOM) for a one-character fix.

- When the config asks for something else than an existing file has, a yellow **Convert to EditorConfig: CRLF** button appears in the status bar and a message says what the file has and what the config asks for. Only that button converts: the tab is then marked as modified and the file is rewritten when you save. (The line ending and encoding are not part of the editor's undo history; to go back, choose the old value in the status bar, or reopen the file.)
- A config may be taken at once when that changes nothing in the file: the line ending for a file with no line break, the encoding for an empty file (no bytes at all: a file that is only a byte order mark keeps it), and `latin1` or `utf-8` for plain ASCII text (the same bytes).
- The message that names the difference appears when you open a file, not again for the tabs the app restores from the last session; the status bar button is there for both.
- A **new file** (an untitled tab saved with Save As) takes everything the config of its folder says: line ending, encoding, indentation, and the saving rules below. Save As of a tab that already has a file does not convert it.
- **Compare with Saved Version** names a difference in line ending or encoding between the file on disk and the tab in a note above the comparison, so a pending conversion cannot go unseen.
- `latin1` is real ISO-8859-1 (every byte is the character with the same number; ISO-8859-1 is also in the list of encodings, and the large-file viewer reads it too). A character it cannot hold, such as the euro sign, is reported as lost when you save, as with any other encoding.

When a file is **saved**:

| Property | Effect |
| --- | --- |
| `trim_trailing_whitespace = true` | Spaces and tabs at the end of every line are removed. |
| `insert_final_newline = true` | The text ends with a line break (an empty file stays empty). |
| `insert_final_newline = false` | The text does not end with a line break. |

The rules are applied to the text in the editor first, as one edit that is its own step in the undo history (one undo brings back what you typed), so what you see is what is written. The `.editorconfig` files are read again at every save, so a change in them takes effect without reopening the tab. Trailing whitespace is found by a scan from the end of each line, so a line with a very long run of spaces does not slow the save down.

Opening a file never marks it as modified.

## The status bar and the switch

While an `.editorconfig` sets something for the active tab, the status bar shows an **EditorConfig** label; the tooltip names the files that were used. Click it to open the settings.

**Settings → Files → Use EditorConfig** turns the whole feature off. Open tabs keep the indentation they have, a line ending or encoding that the config set without changing the file goes back to what the file has, the config is not read again and saves leave the text alone.

## Search, sections and mistakes

The search for `.editorconfig` files starts in the folder of the file and goes up until a file says `root = true` (or the top of the drive). Files nearer the file win. Section names (`[*.py]`, `[{a,b}.txt]`, `[file{1..3}.txt]`, `[lib/**.rs]` and so on) follow the specification. They match **case-sensitively on every system**, as the reference implementations do: `[Makefile]` does not match a file called `makefile`, also on Windows and macOS.

The files are only ever read, never created or changed. A file that cannot be used is ignored as a whole and a message tells you why (once per problem and session): a line that is not valid, a file that is not text, a file larger than 1 MB, something that is not a regular file. The size and type are checked on the file that is opened (on Unix it is opened without waiting, so a pipe put in place of the file is refused instead of blocking), and reading stops at the limit. A known property with a value that cannot be used is ignored with a message too: this includes `indent_size = 2 # two`, because EditorConfig has no comments after a value (the comment is part of the value; put it on a line of its own). Values the editor cannot show (an indent size of 0 or above 16) are ignored as well. A broken `.editorconfig` never stops a file from opening or saving.

Files opened in the large-file viewer are not affected.

## How it is built

The Rust core (`crates/core/src/editorconfig.rs`) uses the [`ec4rs`](https://crates.io/crates/ec4rs) crate (Apache-2.0) for parsing and matching, adds the walk up the folders with the limits above, and returns plain settings. The `open_file` command returns them next to the file, whose line ending and encoding are always the ones it has; `editorconfig_for` answers the same for a path before a save. The front end (`src/lib/editorconfig.ts`, `src/app/workspace.ts`) applies the indentation, decides what may be taken without changing the file and what has to wait for the Convert button, and applies the two saving rules.
