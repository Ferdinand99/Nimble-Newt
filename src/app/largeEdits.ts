import { h } from "../lib/dom";
import { t } from "../lib/i18n";
import { openSheet } from "../ui/dialog";
import { workspace, type Doc } from "./workspace";

/** Large files whose edits the user chose to drop, with the revision of their edits then. */
export type DroppedEdits = Map<Doc, string>;

/**
 * The revision of the edits of a large file: the backend hands out a new number for every edit, undo and redo (and for a new
 * set of edits), never twice, so the same number means the very same edits. (Counting steps and bytes is not enough: undo
 * and a different edit of the same size end up with the same counts.)
 */
const fingerprint = (d: Doc): string => String(d.large?.edit.revision ?? "");

/**
 * The session keeps unsaved text, but not the edits of a large file (they refer to one exact version of it). Anything
 * that ends the process (closing the window, installing an update) must ask before it throws them away.
 *
 * Resolves true when it is fine to go on: there are no such edits, or they were saved, or the user chose to drop them.
 * Resolves false when the user cancelled or a save did not happen; nothing is lost then and the caller must stop.
 *
 * A caller that asks twice for one action passes the same `dropped` map both times: edits the user already chose to
 * drop are not asked about again, unless they changed since.
 */
export async function confirmLargeEdits(dropped?: DroppedEdits): Promise<boolean> {
  const large = workspace.docs.filter((d) => d.large && workspace.isDirty(d) && dropped?.get(d) !== fingerprint(d));
  if (!large.length) return true;
  const choice = await openSheet<"save" | "discard" | "cancel">({
    title: t("large.quitTitle"),
    alert: true,
    body: h("p", {}, t("large.quitMessage", { n: large.length })),
    dismissValue: "cancel",
    choices: [
      { value: "discard", label: t("close.discard"), kind: "danger" },
      { value: "cancel", label: t("common.cancel") },
      { value: "save", label: t("quit.saveAll"), kind: "primary" },
    ],
  });
  if (choice === "cancel") return false;
  if (choice === "save") {
    for (const d of large) if (!(await workspace.save(d))) return false;
  } else {
    for (const d of large) dropped?.set(d, fingerprint(d));
  }
  return true;
}
