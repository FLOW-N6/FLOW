// Command palette (Ctrl+K / Cmd+K): views, categories and frequent actions via keyboard.

import { useEffect, useMemo, useRef, useState } from "react";
import { ALL_NAV, DOCUMENT_KINDS, kindCategory, kindLabel, MEDIA_KINDS } from "../model";
import { useApp, type View } from "../state";
import { t } from "../i18n";
import { warmRelations } from "../views/relationsWarm";

type Command = { id: string; label: string; hint: string; run: () => void };

export function CommandPalette() {
  const app = useApp();
  const { meta, setView, setNav, setFilterPanel, setTheme, theme, setShortcutsOpen, readOnly } = app;
  const [open, setOpen] = useState(false);
  const [q, setQ] = useState("");
  const [index, setIndex] = useState(0);
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLUListElement>(null);

  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setOpen((o) => !o);
        setQ("");
        setIndex(0);
      } else if (e.key === "Escape") setOpen(false);
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, []);
  useEffect(() => {
    if (!open) return;
    // On close the focus returns to where it was (otherwise it would fall to <body>, and the
    // table's arrow keys would only work again after a click) – unless a command deliberately
    // put it elsewhere (search).
    const back = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const timer = window.setTimeout(() => input.current?.focus(), 0);
    return () => {
      window.clearTimeout(timer);
      const active = document.activeElement;
      if (back && back.isConnected && (!active || active === document.body)) back.focus({ preventScroll: true });
    };
  }, [open]);
  // The entry selected with the arrow keys stays visible in the (scrolling) list.
  useEffect(() => {
    if (open) list.current?.querySelector(".wb-palette__item--active")?.scrollIntoView({ block: "nearest" });
  }, [open, index]);

  const commands = useMemo<Command[]>(() => {
    const view = (v: View, label: string): Command => ({ id: `view:${v}`, label, hint: t("View"), run: () => setView(v) });
    const list: Command[] = [
      view("data", t("Data")),
      view("timeline", t("Timeline")),
      view("files", t("File system")),
      view("relations", t("Relations")),
      view("lists", t("List matching")),
      ...(readOnly ? [] : [view("reports", t("Reports"))]),
      { id: "all", label: t("All records in the case"), hint: t("Category"), run: () => (setNav(ALL_NAV), setView("data")) }
    ];
    for (const g of meta.groups) {
      // „Media“ and „Documents“ are organised by file type (incl. attachments of other collections): always offer them.
      const kinds: readonly string[] = g.key === "media" ? MEDIA_KINDS : g.key === "documents" ? DOCUMENT_KINDS : [];
      const n = meta.descriptions.filter((d) => !d.hidden && d.group === g.key && d.count > 0).length;
      if (!n && !kinds.length) continue;
      list.push({ id: `g:${g.key}`, label: g.label, hint: t("Category"), run: () => (setNav({ group: g.key, category: null, description: null }), setView("data")) });
      for (const k of kinds)
        list.push({ id: `k:${k}`, label: `${g.label} › ${kindLabel(k)}`, hint: t("Subgroup"), run: () => (setNav({ group: g.key, category: kindCategory(k), description: null }), setView("data")) });
      for (const c of g.categories) {
        if (kinds.length && (c.key === "media" || c.key === "documents")) continue;
        if (!meta.descriptions.some((d) => !d.hidden && d.group === g.key && d.category === c.key && d.count > 0)) continue;
        list.push({ id: `c:${g.key}/${c.key}`, label: `${g.label} › ${c.label}`, hint: t("Subgroup"), run: () => (setNav({ group: g.key, category: c.key, description: null }), setView("data")) });
        for (const d of meta.descriptions) {
          if (d.hidden || d.group !== g.key || d.category !== c.key || !d.count || d.title === c.label) continue;
          list.push({ id: `d:${d.id}`, label: `${g.label} › ${c.label} › ${d.title}`, hint: t("Collection"), run: () => (setNav({ group: g.key, category: c.key, description: d.id }), setView("data")) });
        }
      }
    }
    list.push(
      { id: "filter", label: t("Open filters"), hint: t("Action"), run: () => setFilterPanel(true) },
      { id: "search", label: t("Search"), hint: t("Action"), run: () => document.querySelector<HTMLInputElement>(".topbar__search")?.focus() },
      { id: "theme", label: theme === "dark" ? t("Color mode: light") : t("Color mode: dark"), hint: t("Action"), run: () => setTheme(theme === "dark" ? "light" : "dark") },
      { id: "keys", label: t("Keyboard shortcuts"), hint: t("Action"), run: () => setShortcutsOpen(true) }
    );
    return list;
  }, [meta, theme, readOnly]);

  const shown = useMemo(() => {
    const words = q.toLowerCase().split(/\s+/).filter(Boolean);
    return commands.filter((c) => words.every((w) => c.label.toLowerCase().includes(w))).slice(0, 50);
  }, [q, commands]);
  // The Relations entry in focus (arrow keys or pointer): its facts are built meanwhile (G11).
  const focused = open ? shown[index]?.id : undefined;
  useEffect(() => {
    if (focused === "view:relations" && app.view !== "relations") warmRelations(app.baseQuery);
  }, [focused]);

  if (!open) return null;
  const run = (c: Command | undefined) => {
    if (!c) return;
    setOpen(false);
    c.run();
  };
  return (
    <div className="wb-shortcuts-backdrop" onMouseDown={(e) => e.target === e.currentTarget && setOpen(false)}>
      <div className="wb-palette" role="dialog" aria-label={t("Command palette")}>
        <input
          ref={input}
          type="text"
          className="wb-palette__input"
          placeholder={t("View, category, collection or action …")}
          aria-label={t("Command palette")}
          value={q}
          onChange={(e) => {
            setQ((e.target as HTMLInputElement).value);
            setIndex(0);
          }}
          onKeyDown={(e) => {
            if (e.key === "ArrowDown") {
              e.preventDefault();
              setIndex((i) => Math.min(shown.length - 1, i + 1));
            } else if (e.key === "ArrowUp") {
              e.preventDefault();
              setIndex((i) => Math.max(0, i - 1));
            } else if (e.key === "Enter") {
              e.preventDefault();
              run(shown[index]);
            } else if (e.key === "Tab") {
              // The dialog sits above the page: Tab stays in the input field instead of moving on behind it.
              e.preventDefault();
            }
          }}
        />
        <ul ref={list} className="wb-palette__list" role="listbox">
          {shown.map((c, i) => (
            <li key={c.id} role="option" aria-selected={i === index}>
              <button type="button" className={i === index ? "wb-palette__item wb-palette__item--active" : "wb-palette__item"} onMouseEnter={() => setIndex(i)} onClick={() => run(c)}>
                <span>{c.label}</span>
                <span className="list-match__muted">{c.hint}</span>
              </button>
            </li>
          ))}
          {!shown.length ? <li className="list-match__hint">{t("Nothing found.")}</li> : null}
        </ul>
      </div>
    </div>
  );
}
