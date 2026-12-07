import { api, type CatalogEntry, type CatalogListing } from "../lib/api";
import { h } from "../lib/dom";
import { t } from "../lib/i18n";
import { asFailure, failureKey, listRows, needsRetryHint, rowAction, unsupportedText, type ListRow } from "../ext/catalogue";
import { openSheet } from "./dialog";

/** The children that are there: a part that is not shown is `null`. */
const kids = (...nodes: (Node | null)[]): Node[] => nodes.filter((n): n is Node => n !== null);

const KNOWN_PERMISSIONS = new Set(["editor.read", "editor.write", "ui", "ui.panel", "clipboard.write", "storage"]);

/**
 * The catalogue of extensions. Opening it is the one thing in the app that asks a server for a list: it fetches the signed
 * index when this sheet opens (never before), the backend verifies it, and what is shown is what passed. An install goes through
 * the same review screen as a file (`installFromCatalogue`). Offline, the sheet says so and nothing else changes.
 */
export async function openCatalogueSheet(): Promise<void> {
  const host = await import("../ext/host");
  const body = h("div", { "aria-live": "polite" });
  let busy = false;

  const note = () => h("p", { class: "muted", style: "font-size:0.75rem;margin-bottom:12px" }, t("cat.privacy"));
  const installedVersion = (id: string): string | null => host.listExtensions().find((r) => r.id === id)?.version ?? null;

  const showError = (e: unknown) => {
    const f = asFailure(e);
    body.replaceChildren(
      ...kids(
      note(),
      h("p", { role: "alert", style: "color:var(--bad-text)" }, t(failureKey(f.kind), { detail: f.message })),
      needsRetryHint(f.kind) ? h("p", { class: "muted" }, t("cat.retryHint")) : null,
      h("button", { class: "btn btn-sm", type: "button", onclick: () => void load() }, t("cat.retry")),
      ),
    );
  };

  const row = (e: CatalogEntry, rerender: () => void) => {
    const action = rowAction(e, installedVersion(e.id));
    const perms = e.permissions.length ? e.permissions.map((p) => (KNOWN_PERMISSIONS.has(p) ? host.permissionText(p as never) : p)).join(" · ") : t("ext.wantsNothing");
    let control: Node;
    if (action === "installed") control = h("span", { class: "muted" }, t("cat.installed"));
    else if (action === "unsupported") {
      const u = unsupportedText(e.unsupported!);
      control = h("span", { class: "muted" }, t(u.key, u.args));
    } else {
      const button = h("button", { class: "btn btn-sm btn-primary", type: "button" }, t(action === "update" ? "ext.update" : "ext.install"));
      button.addEventListener("click", () => {
        if (busy) return;
        busy = true;
        button.disabled = true;
        button.textContent = t("cat.downloading");
        void host
          .installFromCatalogue(e.id, e.version)
          .then(() => rerender())
          .finally(() => (busy = false));
      });
      control = button;
    }
    return h("li", { class: "list-row", style: "align-items:flex-start" },
      h("div", { class: "list-row-text" },
        h("div", { class: "list-row-label" }, e.name, " ", h("span", { class: "muted" }, e.version)),
        h("div", { class: "list-row-hint" }, e.description),
        h("div", { class: "list-row-hint" }, `${e.id} · ${e.author ? e.author + " · " : ""}${e.license} · ${perms}`),
        e.mixedScript ? h("div", { class: "list-row-hint", style: "color:var(--bad-text)" }, t("cat.mixedScript")) : null),
      h("div", { style: "display:flex;gap:8px;align-items:center" }, control));
  };

  /** An extension whose newest version failed the app's checks: named, not offered, and not replaced by an older version. */
  const failedRow = (r: Extract<ListRow, { kind: "failed" }>) =>
    h("li", { class: "list-row", style: "align-items:flex-start" },
      h("div", { class: "list-row-text" },
        h("div", { class: "list-row-label" }, r.name, " ", h("span", { class: "muted" }, r.version))),
      h("div", { style: "display:flex;gap:8px;align-items:center" }, h("span", { style: "color:var(--bad-text)" }, t("cat.failedChecks"))));

  const show = (listing: CatalogListing) => {
    const rerender = () => show(listing);
    const rows = listRows(listing.extensions, listing.skipped);
    body.replaceChildren(
      ...kids(
      note(),
      rows.length ? h("ul", { class: "inset-list" }, ...rows.map((r) => (r.kind === "entry" ? row(r.entry, rerender) : failedRow(r)))) : h("p", { class: "muted" }, t("cat.empty")),
      listing.skipped.length ? h("p", { class: "muted", style: "font-size:0.75rem" }, t("cat.skipped", { count: listing.skipped.length })) : null,
      h("p", { class: "muted", style: "margin-top:8px;font-size:0.75rem" }, t("cat.generated", { date: listing.generated })),
      ),
    );
  };

  const load = async () => {
    body.replaceChildren(note(), h("p", { class: "muted" }, t("cat.loading")));
    try {
      show(await api.catalogOpen());
    } catch (e) {
      showError(e);
    }
  };

  await openSheet<null>({
    title: t("cat.title"),
    body,
    dismissValue: null,
    choices: [{ value: null, label: t("common.done"), kind: "primary" }],
    onOpen: () => void load(),
  });
}
