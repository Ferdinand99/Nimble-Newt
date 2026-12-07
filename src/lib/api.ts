import { Channel, invoke } from "@tauri-apps/api/core";
import type { EditorConfigInfo } from "./editorconfig";
import type { SplitMeta } from "./sides";

/** An encoding label such as "UTF-8" or "Shift_JIS"; the full list comes from `api.listEncodings()`. */
export type Encoding = string;
export interface EncodingInfo {
  label: string;
  group: string;
}
export type Eol = "LF" | "CRLF" | "CR";
/** Offered directly in menus; everything else is reached through "Other…". */
export const COMMON_ENCODINGS: Encoding[] = ["UTF-8", "UTF-8 BOM", "UTF-16 LE", "UTF-16 BE", "Windows-1252"];

let encodingList: Promise<EncodingInfo[]> | null = null;
/** All supported encodings (cached). */
export const listEncodings = (): Promise<EncodingInfo[]> => (encodingList ??= invoke<EncodingInfo[]>("list_encodings"));
export const EOLS: Eol[] = ["LF", "CRLF", "CR"];

export interface OpenedFile {
  path: string;
  text: string;
  encoding: Encoding;
  eol: Eol;
  lossy: boolean;
  mtimeMs: number;
  size: number;
  /** Present only when `openFile` was asked to read the `.editorconfig` files. */
  editorconfig?: EditorConfigInfo;
}
export interface WriteResult {
  mtimeMs: number;
  lossy: boolean;
}
export type FileStatus = { kind: "exists"; mtimeMs: number } | { kind: "missing" } | { kind: "error"; message: string };
export interface TabMeta {
  id: string;
  path: string | null;
  title: string;
  encoding: Encoding | null;
  eol: Eol | null;
  language: string | null;
  dirty: boolean;
  selectionAnchor: number;
  selectionHead: number;
  scrollTop: number;
  scrollLeft: number;
  savedMtimeMs: number | null;
  bookmarks?: number[];
  /** Markdown view of the tab ("split" or "read"); missing or null means "edit". */
  mdView?: string | null;
  /** The encoding the file on disk has, as the tab last read or wrote it; missing in older sessions. */
  diskEncoding?: Encoding | null;
  /** The spell checking language picked for the tab ("off" for none); missing or null follows the setting. */
  spellLang?: string | null;
}
export interface SessionMeta {
  tabs: TabMeta[];
  active: string | null;
  /** The two sides of the split view; missing or null for a single editor. Older sessions lack it. */
  split?: SplitMeta | null;
}
export interface RestoredTab extends TabMeta {
  buffer: string | null;
}
export interface RestoredSession {
  tabs: RestoredTab[];
  active: string | null;
  /** What the session said about the split view. Not trusted: the front end checks it against the tabs. */
  split?: unknown;
}

export interface SearchOptions {
  root: string;
  query: string;
  regex: boolean;
  caseSensitive: boolean;
  wholeWord: boolean;
  include: string;
  exclude: string;
  respectGitignore: boolean;
  includeHidden: boolean;
}
export interface Match {
  line: number;
  column: number;
  length: number;
  preview: string;
  previewOffset: number;
  replaced: string | null;
}
export interface FileMatches {
  path: string;
  mtimeMs: number;
  matches: Match[];
}
export interface SearchReport {
  files: FileMatches[];
  totalMatches: number;
  filesScanned: number;
  filesSkippedBinary: number;
  truncated: boolean;
}
export interface ReplaceReport {
  filesChanged: number;
  replacements: number;
  skipped: string[];
  errors: string[];
}

export interface UpdateInfo {
  version: string;
  notes: string;
  date: string | null;
}
export type UpdateErrorKind = "offline" | "invalidSignature" | "notConfigured" | "badManifest" | "other";
export interface UpdateFailure {
  kind: UpdateErrorKind;
  message: string;
}
export type DownloadEvent = { event: "progress"; chunk: number; total: number | null } | { event: "finished" };

export interface ExtManifest {
  id: string;
  name: string;
  version: string;
  description: string;
  author: string;
  minAppVersion?: string | null;
  main: string;
  permissions: string[];
  contributes: { commands: { id: string; title: string }[]; menus?: unknown[]; panels?: { id: string; title: string }[] };
}
/** What reviewing a package gives: the manifest to show and a hash of its files; the install must get both back. */
export interface InspectedExtension {
  manifest: ExtManifest;
  packageHash: string;
}
/** An installed extension as it is started: its script and the permissions of the manifest that was checked with it. */
export interface LoadedExtension {
  script: string;
  permissions: string[];
}
export interface InstalledExtension {
  manifest: ExtManifest;
  enabled: boolean;
  dir: string;
  builtin: boolean;
}
/** Why this version of the app cannot install a catalogue entry. */
export type CatalogUnsupported = { kind: "newerApp"; detail: string } | { kind: "permission"; detail: string };
/** An entry of the signed catalogue index (see `crates/core/src/catalog.rs`). */
export interface CatalogEntry {
  id: string;
  name: string;
  description: string;
  author: string;
  /** SPDX licence expression of the extension, as the catalogue states it. */
  license: string;
  version: string;
  minAppVersion?: string | null;
  permissions: string[];
  /** The address of the package; shown nowhere and never sent back: the backend looks the entry up by id and version. */
  url: string;
  sha256: string;
  size: number;
  unsupported: CatalogUnsupported | null;
  /** A word of the name or author mixes the Latin, Cyrillic or Greek alphabet (how a name is made to look like another). */
  mixedScript: boolean;
}
export interface CatalogListing {
  indexVersion: number;
  generated: string;
  extensions: CatalogEntry[];
  /** Entries of the signed index that were left out because they break a rule. */
  skipped: { id: string; version: string; reason: string }[];
}
/** Why the catalogue could not be used: a `kind` to write a sentence for, and the backend's own details. */
export interface CatalogFailure {
  kind: string;
  message: string;
}
/** A package from the catalogue that is downloaded, checked against the index and reviewed, waiting for the user's yes. */
export interface PreparedPackage {
  path: string;
  inspected: InspectedExtension;
}

/** A dictionary that ships with the program (see `crates/core/src/spell.rs`). */
export interface SpellLanguage {
  id: string;
  name: string;
}
/** A misspelled word: where it is in the text that was sent, in UTF-16 units (the editor's own positions). */
export interface SpellMiss {
  start: number;
  end: number;
}
export interface SpellReport {
  misses: SpellMiss[];
  /** The text was cut, or there were too many misspellings to report. */
  truncated: boolean;
}

/** What is known about a file and its Git repository (see `crates/core/src/git.rs`). */
export type GitFileState = "noRepo" | "untrusted" | "broken" | "refused" | "linkedTree" | "unsupportedConfig" | "tracked" | "untracked" | "unsupported" | "tooLarge" | "repoTooLarge";
export interface GitStatus {
  state: GitFileState;
  /** The branch `HEAD` points to; when detached, the first characters of the commit. */
  branch: string | null;
  detached: boolean;
  /** The branch has no commit yet. */
  unborn: boolean;
}
export type GitMarkKind = "added" | "changed" | "removed" | "removedEnd";
/** A run of marked lines; `line` is 1-based, `len` is 1 for the two removal kinds. */
export interface GitMark {
  kind: GitMarkKind;
  line: number;
  len: number;
}
export interface GitMarks {
  state: GitFileState;
  marks: GitMark[];
  timedOut: boolean;
}

export interface Hunk {
  kind: "added" | "removed" | "changed";
  aStart: number;
  aLen: number;
  bStart: number;
  bLen: number;
}
export interface Comparison {
  hunks: Hunk[];
  aLines: number;
  bLines: number;
  addedLines: number;
  removedLines: number;
  identical: boolean;
  timedOut: boolean;
}
export interface DiffOptions {
  whitespace: "exact" | "trailing" | "edges" | "all";
  ignoreCase: boolean;
  timeoutMs: number;
}
export interface FileComparison {
  id: number;
  comparison: Comparison;
  eolA: Eol;
  eolB: Eol;
}

export interface LargeOpenInfo {
  path: string;
  size: number;
  encoding: Encoding;
  eol: Eol;
  bomLen: number;
}
export interface IndexStatus {
  indexedBytes: number;
  indexedLines: number;
  size: number;
  done: boolean;
  totalLines: number | null;
  reset: boolean;
}
export interface LargeOpened {
  id: number;
  info: LargeOpenInfo;
  status: IndexStatus;
  edit: LargeEditState;
}
export interface LineText {
  text: string;
  truncated: boolean;
  offset: number;
  /** Changed or put in, and not saved yet. */
  edited: boolean;
}
/** What the large-file viewer may do (see nimble_core::largeedit). */
export interface LargeEditState {
  editable: boolean;
  /** Why it cannot edit now: the index is not complete, a save runs, a UTF-16 file has an odd number of bytes, or the file was changed in place by another program (the edits can only be exported then). */
  reason: "indexing" | "saving" | "oddLength" | "detached" | null;
  /** The version of the file the state belongs to: sent back with every edit, so an edit of lines of a version that was read again since (follow mode) is refused. */
  generation: number;
  /** The generation of the last read that started the file over (rotated, truncated or rewritten): an edit of lines shown before it is never moved onto the new version. */
  resetGeneration: number;
  dirty: boolean;
  lines: number | null;
  canUndo: boolean;
  canRedo: boolean;
  changes: number;
  /** New after every edit, undo and redo (and for a new set of edits), 0 without edits: the same number means the same edits. */
  revision: number;
  usedBytes: number;
  limitBytes: number;
  saving: boolean;
}
/** A line handed out for editing; `reason` says why it cannot be edited. */
export interface LargeEditLine {
  text: string;
  editable: boolean;
  reason: "long" | "cr" | "invalid" | null;
}
export interface LargeSaved {
  info: LargeOpenInfo;
  status: IndexStatus;
  edit: LargeEditState;
  mtimeMs: number;
}
/** A failed edit or save of a large file. */
export interface LargeFailure {
  kind: "conflict" | "space" | "limit" | "lossy" | "stale" | "detached" | "reopen" | "cancelled" | "other";
  message: string;
}
export interface LinesChunk {
  first: number;
  lines: LineText[];
  available: boolean;
  eof: boolean;
  totalLines: number | null;
}
export interface LargeQuery {
  pattern: string;
  regex: boolean;
  caseSensitive: boolean;
  wholeWord: boolean;
}
export interface LargeHit {
  line: number;
  column: number;
  length: number;
  byteOffset: number;
  preview: string;
  wrapped: boolean;
}

export type HashAlgorithm = "md5" | "sha1" | "sha256" | "sha512";
export interface Digest {
  algorithm: HashAlgorithm;
  hex: string;
}

export interface FolderEntry {
  name: string;
  path: string;
  isDir: boolean;
  size: number;
}

export const api = {
  listDir: (path: string, showHidden: boolean, respectGitignore = true) => invoke<FolderEntry[]>("list_dir", { path, showHidden, respectGitignore }),
  findFiles: (root: string, query: string, limit: number, showHidden: boolean, respectGitignore = true) => invoke<string[]>("find_files", { root, query, limit, showHidden, respectGitignore }),
  fileMeta: (path: string) => invoke<{ size: number; large: boolean }>("file_meta", { path }),
  lfOpen: (path: string, encoding: Encoding | null = null) => invoke<LargeOpened>("lf_open", { path, encoding }),
  lfStatus: (id: number) => invoke<IndexStatus>("lf_status", { id }),
  lfRead: (id: number, first: number, count: number, maxChars: number) => invoke<LinesChunk>("lf_read", { id, first, count, maxChars }),
  /** `op` names this search for `lfCancel`; ids are chosen by the caller (see `LargeOps`). */
  lfSearch: (id: number, query: LargeQuery, from: { line: number; column: number }, direction: "forward" | "backward", op: number) => invoke<LargeHit | null>("lf_search", { id, query, from, direction, op }),
  lfCount: (id: number, query: LargeQuery, op: number) => invoke<number>("lf_count", { id, query, op }),
  /** Cancels the search or count `op`; without `op` every one running on the file. */
  lfCancel: (id: number, op: number | null = null) => invoke<void>("lf_cancel", { id, op }),
  lfRefresh: (id: number) => invoke<IndexStatus>("lf_refresh", { id }),
  lfEditState: (id: number) => invoke<LargeEditState>("lf_edit_state", { id }),
  lfLine: (id: number, line: number) => invoke<LargeEditLine>("lf_line", { id, line }),
  /** Replaces lines `[first, first + count)` with `lines`: one undo step. */
  lfEdit: (id: number, generation: number, first: number, count: number, lines: string[]) => invoke<LargeEditState>("lf_edit", { id, generation, first, count, lines }),
  lfUndo: (id: number, generation: number, redo: boolean) => invoke<{ state: LargeEditState; line: number } | null>("lf_undo", { id, generation, redo }),
  lfReplace: (id: number, generation: number, query: LargeQuery, line: number, column: number, replacement: string) =>
    invoke<{ state: LargeEditState; line: number; column: number }>("lf_replace", { id, generation, query, line, column, replacement }),
  lfReplaceAll: (id: number, generation: number, query: LargeQuery, replacement: string, op: number) =>
    invoke<{ state: LargeEditState; lines: number; replacements: number; skipped: number }>("lf_replace_all", { id, generation, query, replacement, op }),
  /** Saves the edits; with `path`, to another file (Save As). Without `force` a file that changed on disk (also one named by `path`) is not overwritten. `generation` may be left out by a caller that never showed the lines. */
  lfSave: (id: number, generation: number | null, path: string | null, force: boolean, op: number) => invoke<LargeSaved>("lf_save", { id, generation, path, force, op }),
  /** Writes the edits as a patch (an `ed` script against the file as it was opened) to `path`; the number of changes in it. */
  /** An existing `PATH.base.txt` is replaced only with `replaceNote` (otherwise a "conflict" failure). */
  lfExportPatch: (id: number, path: string, replaceNote = false) => invoke<number>("lf_export_patch", { id, path, replaceNote }),
  /** Writes the edits as text (every changed region with its line range in the opened version and the new text) to `path`. */
  lfExportText: (id: number, path: string) => invoke<number>("lf_export_text", { id, path }),
  lfSaveProgress: (id: number) => invoke<[number, number]>("lf_save_progress", { id }),
  lfCheck: (id: number) => invoke<{ changed: boolean; missing: boolean }>("lf_check", { id }),
  lfClose: (id: number) => invoke<void>("lf_close", { id }),
  hashText: (text: string, algorithms: HashAlgorithm[]) => invoke<Digest[]>("hash_text", { text, algorithms }),
  hashFile: (path: string, algorithms: HashAlgorithm[]) => invoke<Digest[]>("hash_file", { path, algorithms }),
  compareText: (a: string, b: string, options: DiffOptions) => invoke<Comparison>("compare_text", { a, b, options }),
  compareFiles: (a: string, b: string, options: DiffOptions) => invoke<FileComparison>("compare_files", { a, b, options }),
  compareLines: (id: number, side: "a" | "b", start: number, len: number) => invoke<string[]>("compare_lines", { id, side, start, len }),
  compareClose: (id: number) => invoke<void>("compare_close", { id }),
  /** With `editorconfig`, the backend also reads the `.editorconfig` files: their line ending and encoding apply, the rest comes back in `editorconfig`. */
  openFile: (path: string, defaultEol: Eol, editorconfig = false) => invoke<OpenedFile>("open_file", { path, defaultEol, editorconfig }),
  /** What the `.editorconfig` files say about a file right now (read only; problems come back as warnings). */
  editorconfigFor: (path: string) => invoke<EditorConfigInfo>("editorconfig_for", { path }),
  /** The branch and the `HEAD` version of a file; read only, never starts a program. `encoding` is the file's encoding on disk. */
  gitRefresh: (path: string, encoding: Encoding) => invoke<GitStatus>("git_refresh", { path, encoding }),
  /** The markers for the text in the editor against what `gitRefresh` found. */
  gitMarks: (path: string, text: string) => invoke<GitMarks>("git_marks", { path, text }),
  gitForget: (path: string) => invoke<void>("git_forget", { path }),
  /** The dictionaries that ship with the program (nothing is downloaded). */
  spellLanguages: () => invoke<SpellLanguage[]>("spell_languages"),
  /** The misspelled words of a text. The first call for a language decodes its word list, which takes a moment. */
  spellCheck: (lang: string, text: string) => invoke<SpellReport>("spell_check", { lang, text }),
  spellSuggest: (lang: string, word: string) => invoke<string[]>("spell_suggest", { lang, word }),
  /** Adds the word to the user's dictionary of the language (a text file in the data folder); `false`: it was there. */
  spellAdd: (lang: string, word: string) => invoke<boolean>("spell_add", { lang, word }),
  /** Accepts the word until the program is closed. */
  spellIgnore: (lang: string, word: string) => invoke<void>("spell_ignore", { lang, word }),
  /** The user's dictionary file of the language (created empty when there is none). */
  spellUserDictionary: (lang: string) => invoke<string>("spell_user_dictionary", { lang }),
  openFileAs: (path: string, encoding: Encoding, defaultEol: Eol) => invoke<OpenedFile>("open_file_as", { path, encoding, defaultEol }),
  saveFile: (path: string, text: string, encoding: Encoding, eol: Eol, expectedMtimeMs: number | null, allowLossy = false) => invoke<WriteResult>("save_file", { path, text, encoding, eol, expectedMtimeMs, allowLossy }),
  fileMtimes: (paths: string[]) => invoke<(number | null)[]>("file_mtimes", { paths }),
  /** Whether a path exists, is gone, or could not be looked at (access denied and the like). */
  fileStatus: (path: string) => invoke<FileStatus>("file_status", { path }),
  sessionLoad: () => invoke<RestoredSession>("session_load"),
  sessionSave: (meta: SessionMeta) => invoke<void>("session_save", { meta }),
  bufferWrite: (id: string, text: string) => invoke<void>("buffer_write", { id, text }),
  bufferDelete: (id: string) => invoke<void>("buffer_delete", { id }),
  docRead: (name: string) => invoke<string | null>("doc_read", { name }),
  docWrite: (name: string, json: string) => invoke<void>("doc_write", { name, json }),
  searchFolder: (options: SearchOptions, replacement: string | null) => invoke<SearchReport>("search_folder", { options, replacement }),
  replaceInFolder: (options: SearchOptions, replacement: string, targets: { path: string; mtimeMs: number }[]) => invoke<ReplaceReport>("replace_in_folder", { options, replacement, targets }),
  takePendingPaths: () => invoke<string[]>("take_pending_paths"),
  setExtensionMenu: (locale: string, items: { id: string; label: string }[]) => invoke<void>("set_extension_menu", { locale, items }),
  sandboxStage: (html: string, kind: "worker" | "panel" = "worker") => invoke<string>("sandbox_stage", { html, kind }),
  sandboxRelease: (id: string) => invoke<void>("sandbox_release", { id }),
  extList: () => invoke<{ extensions: InstalledExtension[]; problems: string[] }>("ext_list"),
  extInspect: (path: string) => invoke<InspectedExtension>("ext_inspect", { path }),
  extInstall: (path: string, allowSame: boolean, expected: InspectedExtension) => invoke<ExtManifest>("ext_install", { path, allowSame, expected }),
  /** The only request to the catalogue the page can make: fetch, verify and list the signed index. */
  catalogOpen: () => invoke<CatalogListing>("catalog_open"),
  catalogPrepare: (id: string, version: string) => invoke<PreparedPackage>("catalog_prepare", { id, version }),
  catalogDiscard: (path: string) => invoke<void>("catalog_discard", { path }),
  /** CI only: true when the build was pointed at a catalogue on this computer, so the self-test runs the catalogue too. */
  catalogSelftestEnabled: () => invoke<boolean>("catalog_selftest_enabled"),
  extRemove: (id: string) => invoke<void>("ext_remove", { id }),
  extSetEnabled: (id: string, enabled: boolean) => invoke<void>("ext_set_enabled", { id, enabled }),
  extLoad: (id: string) => invoke<LoadedExtension>("ext_load", { id }),
  extStorageGet: (id: string, key: string) => invoke<unknown>("ext_storage_get", { id, key }),
  extStorageSet: (id: string, key: string, value: string) => invoke<void>("ext_storage_set", { id, key, value }),
  extStorageRemove: (id: string, key: string) => invoke<void>("ext_storage_remove", { id, key }),
  /** A local image of an open Markdown document as a data: URL; only files inside the document's folder. */
  mdLocalImage: (docPath: string, src: string) => invoke<string>("md_local_image", { docPath, src }),
  /** Asks the user (in a dialog of the backend) whether the document may load remote images. */
  mdAllowRemote: (docPath: string, count: number) => invoke<boolean>("md_allow_remote", { docPath, count }),
  /** A tab was closed: the backend forgets the document and the user's consent for its images. */
  mdForget: (docPath: string) => invoke<void>("md_forget", { docPath }),
  /** A remote https image as a data: URL, once the user allowed remote images for the document. */
  mdRemoteImage: (docPath: string, url: string) => invoke<string>("md_remote_image", { docPath, url }),
  /** Opens an http, https or mailto link of an open document in the system's default program. */
  openExternal: (docPath: string, url: string) => invoke<void>("open_external", { docPath, url }),
  /** Greys out or enables a native menu entry; the backend remembers it for rebuilt menus. */
  setMenuItemEnabled: (id: string, enabled: boolean) => invoke<void>("set_menu_item_enabled", { id, enabled }),
  setLocale: (locale: string) => invoke<void>("set_locale", { locale }),
  appReady: (stages: Record<string, number>) => invoke<boolean>("app_ready", { frontendMs: performance.now(), stages }),
  selftestDone: (ok: boolean, message: string) => invoke<void>("selftest_done", { ok, message }),
  restartApp: () => invoke<void>("restart_app"),
  checkUpdate: () => invoke<UpdateInfo | null>("check_update"),
  installUpdate: (onEvent: (e: DownloadEvent) => void) => {
    const ch = new Channel<DownloadEvent>();
    ch.onmessage = onEvent;
    return invoke<void>("install_update", { onEvent: ch });
  },
};

/** Tauri rejects with the Err value: a string, or the serialized UpdateFailure object. */
export function errorMessage(e: unknown): string {
  if (typeof e === "string") return e;
  if (e && typeof e === "object" && "message" in e) return String((e as { message: unknown }).message);
  return String(e);
}
