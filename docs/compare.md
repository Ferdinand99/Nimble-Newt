# Compare

## Compare with Saved Version

**Tools, Compare, Compare with Saved Version** (also in the command palette) opens the comparison view with the file on disk on the left and the text in the editor on the right. It answers "what did I change since the last save?" without saving first.

- The left side is read only. The right side is the tab itself: edits made there go straight into it.
- The apply button next to a change copies it from the file into the tab, that is it undoes that change in the editor. Nothing is written to disk; the tab is saved the usual way.
- **Next** and **Previous** (`F7` and `Shift+F7`) step through the differences. **Close** returns to the editor. Switching tabs closes the comparison too.
- When the text in the editor matches the file, the view says "The files are identical."

### What it needs

A tab whose text comes from a file. For a tab without a name there is no saved version, so the command is left out of the palette and greyed out in the native menu; if a shortcut or a click still gets through, a message says to save the file first. A file open in the large-file viewer is not compared this way (the viewer is read only and has no editor text), but **Compare Two Files on Disk** works for it.

### When the file changed or is gone

The view says so in a notice above the comparison:

- **Changed on disk.** The file was modified after the tab read or saved it (usually by another program). The left side shows what is on disk now. Applying a change affects the tab only, and saving still asks before it overwrites a newer file.
- **Deleted on disk.** The left side shows the version from when the tab last read or saved the file, as the best saved version that is left.

### Encoding and line endings

The file is read with the encoding of the tab. If that gives damaged text (it is not valid in that encoding) or the tab's encoding was changed since the file was read, the encoding is detected again, the way it is when the file is opened. Line endings are ignored in the comparison: a file with Windows line endings is compared line by line with the same text in the editor.

### Large files

When either side is over about 2 million characters the comparison runs in the Rust diff and the view lists the changed blocks (with a preview of both sides) instead of showing two editors, like the other comparisons do. Apply buttons are not available there; double-click a block to jump to it in the editor.
