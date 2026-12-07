# Split view

The editor area can be split in two, side by side or one above the other. Each side is an editor with its own tab, cursor and scroll position, and both can be edited.

## What the focus does

The side that has the keyboard focus is "the active tab": the status bar (position, language, encoding, line ending, spelling, Git branch), the window title, the dirty marker in the strip, Save, Save As, Compare with Saved Version and every other command act on its tab. Clicking into the other side, or **Focus the Other Side** (`F6`), moves that. The side that has the focus has a thin line along its top edge.

## Putting a tab on a side

- **Drag** a tab out of the strip over the editor area: the left and right halves (top and bottom when the split is stacked) light up, and the tab goes to the one it is dropped on. Without a split this opens one; the tab that was shown goes to the other side.
- **Move to the Other Side** (the tab's context menu or the palette) sends the active tab to the other side. The two tabs trade places. Without a split it opens one, with the next tab (or a new empty one, if it is the only tab) on the side that is left.
- **Show Two Tabs Side by Side…** picks a tab to show next to the active one.
- **Split View: Side by Side** and **Top and Bottom** open the split with a second view of the active tab (see below). Choosing the same one again closes it; choosing the other changes the layout.
- A tab from the strip goes into the side that has the focus. A tab the other side already shows is not shown twice: the focus goes to that side. Next Tab and Previous Tab skip the tab on the other side. A tab on the other side is marked in the strip.
- **Close Split View** keeps the tab of the side that has the focus. The other tab stays open.

The divider can be dragged, or focused (it comes between the two editors in the focus order) and moved with the arrow keys, Home and End; Enter puts it back in the middle.

## Shortcuts

**Focus the Other Side** is `F6` (the usual key for going to the next pane). **Move to the Other Side** has no default shortcut: `Ctrl+Alt+<letter>` can be AltGr+letter on Windows and Linux keyboards that type a character with it (µ on a Nordic one), `⌘⌥M` is a macOS system shortcut, `Shift+F6` is "the previous pane" in many programs, and a Ctrl+K chord would take Ctrl+K away from every tab. Use the palette or the tab's menu, or drag the tab. Close Split View has no shortcut either.

## One tab on both sides

When both sides show the same tab, the second editor is a copy. The copy has no undo history of its own, and a change is passed on exactly as the editor that made it produced it (no input rule runs twice). What is typed in either goes into one text: edits appear on both sides at once, the tab is dirty once, saving writes that one text, and Undo and Redo act on one history whichever side has the focus. Each side keeps its own cursor and scroll position. When one side then shows another tab, the other side keeps the tab with its text and undo history.

## Nothing is lost

- Closing a tab on either side asks about unsaved changes as usual. The side it was on shows the next tab; when only the other side's tab is left, the split closes.
- Save, Save All, the check for changes made by other programs (reload, keep, conflict on save) and the encoding and line ending commands work on tabs on either side.
- The session stores the layout (orientation, the tab of each side, which side has the focus and how much room the first side has) next to the tabs. The text of every tab with unsaved changes is stored too, whichever side it is on. After a restart both sides come back as they were. A split that no longer fits the tabs (a tab that is gone, a file that is large now) opens as one editor, and no tab or text is dropped.
- Settings that change the editor (word wrap, whitespace, indentation) apply to both sides at once. Spell checking and the Git margin follow the tab of each side.

## If the two views get out of step

The second view of a tab is kept in step with the first by passing every change on. This is not known to fail, but if a change made in the second view could not be applied to the text of the tab, nothing is dropped: that text is put in a new tab called "Recovered text from <name>" and a warning says so. The tab itself is left as it was. Save the recovered tab, or copy what you need from it, and close it.

## What does not take part

- **Large files** (the large-file viewer, which can be edited line by line) have the whole editor area to themselves. A large tab cannot be put on a side, and showing one closes the split (the tab of the side that had the focus stays). The layout is not restored when the viewer is left again.
- **The Markdown reading views** (Split and Read) need the whole area as well. A Markdown tab that is put on a side is shown as the editor, and switching a tab on a side to Split or Read closes the split.
- **Comparison views** close the split when they open, and opening the split closes a comparison.
