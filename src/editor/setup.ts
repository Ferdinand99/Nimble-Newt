import { closeBrackets, closeBracketsKeymap, deleteBracketPair } from "@codemirror/autocomplete";
import { defaultKeymap, deleteLine, history, indentWithTab, insertBlankLine, moveLineDown, moveLineUp, copyLineDown, toggleComment, toggleBlockComment, undo, redo } from "@codemirror/commands";
import { bracketMatching, foldGutter, foldKeymap, indentOnInput, indentUnit, type LanguageSupport } from "@codemirror/language";
import { highlightSelectionMatches, search, selectNextOccurrence } from "@codemirror/search";
import { Compartment, EditorSelection, EditorState, type Extension, type Text } from "@codemirror/state";
import { crosshairCursor, drawSelection, dropCursor, EditorView, highlightActiveLine, highlightActiveLineGutter, highlightSpecialChars, keymap, lineNumbers, rectangularSelection } from "@codemirror/view";
import type { LanguageDef } from "../lib/languages";
import { addCursorAbove, addCursorBelow, columnSelect } from "./commands";
import { bookmarkExtension } from "./bookmarks";
import { createFindPanel } from "./findpanel";
import { gitFieldExtension, gitStripExtension } from "./gitGutter";
import { highlightExtension } from "./highlights";
import { clearMisses } from "./spellcheck";
import { recordable, recordingExtension, registerMacroCommand } from "./macroRecorder";
import { highlighting } from "./theme";
import { whitespace } from "./whitespace";

export interface ViewOptions {
  wrap: boolean;
  whitespace: boolean;
  completion: boolean;
  minimap: boolean;
  indent: { useTabs: boolean; size: number };
}

export const compartments = {
  language: new Compartment(),
  wrap: new Compartment(),
  whitespace: new Compartment(),
  indent: new Compartment(),
  minimap: new Compartment(),
  completion: new Compartment(),
  /** The strip for Git change markers; there only while the tab's file has a version in the last commit. */
  git: new Compartment(),
  /** Spell checking: the underlines and what asks the backend; there only while the tab is checked (see app/spell.ts). */
  spell: new Compartment(),
  /** Read-only while a Markdown tab shows only its rendered view (the editor is hidden then). */
  readOnly: new Compartment(),
};

/** Set once the minimap module has loaded; until then the minimap slot stays empty. */
let minimapExtension: Extension | null = null;
let completionExtension: Extension | null = null;
export function setCompletionExtension(e: Extension): void {
  completionExtension = e;
}
export function setMinimapExtension(e: Extension): void {
  minimapExtension = e;
}

let updateHandler: (u: import("@codemirror/view").ViewUpdate) => void = () => {};
export function onEditorUpdate(fn: typeof updateHandler): void {
  updateHandler = fn;
}

// Commands that macros can replay by name.
registerMacroCommand("selectNextOccurrence", selectNextOccurrence);
registerMacroCommand("deleteBracketPair", deleteBracketPair);
registerMacroCommand("addCursorAbove", addCursorAbove);
registerMacroCommand("addCursorBelow", addCursorBelow);
const colUp = registerMacroCommand("columnSelectUp", columnSelect(0, -1));
const colDown = registerMacroCommand("columnSelectDown", columnSelect(0, 1));
const colLeft = registerMacroCommand("columnSelectLeft", columnSelect(-1, 0));
const colRight = registerMacroCommand("columnSelectRight", columnSelect(1, 0));

const editorKeymap = keymap.of(recordable([
  { key: "Mod-d", run: selectNextOccurrence, preventDefault: true },
  { key: "Mod-/", run: toggleComment, preventDefault: true },
  { key: "Mod-Shift-a", run: toggleBlockComment, preventDefault: true },
  { key: "Alt-ArrowUp", run: moveLineUp, preventDefault: true },
  { key: "Alt-ArrowDown", run: moveLineDown, preventDefault: true },
  { key: "Mod-Shift-d", run: copyLineDown, preventDefault: true },
  { key: "Mod-Shift-k", run: deleteLine, preventDefault: true },
  { key: "Mod-Enter", run: insertBlankLine, preventDefault: true },
  { key: "Mod-Alt-ArrowUp", run: addCursorAbove, preventDefault: true },
  { key: "Mod-Alt-ArrowDown", run: addCursorBelow, preventDefault: true },
  { key: "Alt-Shift-ArrowUp", run: colUp, preventDefault: true },
  { key: "Alt-Shift-ArrowDown", run: colDown, preventDefault: true },
  { key: "Alt-Shift-ArrowLeft", run: colLeft, preventDefault: true },
  { key: "Alt-Shift-ArrowRight", run: colRight, preventDefault: true },
  indentWithTab,
]));

const base: Extension = [
  lineNumbers(),
  highlightActiveLineGutter(),
  highlightSpecialChars(),
  history(),
  foldGutter(),
  drawSelection(),
  dropCursor(),
  EditorState.allowMultipleSelections.of(true),
  indentOnInput(),
  highlighting,
  bracketMatching(),
  closeBrackets(),
  highlightActiveLine(),
  highlightSelectionMatches(),
  rectangularSelection(),
  crosshairCursor(),
  search({ top: true, createPanel: createFindPanel }),
  editorKeymap,
  keymap.of(recordable([...closeBracketsKeymap, ...defaultKeymap, ...foldKeymap])),
  recordingExtension,
  bookmarkExtension,
  gitFieldExtension,
  highlightExtension,
  EditorView.updateListener.of((u) => updateHandler(u)),
  EditorView.contentAttributes.of({ "aria-label": "Editor", spellcheck: "false", autocorrect: "off", autocapitalize: "off" }),
];

export function indentExtension(i: ViewOptions["indent"]): Extension {
  return [EditorState.tabSize.of(i.size), indentUnit.of(i.useTabs ? "\t" : " ".repeat(i.size))];
}

export function languageExtension(def: LanguageDef, support: Extension): Extension {
  const tokens = def.comment ? { commentTokens: { line: def.comment.line, block: def.comment.block && { open: def.comment.block[0], close: def.comment.block[1] } } } : null;
  return [support, tokens ? EditorState.languageData.of(() => [tokens]) : []];
}

export function dynamicExtensions(o: ViewOptions, lang: Extension = []): Extension[] {
  return [
    compartments.language.of(lang),
    compartments.wrap.of(o.wrap ? EditorView.lineWrapping : []),
    compartments.whitespace.of(o.whitespace ? whitespace : []),
    compartments.indent.of(indentExtension(o.indent)),
    compartments.completion.of(o.completion && completionExtension ? completionExtension : []),
    compartments.minimap.of(o.minimap && minimapExtension ? minimapExtension : []),
    compartments.git.of([]),
    compartments.spell.of([]),
    compartments.readOnly.of([]),
  ];
}

/** Shows or hides the strip for Git change markers. */
export function gitStripEffect(on: boolean) {
  return compartments.git.reconfigure(on ? gitStripExtension : []);
}

/** Starts spell checking with these settings (or stops it, with `null`). The underlines of the old settings go away. */
export function spellEffects(ext: Extension | null) {
  return [compartments.spell.reconfigure(ext ?? []), clearMisses.of(null)];
}

/** Makes an editor read-only (not editable, no commands that change the text) or editable again. */
export function readOnlyEffect(on: boolean) {
  return compartments.readOnly.reconfigure(on ? [EditorView.editable.of(false), EditorState.readOnly.of(true)] : []);
}

/** The full extension set for a secondary editor (comparison panes). */
export function editorExtensions(o: ViewOptions, lang: Extension = []): Extension {
  return [base, dynamicExtensions(o, lang)];
}

export function makeState(doc: string | Text, o: ViewOptions, lang: Extension = [], selection?: { anchor: number; head: number }): EditorState {
  const length = typeof doc === "string" ? doc.length : doc.length;
  const sel = selection ? EditorSelection.single(Math.min(selection.anchor, length), Math.min(selection.head, length)) : undefined;
  return EditorState.create({ doc, selection: sel, extensions: [base, dynamicExtensions(o, lang)] });
}

export function reconfigureEffects(o: ViewOptions) {
  return [
    compartments.wrap.reconfigure(o.wrap ? EditorView.lineWrapping : []),
    compartments.whitespace.reconfigure(o.whitespace ? whitespace : []),
    compartments.indent.reconfigure(indentExtension(o.indent)),
    compartments.completion.reconfigure(o.completion && completionExtension ? completionExtension : []),
    compartments.minimap.reconfigure(o.minimap && minimapExtension ? minimapExtension : []),
  ];
}

export { undo, redo };
export type { LanguageSupport };
