import { api } from "../lib/api";
import { t } from "../lib/i18n";
import { basename, dirname } from "../lib/logic";
import { quickPick, type PickItem } from "../ui/palette";
import { toast } from "../ui/toast";
import { folderState, onFolderSearchChange } from "./folderState";
import { workspace } from "./workspace";

const windows = /Windows/.test(navigator.userAgent);
const pathKey = (path: string): string => windows ? path.replaceAll("\\", "/").toLowerCase() : path;

function item(path: string, root: string | null): PickItem<string> {
  const prefix = root ? pathKey(root).replace(/\/+$/, "") : null;
  const relative = prefix !== null && pathKey(path).startsWith(prefix + "/");
  const depth = prefix !== null && relative ? dirname(path.slice(prefix.length + 1)) : dirname(path);
  return { label: basename(path), detail: relative ? (depth || ".") : depth, value: path };
}

export async function quickOpen(): Promise<void> {
  const root = folderState().root;
  const paths = [...new Set([...workspace.docs.flatMap((doc) => doc.path ? [doc.path] : []), ...workspace.recent])];
  if (!root && !paths.length) {
    toast(t("palette.noRecent"), "info");
    return;
  }
  const openOrRecent = new Map(paths.map((path) => [pathKey(path), path]));
  const path = await quickPick(
    paths.map((path) => item(path, root)),
    t(root ? "palette.workspaceOpen" : "palette.quickOpen"),
    root ? {
      search: {
        async find(query) {
          const { root, showHidden } = folderState();
          if (!root) return [];
          const found = await api.findFiles(root, query, 200, showHidden);
          return found.map((path) => item(openOrRecent.get(pathKey(path)) ?? path, root));
        },
        subscribe: onFolderSearchChange,
        localItems: () => {
          const { root } = folderState();
          return paths.map((path) => item(path, root));
        },
        emptyHint: () => folderState().root ? t("palette.workspaceHint") : null,
      },
    } : undefined,
  );
  if (path) await workspace.openPaths([path]);
}
