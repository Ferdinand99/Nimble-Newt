# Spell checking

Nimble Newt underlines misspelled words in Markdown and plain text. It works offline: the dictionaries are part of the program, nothing is downloaded, and no text leaves the computer.

## Using it

- **What is checked.** Markdown and plain text tabs, by default. Source code is left alone; a switch in Settings (**Also check code**) checks the comments and strings of code too. Names in code are skipped in any case.
- **Corrections.** Right-click an underlined word: the menu offers corrections, **Add to dictionary** and **Ignore until the program is closed**. The same is in the palette and in the Language menu, under **Spelling**: **Spelling Suggestions for Word at Cursor** and **Add Word at Cursor to Dictionary**.
- **Language.** The status bar shows the dictionary of the tab (it is only there for tabs that are checked). Click it to pick another dictionary, switch checking off for this tab, or go back to the setting. The choice is remembered in the session. Tabs that have not picked one use **Spelling language** in Settings; **Automatic** follows the interface language (Norwegian Bokmål for Norwegian, English (US) for English), and uses English (US) when there is no dictionary for the interface language.
- **Switch it off.** **Check spelling** in Settings, or the command **Toggle Spell Checking**.
- **My dictionary.** Words you add are saved in a plain text file per language, one word per line, in the app's data folder under `spelling/` (`en-US.txt`, `en-GB.txt`, `nb.txt`). **Open My Dictionary** (Language, Spelling, or the status bar menu) opens it in a tab. You can edit it by hand, for example to remove a word: the change takes effect at the next check, without a restart. The file is written atomically (a temporary file that replaces the old one), is private to your user account on macOS and Linux, and is never sent anywhere.

## What is skipped

In prose a word is not checked when it is: part of a web address, an e-mail address or a file path; written with digits or an underscore (`x86`, `snake_case`, hex numbers); camelCase or PascalCase; written in capitals (`HTTP`); a single letter; joined to other words by a dot (`file.txt`); longer than 64 letters; preceded by a backslash (an escape such as `\n`), `@`, `#`, `$`, `%`, `&` or `<`; or in a script the dictionaries do not cover (Greek, Cyrillic, Chinese and so on). A hyphenated word is right when each of its parts is.

In Markdown, code spans, code blocks, HTML, comments, link addresses and front matter (`---` or `+++` at the top) are left out as well. In code (when it is switched on) only comments and strings are looked at.

## How it stays fast

- Only the part of the text that is on screen, with about two screens of margin on each side, is checked: at most 60,000 characters, cut at whole lines. A 5 MB file costs the same as a small one.
- Checking waits until typing has paused for 0.4 s (0.15 s after scrolling), and the answer for text that has changed meanwhile is dropped. The word the caret is in is not underlined until the caret leaves it.
- The words are judged in the backend (Rust), off the interface thread, one call per pass. A language is loaded the first time it is used and then kept.
- Markdown and code are only told apart from prose once the syntax tree reaches the checked text; until then (for a moment after opening a tab, or far down in a very big file) checking waits, and goes ahead without after about three seconds.

The backend also has its own limits: 200,000 characters per call, 1,000 misspellings per call, words over 64 characters are skipped, 8 suggestions per word, 50,000 words and 2 MB for a user dictionary.

Measured on the build machine (release build, one core): decoding and loading a dictionary takes 9 ms for English and 124 ms for Norwegian; checking 60,000 characters of English takes 1.4 ms; corrections take 15 to 20 ms in English and 0.35 to 0.55 s in Norwegian (the right-click menu waits at most 1.5 s for them and opens without if they are late). Memory: about 3 MB per English dictionary and 41 MB for Norwegian, once loaded. In the editor, preparing the text of one pass of a 5 MB Markdown file takes 12 to 50 ms. (`cargo test -p nimble-core --release spell::tests::perf -- --ignored --nocapture` prints the backend numbers.)

## The checker

The checker is [Spellbook](https://github.com/helix-editor/spellbook) 0.4, a Rust library that reads Hunspell dictionaries (`.dic` and `.aff` files). It is licensed under the MPL-2.0, a copyleft that applies to Spellbook's own files only. The MPL-2.0 names the GNU AGPL version 3 as a "Secondary License" (section 1.12), so a program under the AGPL-3.0 may combine with it, and `MPL-2.0` was already on the licence allowlist of `about.toml` and `deny.toml`. Nimble Newt does not change Spellbook's files; the licence text and the source link are in `THIRD-PARTY-NOTICES`, is maintained by the Helix editor project, and has no dependencies beyond `hashbrown` and `foldhash`. Other options were looked at: `zspell` (a licence that crates.io lists as non-standard, and no release since June 2024), and Hunspell itself through bindings (`hunspell-rs`, last released in 2022; Hunspell is C++ under a GPL/LGPL/MPL tri-licence, and a binding needs a C++ build and unsafe code at every call).

Norwegian writes compound words as one word, and the word list holds whole word forms, not rules for compounds. For a language marked as compounding (`compounds: true` in `crates/core/src/spell.rs`, Norwegian only for now), a word that is not listed is also right when it is two to four listed words written together (each at least three letters, with a linking `s` or `e` allowed), so `sommerferiehus` is not flagged. This accepts some mistakes that happen to split into words; that is the price of not flagging every compound.

## The dictionaries

They are files in `crates/core/dictionaries/`, compiled into the program (gzip-compressed, decoded the first time a language is used). Adding a language means adding its three files and an entry in `LANGUAGES`; it also needs its licence in `notices-extra.json` (THIRD-PARTY-NOTICES is made from it), which the notices check enforces.

| Dictionary | Source | Licence | Size in the program |
| --- | --- | --- | --- |
| English (US), `en-US` | SCOWL Hunspell `en_US` 2020.12.07 (Kevin Atkinson), packaged by [wooorm/dictionaries](https://github.com/wooorm/dictionaries) at commit `8cfea406b505e4d7df52d5a19bce525df98c54ab` (`dictionaries/en`) | SCOWL licence (permissive, with the Ispell BSD licence and notices for the sources it is made from); `crates/core/dictionaries/en-US/LICENSE.txt` | 191 KB |
| English (UK), `en-GB` | SCOWL Hunspell `en_GB-ise` 2020.12.07, the same commit (`dictionaries/en-GB`) | the same | 191 KB |
| Norsk bokmål, `nb` | `no/nb_NO.dic` of [LibreOffice/dictionaries](https://github.com/LibreOffice/dictionaries) at commit `32b006a2c22a4ac7e8ed3f03346f7b3d85a970a4` (version 3.0, 708,615 word forms) | CC BY 4.0 (Ordbanken, Nasjonalbiblioteket), CLARIN PUB +BY (nyordslister, CLARINO Bergen), words of the year collected from Språkrådet; `crates/core/dictionaries/nb/LICENSE.txt` | 1.9 MB |

SHA-256 of the files as they were downloaded (before they were compressed):

| File | SHA-256 |
| --- | --- |
| `en/index.dic` (en-US) | `f0b1a234bd178bdd01875b2a392a9647f888b8fe879f79c52aae62c2759b3647` |
| `en/index.aff` (en-US, and en-GB) | `8ae1f19d4840d957728ad90555d5a8dff6cc5c046279c95ff0c00fc0a0136c7b` |
| `en-GB/index.dic` | `869fe17ba4ee4b5401c60a666ee2d6a3dcc237f460b7294435df1cc6a799aa57` |
| `no/nb_NO.dic` | `aadaf9ea6b437b4edada54a2084e1c8dc00029addc6dfb4e15637f8e798dacc1` |

### Why these, and not others

- The English lists are permissive: the SCOWL licence and the Ispell BSD licence (with clause 4 removed) only ask that the notices are kept, which `THIRD-PARTY-NOTICES` does.
- The Norwegian word list of this LibreOffice version is made from Ordbanken (CC BY 4.0) and from word lists under CLARIN PUB +BY, which allows copying, distribution, compilations and modified versions, and asks for attribution; neither puts a condition on the program that uses the list. CC BY 4.0 material may be used in a work under the GPL version 3 (the AGPL-3.0 is built on it), and the list is data that is read, not code that is linked. Both licences, with the sources and the commit, are in `THIRD-PARTY-NOTICES`.
- The **affix file** of that LibreOffice package (and the older Norwegian dictionaries, including the one that the `dictionary-nb` npm package carries) comes from the spell-norwegian project under the **GNU GPL version 2 only**, which cannot be combined with the AGPL-3.0. It is not used. The word list needs no rules (it holds full forms), so Nimble Newt has its own small `nb_NO.aff` (keyboard layout and letter order for suggestions), written from scratch.
- Not included: Norwegian Nynorsk (`nn_NO.dic` of the same package has the same licences and would add about 1.2 MB; it is left out until someone asks), and every language whose dictionary is under the GPL-2.0-only, an unclear licence, or a licence that has not been read. Dictionaries are never fetched at run time.

If a licence turns out to be wrong, remove the dictionary's folder, its `LANGUAGES` entry and its `vendored` entry in `notices-extra.json`, and run `scripts/notices.sh`.

## Where the code is

- `crates/core/src/spell.rs`: the tokeniser, the checker, the user dictionaries, and their tests.
- `src-tauri/src/lib.rs`: the commands `spell_languages`, `spell_check`, `spell_suggest`, `spell_add`, `spell_ignore`, `spell_user_dictionary`.
- `src/editor/spellcheck.ts`: which text is sent, the underlines, the debounce and the right-click hook.
- `src/app/spell.ts`: which tabs are checked and in which language, the menu on a word, the commands.
- `src/lib/spell.ts`: the decisions that need no editor (which dictionary, which tabs).
- `e2e/spell.spec.ts`: the whole thing in Chromium and WebKit with a stand-in backend.
