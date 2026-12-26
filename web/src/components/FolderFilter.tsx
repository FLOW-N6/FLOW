import { Busy } from "./Busy";
import { useEffect, useMemo, useState } from "react";
import { api, type FileEntry, type FolderCounts, type Query } from "../adapter";
import { formatCount } from "../format";
import { ChevronRight, Icon } from "../icons";
import { navQuery } from "../model";
import { NO_FOLDERS, useApp, type FolderFilter } from "../state";
import { CHILD_STEP, listDir, useFilesEpoch } from "./DirTree";
import { t, tn } from "../i18n";

/** Counts from this many on are shown as "100 000+" (like the filtered counts of the canonical
 *  data layer). */
const COUNT_CAP = 100_000;

/** Last segment of a folder path. */
const leaf = (p: string) => p.split("/").pop() || p;

/** Short text of the folder filter: last segment of the first folder, "+n" for more. */
export function folderSummary(f: FolderFilter): string {
  if (!f.paths.length) return "—";
  const names = `${leaf(f.paths[0])}${f.paths.length > 1 ? ` +${f.paths.length - 1}` : ""}`;
  const text = f.mode === "exclude" ? t("except {folders}", { folders: names }) : names;
  return f.recursive ? text : `${text} (${t("without subfolders")})`;
}

/** Full description for tooltips and the list of active filters. */
export function folderDescription(f: FolderFilter): string {
  const list = f.paths.map((p) => p || t("Root")).join(", ");
  const what = f.mode === "exclude" ? t("not in {folders}", { folders: list }) : t("in {folders}", { folders: list });
  return f.recursive ? `${what} (${t("with subfolders")})` : `${what} (${t("without subfolders")})`;
}

/** Filters other than the folder filter (including the category scope): the tree then counts
 *  the matching records per folder instead of showing the file count. */
function useOtherFilters(): { query: Query; active: boolean } {
  const { baseQuery, nav, meta } = useApp();
  return useMemo(() => {
    const query: Query = { ...baseQuery, ...navQuery(nav, meta), folders: undefined, foldersMode: undefined, foldersRecursive: undefined };
    const active = Object.entries(query).some(([k, v]) => k !== "dedupe" && v !== undefined && v !== null && v !== "");
    return { query, active };
  }, [baseQuery, nav, meta]);
}

type Counts = { key: string; data: FolderCounts | null; /** Rows of `data` by path. */ byPath: Map<string, FolderCounts["folders"][number]>; loading: boolean; error: string | null };
const NO_COUNTS: Counts["byPath"] = new Map();

/** Matching records per subfolder of `parent` under the other filters; loaded in the background,
 *  aborted when the filters change. The previous numbers stay visible (greyed out) meanwhile. */
function useFolderCounts(parent: string, open: boolean): Counts | null {
  const { query, active } = useOtherFilters();
  const { countVersion } = useApp();
  const epoch = useFilesEpoch();
  const key = JSON.stringify([parent, query, countVersion, epoch]);
  const [state, setState] = useState<Counts | null>(null);
  useEffect(() => {
    if (!open || !active) return;
    const ac = new AbortController();
    setState((s) => ({ key, data: s?.data ?? null, byPath: s?.byPath ?? NO_COUNTS, loading: true, error: null }));
    api
      .folderCounts(parent, query, ac.signal)
      .then((data) => setState({ key, data, byPath: data.complete ? new Map(data.folders.map((f) => [f.path, f])) : NO_COUNTS, loading: false, error: null }))
      .catch((e: Error) => {
        if (e.name === "AbortError" || ac.signal.aborted) return;
        setState({ key, data: null, byPath: NO_COUNTS, loading: false, error: e.message });
      });
    return () => ac.abort();
  }, [key, open, active]);
  return active ? state : null;
}

function CountBadge({ entry, counts }: { entry: FileEntry; counts: Counts | null }) {
  const files = entry.files ?? null;
  if (!counts) {
    return files === null ? null : (
      <span className="folder-filter__count" title={tn(files, "1 file below it", "{n} files below it", { n: formatCount(files) })}>
        {formatCount(files)}
      </span>
    );
  }
  const row = counts.byPath.get(entry.path);
  if (!row && counts.error !== null)
    return (
      <span className="folder-filter__count folder-filter__count--pending" title={`${t("Could not load the data.")} ${counts.error}`}>
        –
      </span>
    );
  if (!row) {
    const slow = counts.data && !counts.data.complete && !counts.loading;
    return (
      <span className="folder-filter__count folder-filter__count--pending" title={slow ? t("Counting took too long – narrow the filters or open a subfolder.") : t("Counting …")}>
        …
      </span>
    );
  }
  const n = row.n;
  const text = n >= COUNT_CAP ? `${formatCount(COUNT_CAP)}+` : formatCount(n);
  return (
    <span
      className={["folder-filter__count", "folder-filter__count--records", counts.loading ? "folder-filter__count--stale" : ""].join(" ")}
      title={`${tn(n, "1 matching record", "{n} matching records", { n: formatCount(n) })} · ${tn(row.files, "1 file below it", "{n} files below it", { n: formatCount(row.files) })}`}
    >
      {text}
    </span>
  );
}

function Node({ entry, depth, open, onToggle, counts }: { entry: FileEntry; depth: number; open: Set<string>; onToggle: (p: string) => void; counts: Counts | null }) {
  const { folderFilter, setFolderFilter } = useApp();
  const isOpen = open.has(entry.path);
  const [dirs, setDirs] = useState<FileEntry[] | null>(null);
  const [failed, setFailed] = useState(false);
  const epoch = useFilesEpoch();
  useEffect(() => {
    if (!isOpen) return;
    let alive = true;
    setFailed(false);
    listDir(entry.path)
      .then((l) => alive && setDirs(l.dirs))
      .catch(() => alive && setFailed(true));
    return () => {
      alive = false;
    };
  }, [isOpen, entry.path, epoch]);
  const childCounts = useFolderCounts(entry.path, isOpen);
  const selected = folderFilter.paths.includes(entry.path);
  const row = counts?.byPath.get(entry.path);
  const empty = !!row && row.n === 0;
  const toggle = (on: boolean) =>
    setFolderFilter({ ...folderFilter, paths: on ? [...folderFilter.paths, entry.path].sort() : folderFilter.paths.filter((p) => p !== entry.path) });
  const only = (e: { ctrlKey: boolean; metaKey: boolean }) => {
    if (e.ctrlKey || e.metaKey) return toggle(!selected);
    setFolderFilter({ ...folderFilter, paths: selected && folderFilter.paths.length === 1 ? [] : [entry.path] });
  };
  return (
    <li role="treeitem" aria-expanded={isOpen} aria-selected={selected}>
      <div
        className={["dir-tree__row", "folder-filter__row", selected ? "dir-tree__row--active" : "", empty ? "folder-filter__row--empty" : ""].join(" ")}
        style={{ paddingLeft: 2 + depth * 14 }}
      >
        {dirs !== null && dirs.length === 0 ? (
          <span className="dir-tree__caret dir-tree__caret--none" aria-hidden="true" />
        ) : (
          <button type="button" className={isOpen ? "dir-tree__caret dir-tree__caret--open" : "dir-tree__caret"} aria-label={isOpen ? t("Collapse folder") : t("Expand folder")} onClick={() => onToggle(entry.path)}>
            <ChevronRight />
          </button>
        )}
        <input
          type="checkbox"
          className="folder-filter__check"
          checked={selected}
          aria-label={t("Add {folder} to the folder filter", { folder: entry.path })}
          onChange={(e) => toggle(e.currentTarget.checked)}
        />
        <button
          type="button"
          className={["dir-tree__name", entry.deleted ? "dir-tree__name--gone" : ""].join(" ")}
          title={`${entry.path}\n${t("Click: filter by this folder only · Ctrl+click: add or remove")}`}
          onClick={(e) => only(e)}
        >
          <span>{entry.name}</span>
        </button>
        <CountBadge entry={entry} counts={counts} />
      </div>
      {isOpen ? (
        failed ? (
          <p className="dir-tree__note" style={{ paddingLeft: 24 + depth * 14 }}>
            {t("Folder could not be read.")}
          </p>
        ) : dirs === null ? (
          <p className="dir-tree__note" style={{ paddingLeft: 24 + depth * 14 }}>
            <Busy variant="inline" label={t("loading …")} />
          </p>
        ) : dirs.length ? (
          <ul role="group">
            <Children entries={dirs} depth={depth + 1} open={open} onToggle={onToggle} counts={childCounts} />
          </ul>
        ) : null
      ) : null}
    </li>
  );
}

/** The subfolders of one level in steps of `CHILD_STEP` (as in the tree of the file system);
 *  chosen folders and the way to them are always drawn. */
function Children({ entries, depth, open, onToggle, counts }: { entries: FileEntry[]; depth: number; open: Set<string>; onToggle: (p: string) => void; counts: Counts | null }) {
  const { folderFilter } = useApp();
  const [limit, setLimit] = useState(CHILD_STEP);
  const chosen = (e: FileEntry) => folderFilter.paths.some((p) => p === e.path || p.startsWith(e.path + "/"));
  const shown = entries.length <= limit ? entries : entries.filter((e, i) => i < limit || (folderFilter.paths.length > 0 && chosen(e)));
  const rest = entries.length - shown.length;
  return (
    <>
      {shown.map((d) => (
        <Node key={d.path} entry={d} depth={depth} open={open} onToggle={onToggle} counts={counts} />
      ))}
      {rest > 0 ? (
        <li role="none" className="dir-tree__more">
          <p className="dir-tree__note" style={{ paddingLeft: 24 + Math.max(0, depth - 1) * 14 }}>
            <button type="button" className="im-link" onClick={() => setLimit(limit + CHILD_STEP)}>
              {t("Show {n} more entries", { n: Math.min(CHILD_STEP, rest) })}
            </button>
          </p>
        </li>
      ) : null}
    </>
  );
}

/** Folder filter in the filter panel (ADR 0069): tree of the file system with check boxes,
 *  include/exclude, with or without subfolders; counts per folder under the other filters. */
export function FolderFilterControl() {
  const { folderFilter, setFolderFilter } = useApp();
  const [roots, setRoots] = useState<FileEntry[] | null>(null);
  const [failed, setFailed] = useState(false);
  const epoch = useFilesEpoch();
  // Ancestors of the chosen folders are open, so the selection is visible.
  const [open, setOpen] = useState<Set<string>>(() => {
    const s = new Set<string>();
    for (const p of folderFilter.paths) {
      const parts = p.split("/");
      for (let i = 1; i < parts.length; i++) s.add(parts.slice(0, i).join("/"));
    }
    return s;
  });
  useEffect(() => {
    let alive = true;
    listDir("")
      .then((l) => {
        if (!alive) return;
        setFailed(false);
        setRoots(l.dirs);
      })
      .catch(() => alive && setFailed(true));
    return () => {
      alive = false;
    };
  }, [epoch]);
  const rootCounts = useFolderCounts("", true);
  const toggle = (path: string) =>
    setOpen((prev) => {
      const next = new Set(prev);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
  return (
    <div className="annotation-filter annotation-filter--embedded folder-filter">
      <section className="annotation-filter__section">
        <p className="filter-control-hint">{t("Only records read from files in the chosen folders (with all versions of the files).")}</p>
        <div className="annotation-filter__radio-group" role="radiogroup" aria-label={t("Folder")}>
          <label className="annotation-filter__radio">
            <input type="radio" name="folder-mode" checked={folderFilter.mode === "include"} onChange={() => setFolderFilter({ ...folderFilter, mode: "include" })} />
            <span>{t("Only these folders")}</span>
          </label>
          <label className="annotation-filter__radio">
            <input type="radio" name="folder-mode" checked={folderFilter.mode === "exclude"} onChange={() => setFolderFilter({ ...folderFilter, mode: "exclude" })} />
            <span>{t("All except these folders")}</span>
          </label>
        </div>
        <label className="annotation-filter__radio">
          <input type="checkbox" checked={folderFilter.recursive} onChange={(e) => setFolderFilter({ ...folderFilter, recursive: e.currentTarget.checked })} />
          <span>{t("Include subfolders")}</span>
        </label>
      </section>
      <div className="dir-tree folder-filter__tree" role="tree" aria-label={t("Folder")} aria-multiselectable="true">
        {failed ? (
          <p className="dir-tree__note">{t("Folder could not be read.")}</p>
        ) : roots === null ? (
          <p className="dir-tree__note"><Busy variant="inline" label={t("loading …")} /></p>
        ) : roots.length === 0 ? (
          <p className="dir-tree__note">{t("No folders in this case.")}</p>
        ) : (
          <ul role="group">
            <Children entries={roots} depth={0} open={open} onToggle={toggle} counts={rootCounts} />
          </ul>
        )}
      </div>
    </div>
  );
}

/** Chip of the folder filter in the top bar: visible even with the filter panel closed. */
export function FolderChip() {
  const { folderFilter, setFolderFilter, setFilterPanel, view } = useApp();
  if (!folderFilter.paths.length || view === "files") return null;
  return (
    <span className={["folder-chip", folderFilter.mode === "exclude" ? "folder-chip--exclude" : ""].join(" ")} title={`${t("Folder")}: ${folderDescription(folderFilter)}`}>
      <button type="button" className="folder-chip__label" onClick={() => setFilterPanel(true)}>
        <Icon name="files" size={13} />
        <span>{folderSummary(folderFilter)}</span>
      </button>
      <button type="button" className="folder-chip__remove" aria-label={t("Remove {label}", { label: t("Folder") })} title={t("Remove")} onClick={() => setFolderFilter(NO_FOLDERS)}>
        ✕
      </button>
    </span>
  );
}
