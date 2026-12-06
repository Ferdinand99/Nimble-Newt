# EditorConfig

Nimble Newt follows [EditorConfig](https://editorconfig.org) files. A `.editorconfig` next to your files (or in any folder above them) sets the indentation, line endings, encoding and saving rules of the files below it, so the editor behaves the same for everyone who works on a project.

## What is used, and when

When a file is **opened**:

| Property | Effect |
| --- | --- |
| `indent_style` | Tabs or spaces for the tab. |
| `indent_size`, `tab_width` | The width of one indent step (and of a tab). `indent_size = tab` uses `tab_width`. Sizes from 1 to 16 are supported. |
| `end_of_line` | The line ending the tab uses (`lf`, `crlf`, `cr`). |
| `charset` | The encoding the file is written back with (`utf-8`, `utf-8-bom`, `utf-16le`, `utf-16be`, `latin1`). |

What a file does not set stays as it was: the indentation is still guessed from the text, and the encoding and line ending are still detected.

`charset` never changes what the file says. It is taken only when it reads the very same text as the detected encoding (for example a file with or without a byte order mark, or ASCII text called `latin1`). A declaration that would turn the text into something else, such as `utf-8` for a file that is really Windows-1252, is ignored. `latin1` is read as Windows-1252, the way browsers do.

When a file is **saved**:

| Property | Effect |
| --- | --- |
| `trim_trailing_whitespace = true` | Spaces and tabs at the end of every line are removed. |
| `insert_final_newline = true` | The text ends with a line break (an empty file stays empty). |
| `insert_final_newline = false` | The text does not end with a line break. |

The rules are applied to the text in the editor first, as one edit that can be undone, so what you see is what is written. The `.editorconfig` files are read again at every save, so a change in them takes effect without reopening the tab.

Opening a file never marks it as modified, even when its line ending or encoding differs from what the config asks for; the change is written with the next save.

## The status bar and the switch

While an `.editorconfig` sets something for the active tab, the status bar shows an **EditorConfig** label; the tooltip names the files that were used. Click it to open the settings.

**Settings → Files → Use EditorConfig** turns the whole feature off. Open tabs keep the indentation they have, but the config is not read again and saves leave the text alone.

## Search, sections and mistakes

The search for `.editorconfig` files starts in the folder of the file and goes up until a file says `root = true` (or the top of the drive). Files nearer the file win. Section names (`[*.py]`, `[{a,b}.txt]`, `[lib/**.rs]` and so on) follow the specification.

The files are only ever read, never created or changed. A file that cannot be used is ignored as a whole and a message tells you why (once per problem and session): a line that is not valid, a file that is not text, a file larger than 1 MB, something that is not a regular file. Values the editor cannot show (an indent size of 0 or above 16) are ignored too. A broken `.editorconfig` never stops a file from opening or saving.

Files opened in the large-file viewer are not affected.

## How it is built

The Rust core (`crates/core/src/editorconfig.rs`) uses the [`ec4rs`](https://crates.io/crates/ec4rs) crate (Apache-2.0) for parsing and matching, adds the walk up the folders with the limits above, and returns plain settings. The `open_file` command applies `end_of_line` and `charset` and returns the rest; `editorconfig_for` answers the same for a path before a save. The front end applies the indentation (`src/lib/editorconfig.ts`) and the two saving rules.
