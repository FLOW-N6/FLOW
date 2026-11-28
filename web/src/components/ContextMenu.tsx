// Context menu on records (right click in table and gallery) and overview of the keyboard shortcuts.

import { useEffect, useLayoutEffect, useRef } from "react";
import { useApp, useUi } from "../state";
import { tagLabel, useDismiss } from "./Annotations";
import { t } from "../i18n";
import { recordLink } from "../recordLink";
import { openSemanticSearch, useEmbeddings } from "./SemanticSearch";

async function copy(text: string, done: (msg: string) => void) {
  try {
    await navigator.clipboard.writeText(text);
    done(t("Copied to clipboard."));
  } catch {
    done(t("Cannot copy (clipboard blocked)."));
  }
}

export function ContextMenu() {
  const { setContextMenu, tags, applyTag, setAnnotating, readOnly, toast, setView, setFilesDir, setFolderFilter } = useApp();
  const embeddings = useEmbeddings();
  const { contextMenu: m } = useUi();
  const ref = useRef<HTMLDivElement>(null);
  useDismiss(ref, () => setContextMenu(null), !!m);
  // Keyboard: on open the focus is on the first entry, ↑/↓/Home/End move through the menu
  // (before, it was mouse-only); on close it returns to where it was.
  const back = useRef<HTMLElement | null>(null);
  const restoreFocus = () => {
    const el = back.current;
    back.current = null;
    if (el?.isConnected) el.focus({ preventScroll: true });
  };
  useEffect(() => {
    if (!m) return;
    back.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const items = () => [...(ref.current?.querySelectorAll<HTMLElement>("button[role^='menuitem']") ?? [])];
    items()[0]?.focus({ preventScroll: true });
    const key = (e: KeyboardEvent) => {
      if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(e.key)) return;
      const list = items();
      if (!list.length) return;
      // The table behind it must not jump to the next row.
      e.preventDefault();
      e.stopPropagation();
      const at = list.indexOf(document.activeElement as HTMLElement);
      const next = e.key === "Home" ? 0 : e.key === "End" ? list.length - 1 : (at + (e.key === "ArrowDown" ? 1 : -1) + list.length) % list.length;
      list[at < 0 && e.key === "ArrowUp" ? list.length - 1 : next]?.focus({ preventScroll: true });
    };
    window.addEventListener("keydown", key, true);
    return () => {
      window.removeEventListener("keydown", key, true);
      // Closed via Escape or a click outside: focus back, unless it was deliberately moved elsewhere.
      const active = document.activeElement;
      if (!active || active === document.body) restoreFocus();
    };
  }, [m]);
  // Place the menu by its real size (it grows with the tags): below the pointer if it fits,
  // else above it, else as high as needed to stay inside the window; never off-screen at the
  // right. Set before the first paint, so it does not jump.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!m || !el) return;
    const gap = 8;
    const h = el.offsetHeight;
    const w = el.offsetWidth;
    const below = m.y + h <= window.innerHeight - gap;
    const top = below ? m.y : m.y - h >= gap ? m.y - h : Math.max(gap, window.innerHeight - gap - h);
    const left = Math.max(gap, Math.min(m.x, window.innerWidth - gap - w));
    el.style.top = `${top}px`;
    el.style.left = `${left}px`;
  }, [m, tags]);
  if (!m) return null;
  const close = () => {
    // Before closing: a popover opened afterwards (Tag …, Comment …) thus remembers the
    // right element for its own way back.
    restoreFocus();
    setContextMenu(null);
  };
  const anchor = new DOMRect(m.x, m.y, 0, 0);
  // First estimate; the layout effect above corrects it by the measured size.
  const left = m.x;
  const top = m.y;
  const one = m.targets.length === 1;
  if (m.folder !== undefined) {
    const folder = m.folder;
    // Folder filter (ADR 0069): the category scope of the data view stays.
    const filter = (mode: "include" | "exclude") => {
      close();
      setFolderFilter({ paths: [folder], recursive: true, mode });
      setView("data");
      toast(mode === "include" ? t("Data filtered by folder {folder}", { folder: folder || t("Root") }) : t("Data without folder {folder}", { folder: folder || t("Root") }));
    };
    return (
      <div ref={ref} className="toolbar-menu wb-context-menu" role="menu" aria-label={t("Actions")} style={{ position: "fixed", left, top, width: 250, zIndex: 60, maxHeight: "calc(100vh - 16px)", overflowY: "auto" }}>
        <div className="toolbar-menu__heading" role="presentation" title={folder}>
          {t("Folder")}
        </div>
        <button type="button" role="menuitem" className="toolbar-menu__item" onClick={() => filter("include")}>
          <span className="toolbar-menu__mark" />
          <span className="toolbar-menu__label">{t("Filter data by this folder")}</span>
        </button>
        <button type="button" role="menuitem" className="toolbar-menu__item" onClick={() => filter("exclude")}>
          <span className="toolbar-menu__mark" />
          <span className="toolbar-menu__label">{t("Exclude this folder from the data")}</span>
        </button>
        <button type="button" role="menuitem" className="toolbar-menu__item" onClick={() => void copy(folder, toast).then(close)}>
          <span className="toolbar-menu__mark" />
          <span className="toolbar-menu__label">{t("Copy folder path")}</span>
        </button>
      </div>
    );
  }
  return (
    <div ref={ref} className="toolbar-menu wb-context-menu" role="menu" aria-label={t("Actions")} style={{ position: "fixed", left, top, width: 250, zIndex: 60, maxHeight: "calc(100vh - 16px)", overflowY: "auto" }}>
      <div className="toolbar-menu__heading" role="presentation">
        {one ? t("Record") : t("{n} records", { n: m.targets.length })}
      </div>
      {!readOnly ? (
        <>
          {tags.slice(0, 9).map((tag, i) => {
            const on = one && m.tags.includes(tag.id);
            return (
              <button
                key={tag.id}
                type="button"
                role="menuitemcheckbox"
                aria-checked={on}
                className={on ? "toolbar-menu__item toolbar-menu__item--on" : "toolbar-menu__item"}
                onClick={() => {
                  close();
                  void applyTag(m.targets, tag.id, !on, (m.duplicates ?? 0) > 0).catch((e: Error) => toast(e.message));
                }}
              >
                <span className="toolbar-menu__mark">{on ? "✓" : ""}</span>
                <span className="toolbar-menu__label">
                  <span className="reports-tag__dot" style={{ background: tag.color }} /> {tagLabel(tag.name)}
                </span>
                <kbd className="wb-kbd">{i + 1}</kbd>
              </button>
            );
          })}
          <button
            type="button"
            role="menuitem"
            className="toolbar-menu__item"
            onClick={() => {
              close();
              setAnnotating({ kind: "tag", targets: m.targets, anchor, currentTags: m.tags, duplicates: m.duplicates });
            }}
          >
            <span className="toolbar-menu__mark" />
            <span className="toolbar-menu__label">{t("Tag …")}</span>
            <kbd className="wb-kbd">T</kbd>
          </button>
          <button
            type="button"
            role="menuitem"
            className="toolbar-menu__item"
            onClick={() => {
              close();
              setAnnotating({ kind: "comment", targets: m.targets, anchor, currentTags: [] });
            }}
          >
            <span className="toolbar-menu__mark" />
            <span className="toolbar-menu__label">{t("Comment …")}</span>
            <kbd className="wb-kbd">C</kbd>
          </button>
        </>
      ) : null}
      {one && m.path ? (
        <>
          <div className="toolbar-menu__heading" role="presentation">
            {t("Copy")}
          </div>
          <button type="button" role="menuitem" className="toolbar-menu__item" onClick={() => void copy(m.path ?? "", toast).then(close)}>
            <span className="toolbar-menu__mark" />
            <span className="toolbar-menu__label">{t("Path of the source file")}</span>
          </button>
          {m.sha256 ? (
            <button type="button" role="menuitem" className="toolbar-menu__item" onClick={() => void copy(m.sha256 ?? "", toast).then(close)}>
              <span className="toolbar-menu__mark" />
              <span className="toolbar-menu__label">{t("SHA-256 of the source file")}</span>
            </button>
          ) : null}
          {m.recordKey ? (
            <button type="button" role="menuitem" className="toolbar-menu__item" onClick={() => void copy(m.recordKey ?? "", toast).then(close)}>
              <span className="toolbar-menu__mark" />
              <span className="toolbar-menu__label">{t("Record key")}</span>
            </button>
          ) : null}
          {m.recordKey ? (
            <button type="button" role="menuitem" className="toolbar-menu__item" title={t("The link opens this record for everyone who may open the case, also after the case was processed again.")} onClick={() => void copy(recordLink(m.recordKey ?? ""), toast).then(close)}>
              <span className="toolbar-menu__mark" />
              <span className="toolbar-menu__label">{t("Link to this record")}</span>
            </button>
          ) : null}
          {m.recordKey && embeddings ? (
            <button
              type="button"
              role="menuitem"
              className="toolbar-menu__item"
              onClick={() => {
                close();
                openSemanticSearch({ similarTo: m.recordKey ?? "" });
              }}
            >
              <span className="toolbar-menu__mark" />
              <span className="toolbar-menu__label">{t("Find similar content")}</span>
            </button>
          ) : null}
          {/* Navigation only (no write): also read-only, where the file system view is there too. */}
          <button
            type="button"
            role="menuitem"
            className="toolbar-menu__item"
            onClick={() => {
              close();
              setFilesDir((m.path ?? "").split("/").slice(0, -1).join("/"));
              setView("files");
            }}
          >
            <span className="toolbar-menu__mark" />
            <span className="toolbar-menu__label">{t("Show in file system")}</span>
          </button>
        </>
      ) : null}
    </div>
  );
}

const SHORTCUTS: Array<[() => string, () => string]> = [
  [() => t("Ctrl+K"), () => t("Command palette")],
  [() => "/", () => t("Search")],
  [() => "↑ ↓", () => t("Previous/next record")],
  [() => t("Space"), () => t("Check or uncheck the selected row")],
  [() => "1 – 9", () => t("Toggle tag 1 to 9 on the selected record (or the checked ones)")],
  [() => "T", () => t("Tags …")],
  [() => "C", () => t("Comment …")],
  [() => t("Ctrl+Z"), () => t("Undo last tag change")],
  [() => t("Right-click"), () => t("Actions on the record")],
  [() => "Enter / ⇧ Enter", () => t("Next/previous search hit in the viewer")],
  [() => "Esc", () => t("Close menu or search")],
  [() => "?", () => t("This overview")]
];

export function ShortcutsHelp() {
  const { setShortcutsOpen } = useApp();
  const { shortcutsOpen } = useUi();
  const ref = useRef<HTMLDivElement>(null);
  useDismiss(ref, () => setShortcutsOpen(false), shortcutsOpen);
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      const el = e.target as HTMLElement | null;
      if (el && (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.tagName === "SELECT" || el.isContentEditable)) return;
      // F1 opens the help panel (src/help); "?" is the shortcut overview.
      if (e.key === "?") {
        e.preventDefault();
        setShortcutsOpen(!shortcutsOpen);
      } else if (e.key === "Escape" && shortcutsOpen) setShortcutsOpen(false);
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [shortcutsOpen]);
  if (!shortcutsOpen) return null;
  return (
    <div className="wb-shortcuts-backdrop">
      <div ref={ref} className="wb-shortcuts" role="dialog" aria-label={t("Keyboard shortcuts")}>
        <h3>{t("Keyboard shortcuts")}</h3>
        <dl>
          {SHORTCUTS.map(([k, d], i) => (
            <div key={i}>
              <dt>
                <kbd className="wb-kbd">{k()}</kbd>
              </dt>
              <dd>{d()}</dd>
            </div>
          ))}
        </dl>
      </div>
    </div>
  );
}
