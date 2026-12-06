# Compare

## Compare with Saved Version

**Tools, Compare, Compare with Saved Version** (also in the command palette) opens the comparison view with the file on disk on the left and the text in the editor on the right. It answers "what did I change since the last save?" without saving first.

- The left side is read only. The right side is the tab itself: edits made there go straight into it.
- The apply button next to a change copies it from the file into the tab, that is it undoes that change in the editor. Nothing is written to disk; the tab is saved the usual way.
- **Next** and **Previous** (`F7` and `Shift+F7`) step through the differences. **Close** returns to the editor. Switching tabs closes the comparison too.
- When the text in the editor matches the file, the view says "The files are identical."

### What it needs

A tab whose text comes from a file. For a tab without a name there is no saved version, so the command is left out of the palette and greyed out in the native menu; if a shortcut or a click still gets through, a message says to save the file first. A file open in the large-file viewer is not compared this way (the viewer is read only and has no editor text), but **Compare Two Files on Disk** works for it.

### What the notices above the comparison say

- **Changed on disk.** The file was modified after the tab read or saved it (usually by another program). The left side shows what is on disk now. Applying a change affects the tab only, and saving still asks before it overwrites a newer file.
- **Deleted on disk.** Only for a file that is really gone. The left side shows the version from when the tab last read or saved the file, as the best saved version that is left. A file that cannot be looked at for another reason (access denied, a share that is offline) is not called deleted: a message gives the reason and no comparison opens. The same for a file that cannot be read.
- **Damaged characters.** When the file on disk is not valid in the encoding it was opened with, the characters that could not be read are shown as the replacement character. The apply buttons are switched off for that comparison, so a damaged character cannot be copied into the tab and saved.
- **Another line ending or encoding.** When the file on disk has other line endings than the tab (the tab was converted, or a config asks for them) or the tab is set to another encoding than the file has, the notice says what the file has and what a save would write. The text comparison itself ignores line endings, so this note is what keeps such a change from going unseen.

### Encoding

The file is read with the encoding it had when the tab last read it (detected when the file was opened, or the one you chose with "Reopen with encoding"), or the tab's encoding when the tab last wrote it. It is not the tab's current encoding: "Convert to" changes that without changing the file, and the session keeps it, so a tab that was converted and not saved still reads the file correctly after a restart. The note about another encoding is left out when the bytes would be the same anyway (plain ASCII text as UTF-8 or ISO-8859-1). Line endings are ignored in the comparison: a file with Windows line endings is compared line by line with the same text in the editor.

### Starting it twice

Running the command again, also while it is still reading the file, replaces the comparison that is open or about to open. There is only ever one comparison, and Close and switching tabs always close it.

### Large files

When either side is over about 2 million characters the comparison runs in the Rust diff and the view lists the changed blocks (with a preview of both sides) instead of showing two editors, like the other comparisons do. Apply buttons are not available there; double-click a block to jump to the place of that block in the editor (for a removed block, where it was removed).
