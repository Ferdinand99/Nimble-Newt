import { gitInfo } from "../app/git";
import { languageEntries, languageName, spellPlan, spellStatus } from "../app/spell";
import { toggleRecording } from "../app/macros";
import { setView } from "../app/markdownView";
import { workspace } from "../app/workspace";
import { recorder } from "../editor/macroRecorder";
import { COMMON_ENCODINGS, EOLS } from "../lib/api";
import { h } from "../lib/dom";
import { t } from "../lib/i18n";
import { isActive, pendingConversion } from "../lib/editorconfig";
import { branchLabel, showsBranch } from "../lib/git";
import { getLanguage, LANGUAGES } from "../lib/languages";
import { formatShortcut } from "../lib/logic";
import { isMac } from "../lib/dom";
import { isMarkdownDoc, MD_VIEWS, type MdView } from "../lib/mdView";
import { promptNumber } from "./dialog";
import { pickEncoding } from "./encodingPick";
import { openSettings } from "./settings";
import { showMenu, type MenuEntry } from "./menu";
import { quickPick } from "./palette";

type Item = HTMLButtonElement;
const item = (cls: string, onClick: (b: Item) => void): Item => {
  const b = h("button", { class: `status-item ${cls}`, type: "button" }) as Item;
  b.addEventListener("click", () => onClick(b));
  return b;
};

export interface StatusHandles {
  setUpdate(version: string | null, onClick?: () => void): void;
}

export function initStatusbar(): StatusHandles {
  const bar = document.getElementById("statusbar")!;
  const pos = item("pos", () => void goToLine());
  const sel = h("span", { class: "status-item", style: "pointer-events:none" });
  const indent = item("indent", (b) => indentMenu(b));
  const lang = item("lang", () => void pickLanguage());
  const enc = item("enc", (b) => encodingMenu(b));
  const eol = item("eol", (b) => eolMenu(b));
  // Shown while an .editorconfig file sets something for the file in the active tab.
  const editorconfig = item("editorconfig", () => void openSettings());
  editorconfig.hidden = true;
  // Shown when the config asks for another line ending or encoding than the file has: the one way to convert an existing file.
  const convert = item("editorconfig-convert", () => {
    const d = workspace.active;
    if (d) workspace.convertToEditorConfig(d);
  });
  convert.hidden = true;
  // The spell checking dictionary of the active tab: shown while the tab is checked, has spell checking switched off by hand,
  // or would be checked but there is no dictionary for the interface language (then it says so, and a click picks one).
  const spell = item("spell", (b) => spellMenu(b));
  spell.hidden = true;
  // The Git branch of the active file: only reads what the repository says, nothing to click.
  const git = h("span", { class: "status-item status-git", hidden: true });
  const rec = item("status-rec", () => toggleRecording());
  rec.hidden = true;
  const follow = item("status-update", () => {
    const d = workspace.active;
    if (d?.follow) workspace.toggleFollow(d);
  });
  follow.hidden = true;
  const update = item("status-update", () => updateClick?.());
  update.hidden = true;
  let updateClick: (() => void) | undefined;
  // Edit | Split | Read for Markdown tabs.
  const mdKeys: Record<MdView, string> = { edit: "", split: `${formatShortcut("CmdOrCtrl+K", isMac)} V`, read: formatShortcut("CmdOrCtrl+Shift+V", isMac) };
  const mdButtons = MD_VIEWS.map((v) => {
    const b = h("button", { type: "button", "aria-pressed": "false", dataset: { view: v } }, t(`markdown.${v}`));
    b.addEventListener("click", () => {
      const d = workspace.active;
      if (d) setView(d, v);
    });
    return b;
  });
  const md = h("div", { class: "segmented status-seg", role: "group", "aria-label": t("markdown.view"), hidden: true }, ...mdButtons);
  bar.append(pos, sel, git, rec, follow, h("span", { class: "spacer" }), update, md, convert, editorconfig, indent, spell, lang, enc, eol);

  const renderMd = () => {
    const d = workspace.active;
    md.hidden = !isMarkdownDoc(d);
    if (!d || md.hidden) return;
    for (const b of mdButtons) {
      const v = b.dataset.view as MdView;
      b.setAttribute("aria-pressed", String(d.mdView === v));
      b.title = mdKeys[v] ? `${t(`markdown.${v}Title`)} (${mdKeys[v]})` : t(`markdown.${v}Title`);
    }
  };

  const renderGit = () => {
    const info = gitInfo(workspace.active);
    if (!info || !showsBranch(info.status)) {
      git.hidden = true;
      return;
    }
    const [key, args] = branchLabel(info.status);
    git.hidden = false;
    git.textContent = t(key, args);
    git.title = [t("git.branchTitle"), t(`git.state.${info.state}`)].join("\n");
  };

  const renderSpell = () => {
    const d = workspace.active;
    const state = spellStatus(d);
    const plan = spellPlan(d);
    spell.hidden = state === "none";
    if (spell.hidden) return;
    spell.textContent = state === "on" && plan ? languageName(plan.lang) : t("spell.statusOff");
    spell.title = t(state === "noDictionary" ? "spell.statusNoDictionary" : "spell.statusTitle");
  };

  const render = () => {
    const d = workspace.active;
    renderMd();
    renderGit();
    renderSpell();
    if (!d) {
      editorconfig.hidden = true;
      convert.hidden = true;
      return;
    }
    // Only for files the editor opened whole: the large-file viewer does not use .editorconfig.
    const ec = d.large ? null : d.editorconfig;
    editorconfig.hidden = !isActive(ec);
    if (ec && !editorconfig.hidden) {
      editorconfig.textContent = t("status.editorconfig");
      editorconfig.title = [t("status.editorconfigTitle"), ...ec.files].join("\n");
    }
    const pending = ec ? pendingConversion(ec, d) : null;
    convert.hidden = !pending;
    if (pending) {
      convert.textContent = t("status.editorconfigConvert", { what: [pending.eol?.want, pending.charset?.want].filter(Boolean).join(", ") });
      convert.title = t("status.editorconfigConvertTitle");
    }
    if (d.large?.viewer) {
      const v = d.large.viewer;
      pos.textContent = t("large.pos", { line: v.topLine.toLocaleString(), total: v.totalLines.toLocaleString() });
      sel.textContent = d.large.edit.editable ? "" : t("large.readOnlyShort");
      indent.textContent = "";
      lang.textContent = "";
      enc.textContent = d.encoding;
      eol.textContent = d.eol;
      follow.hidden = !d.follow;
      follow.textContent = t("follow.pill");
      return;
    }
    const st = workspace.focusedView().state;
    const main = st.selection.main;
    const line = st.doc.lineAt(main.head);
    pos.textContent = t("status.pos", { line: line.number, col: main.head - line.from + 1 });
    const n = st.selection.ranges.length;
    if (n > 1) sel.textContent = t("status.cursors", { n });
    else if (!main.empty) {
      const lines = st.doc.lineAt(main.to).number - st.doc.lineAt(main.from).number + 1;
      sel.textContent = t("status.selected", { chars: main.to - main.from, lines });
    } else sel.textContent = "";
    indent.textContent = d.indent.useTabs ? t("status.tabs", { n: d.indent.size }) : t("status.spaces", { n: d.indent.size });
    lang.textContent = getLanguage(d.langId).name;
    enc.textContent = d.encoding;
    eol.textContent = d.eol;
    follow.hidden = !d.follow;
    follow.textContent = t("follow.pill");
    follow.title = t("follow.pillHint");
    pos.title = t("status.gotoLine");
    indent.title = t("status.indentTitle");
    lang.title = t("status.languageTitle");
    enc.title = t("status.encodingTitle");
    eol.title = t("status.eolTitle");
  };
  workspace.on((k) => {
    if (k !== "tabs") render();
  });
  recorder.onChange(() => {
    rec.hidden = !recorder.recording;
    rec.textContent = t("macro.recording", { n: recorder.count });
    rec.title = t("macro.stopHint");
  });
  render();

  const goToLine = async () => {
    const st = workspace.focusedView().state;
    const n = await promptNumber(t("cmd.edit.gotoLine"), t("status.lineRange", { max: st.doc.lines }), 1, st.doc.lines);
    if (n !== null) workspace.goTo(n, 0);
  };

  const pickLanguage = async () => {
    const d = workspace.active;
    if (!d) return;
    const id = await quickPick(LANGUAGES.map((l) => ({ label: l.name, detail: l.extensions.slice(0, 3).map((e) => `.${e}`).join(" "), value: l.id })), t("status.selectLanguage"), { selected: d.langId });
    if (id) {
      await workspace.setLanguage(d, id);
      workspace.focus();
    }
  };

  const indentMenu = (anchor: HTMLElement) => {
    const d = workspace.active;
    if (!d) return;
    const entries: MenuEntry[] = [
      ...[2, 3, 4, 8].map((n) => ({ label: t("status.spaces", { n }), checked: !d.indent.useTabs && d.indent.size === n, run: () => workspace.setIndent(d, { useTabs: false, size: n }) })),
      { separator: true, label: "" },
      ...[2, 4, 8].map((n) => ({ label: t("status.tabs", { n }), checked: d.indent.useTabs && d.indent.size === n, run: () => workspace.setIndent(d, { useTabs: true, size: n }) })),
    ];
    showMenu(entries, anchor);
  };

  const encodingMenu = (anchor: HTMLElement) => {
    const d = workspace.active;
    if (!d) return;
    const other = !COMMON_ENCODINGS.includes(d.encoding);
    const entries: MenuEntry[] = COMMON_ENCODINGS.map((e) => ({ label: t("status.convertTo", { enc: e }), checked: d.encoding === e, run: () => workspace.setEncoding(d, e) }));
    entries.push({ label: other ? t("status.convertToOtherCurrent", { enc: d.encoding }) : t("status.convertToOther"), checked: other, run: () => void pickEncoding(t("status.convertToOther"), d.encoding).then((e) => {
          if (e) workspace.setEncoding(d, e);
        }) });
    if (d.path) {
      entries.push({ separator: true, label: "" });
      entries.push({ label: t("status.reopenWithOther"), run: () => void pickEncoding(t("status.reopenWithOther"), d.encoding).then((e) => {
          if (e) void workspace.reopenWithEncoding(d, e);
        }) });
    }
    showMenu(entries, anchor);
  };

  const spellMenu = (anchor: HTMLElement) => {
    const d = workspace.active;
    if (d) showMenu(languageEntries(d), anchor);
  };

  const eolMenu = (anchor: HTMLElement) => {
    const d = workspace.active;
    if (!d) return;
    showMenu(EOLS.map((e) => ({ label: t(`eol.${e}`), checked: d.eol === e, run: () => workspace.setEol(d, e) })), anchor);
  };

  return {
    setUpdate(version, onClick) {
      update.hidden = !version;
      update.textContent = version ? t("update.statusPill", { version }) : "";
      updateClick = onClick;
    },
  };
}
