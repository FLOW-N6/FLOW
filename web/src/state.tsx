import { currentTheme, setThemeMode, useTheme } from "./theme";
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { api, CommentLossError, type CaseMeta, type ListInfo, type MediaRef, type Query, type Tag, type TagChanged } from "./adapter";
import { ALL_NAV, mediaFilterQuery, NO_MEDIA_FILTER, type MediaFilter, type Nav } from "./model";
import { tagUndo, type TagUndo } from "./tagUndo";
import { getZone, type Zone } from "./format";
import { t, tn } from "./i18n";
import { serverViewOnly } from "./launcher/Server";
import { pollDelay } from "./poll";
import { searchable } from "./search";
import { chooseZone } from "./components/ZonePicker";
import { buildHash, getUrlRecord, isNewStep, pageAddress, parseHash, setUrlRecord, subscribeUrlRecord, type UrlState } from "./urlState";
import { OPEN_RECORD_EVENT } from "./recordLink";
import { autoCollapses, filterKeptOpen, filterPinned, keepFilterOpen } from "./filterLayout";

/** Confirmation before a tag is removed together with the comments on its assignment (ADR 0046). */
/** Tags in the order every list shows them (context menu, keys 1–9, tag lists): by name with
 *  numbers compared as numbers ("Tag 2" before "Tag 10"), so shortcut digits match the order. */
const tagOrder = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });
export function sortTags(tags: Tag[]): Tag[] {
  return [...tags].sort((a, b) => tagOrder.compare(a.name, b.name) || a.id - b.id);
}

export function describeCommentLossQuestion(tag: string, targets: number, comments: number): string {
  if (targets <= 1)
    return tn(
      comments,
      "{n} comment is attached to the tag “{tag}”. Removing the tag deletes it too (the text stays in the activity log).",
      "{n} comments are attached to the tag “{tag}”. Removing the tag deletes them too (the text stays in the activity log).",
      { tag }
    );
  return t("{n} comments on {targets} records are attached to the tag “{tag}”. Removing the tag deletes them too (the text stays in the activity log).", { tag, targets, n: comments });
}

export type View = "data" | "timeline" | "files" | "relations" | "lists" | "reports" | "verify" | "agent";
export type TagMode = "all" | "any" | "none" | "with" | "without";
export type CommentMode = "all" | "any" | "none";
export type DeletedMode = "all" | "only" | "exclude";
/** AI enrichment filter (ADR 0071). */
export type EnrichedMode = "all" | "transcript" | "translation";
/** File carving (ADR 0028), independent of `DeletedMode`: include, carved only, without carved, without fragments. */
export type CarvedMode = "all" | "only" | "exclude" | "nofragments";
/** Hits of "Known" lists: include (default), hide, or only these. */
export type KnownMode = "all" | "exclude" | "only";

/** Context menu on a record (right click): targets are the selected records or the one record. */
export type ContextMenuState = {
  x: number;
  y: number;
  targets: string[];
  /** Tags of the single record (check marks); empty for several. */
  tags: number[];
  path?: string | null;
  sha256?: string | null;
  recordKey?: string | null;
  /** Folder of the file system (ADR 0069): the menu offers the folder filter instead. */
  folder?: string;
  /** Duplicates behind the targets (merged rows, ADR 0072): tags apply to them too. */
  duplicates?: number;
} | null;

/** Tag/comment popover. `duplicates`: number of duplicates behind the targets (merged rows, ADR 0072);
 *  the tag dialog then offers to tag them along (default on). `tagId`: preselected tag of a new
 *  comment (opened from a tag in the tag popover, ADR 0046). */
export type Annotating = { kind: "tag" | "comment" | "manage"; targets: string[]; anchor: DOMRect; currentTags: number[]; duplicates?: number; tagId?: number } | null;

type Ctx = {
  meta: CaseMeta;
  readOnly: boolean;
  view: View;
  setView: (v: View) => void;
  nav: Nav;
  setNav: (n: Nav) => void;
  search: string;
  setSearch: (q: string) => void;
  /** The search has no word the full text indexes (only emoji or punctuation, decision R4): it is
   *  not applied, not counted as a filter, and the search field says so. */
  searchIgnored: boolean;
  tagFilter: { mode: TagMode; ids: number[] };
  setTagFilter: (f: { mode: TagMode; ids: number[] }) => void;
  commentFilter: CommentMode;
  setCommentFilter: (m: CommentMode) => void;
  errorsOnly: boolean;
  setErrorsOnly: (b: boolean) => void;
  bookmarkedOnly: boolean;
  setBookmarkedOnly: (b: boolean) => void;
  /** Deleted (recovered) records: include (default), only these, or hide. */
  deletedMode: DeletedMode;
  setDeletedMode: (m: DeletedMode) => void;
  carvedMode: CarvedMode;
  setCarvedMode: (m: CarvedMode) => void;
  /** AI enrichment (ADR 0071): only records with a transcript or a translation. */
  enrichedMode: EnrichedMode;
  setEnrichedMode: (m: EnrichedMode) => void;
  /** Sources of a merged case (empty = all). */
  sourceFilter: string[];
  setSourceFilter: (s: string[]) => void;
  /** Folder filter (ADR 0069): records read from files in or below these folders (empty = off). */
  folderFilter: FolderFilter;
  setFolderFilter: (f: FolderFilter) => void;
  /** Filters of pictures and videos that are no table column: where the file comes from, and
   *  whether it carries a position. Applied only while pictures or videos are selected. */
  mediaFilter: MediaFilter;
  setMediaFilter: (f: MediaFilter) => void;
  /** Column filter the data view takes over the next time it opens (e.g. from the file system). */
  pendingFilter: { key: string; value: string } | null;
  setPendingFilter: (f: { key: string; value: string } | null) => void;
  /** File system: selected folder (tree on the left, files in the table). */
  filesDir: string;
  /** File system: table shows all files below `filesDir` (click on the file count in the tree). */
  filesRecursive: boolean;
  /** Select a folder; `recursive` (default no) lists all files below it, flat. */
  setFilesDir: (dir: string, recursive?: boolean) => void;
  /** Collapse duplicates: same content in the same description only once. */
  dedupe: boolean;
  setDedupe: (b: boolean) => void;
  /** List matching (ADR 0019): lists of the case, filter on hits. */
  lists: ListInfo[];
  reloadLists: () => Promise<void>;
  listFilter: { mode: "with" | "without"; ids: number[] };
  setListFilter: (f: { mode: "with" | "without"; ids: number[] }) => void;
  alertsOnly: boolean;
  setAlertsOnly: (b: boolean) => void;
  knownMode: KnownMode;
  setKnownMode: (m: KnownMode) => void;
  filterPanel: boolean;
  /** `auto`: opened or closed by the program (view change), not by the user. */
  setFilterPanel: (b: boolean, auto?: boolean) => void;
  /** A view opened a record: on a narrow window the filter panel closes (decision uiglobal F9,
   *  `filterLayout.ts`). */
  noteRecordOpened: () => void;
  tags: Tag[];
  reloadTags: () => Promise<void>;
  /** Increases with every tag/comment change; views then reload. */
  annotationVersion: number;
  /** Like `annotationVersion`, but a tag/comment change only counts while a filter reads the
   *  annotations (tags, comments, bookmarks, lists): counts, histograms, tree, map, tracks and
   *  column values cannot change otherwise. Every tag click would else recount the whole case
   *  (tens of millions of records) for every open view – per user on a shared server. Rows and
   *  details, which show the tags, keep using `annotationVersion`. */
  countVersion: number;
  bumpAnnotations: () => void;
  /** The state itself (`annotating`) is in [`useUi`]. */
  setAnnotating: (a: Annotating) => void;
  theme: "light" | "dark";
  setTheme: (t: "light" | "dark") => void;
  zone: Zone;
  setDisplayZone: (z: Zone) => void;
  /** Show images: all by default; blurred via the three-dot menu (session), then
   *  revealable one by one; hash set hits never. */
  unblurAll: boolean;
  isUnblurred: (m: MediaRef) => boolean;
  setUnblurAll: (on: boolean) => void;
  unblurImage: (m: MediaRef, on: boolean) => void;
  /** Show a message; the visible messages (`toasts`) are in [`useUi`]. */
  toast: (msg: string, action?: { label: string; run: () => void }) => void;
  /** Set/remove a tag with undo (toast and Ctrl+Z). If comments hang on an assignment being
   *  removed (ADR 0046), asks first; `false` if cancelled. `duplicates`: also for the duplicates
   *  of the targets (merged rows, ADR 0072). */
  applyTag: (targets: string[], tagId: number, on: boolean, duplicates?: boolean) => Promise<boolean>;
  /** Undo the last tag change. */
  undoTag: (change?: TagUndo) => Promise<void>;
  /** The states `contextMenu` and `shortcutsOpen` are in [`useUi`]. */
  setContextMenu: (m: ContextMenuState) => void;
  setShortcutsOpen: (b: boolean) => void;
  /** Shared filters for all queries (search, tags, comments, errors, bookmarks). */
  baseQuery: Query;
  activeFilterCount: number;
};

export type Toast = { id: number; msg: string; action?: { label: string; run: () => void } };

/**
 * Short-lived UI state: messages, context menu, tag/comment popover, keyboard shortcuts.
 * A separate context so that a message or a right click does not redraw every view (and every
 * table cell). It is set via the stable functions from [`useApp`] (`toast`,
 * `setContextMenu`, `setAnnotating`, `setShortcutsOpen`); whoever only sets it does not depend on this context.
 */
type Ui = {
  toasts: Toast[];
  contextMenu: ContextMenuState;
  annotating: Annotating;
  shortcutsOpen: boolean;
};

const AppContext = createContext<Ctx | null>(null);
const UiContext = createContext<Ui | null>(null);
/** Only the search text: table cells (`Hl`) depend on it instead of the whole app state. */
const SearchContext = createContext("");
/** Only the blur: tiles and previews depend on it instead of the whole app state. */
const UnblurContext = createContext<((m: MediaRef) => boolean) | null>(null);

/** Short-lived state (messages, context menu, popover); only for the components that draw it. */
export function useUi(): Ui {
  const ctx = useContext(UiContext);
  if (!ctx) throw new Error("AppContext missing");
  return ctx;
}

/** Search text of the full-text search; empty outside an open case view (launcher). */
export function useSearch(): string {
  return useContext(SearchContext);
}

/** Like `useApp().isUnblurred`, without depending on the rest of the app state. */
export function useIsUnblurred(): (m: MediaRef) => boolean {
  const ctx = useContext(UnblurContext);
  if (!ctx) throw new Error("AppContext missing");
  return ctx;
}

export function useApp(): Ctx {
  const ctx = useContext(AppContext);
  if (!ctx) throw new Error("AppContext missing");
  return ctx;
}

/** Folder filter (ADR 0069). `recursive`: with subfolders; `mode`: include or exclude. */
export type FolderFilter = { paths: string[]; recursive: boolean; mode: "include" | "exclude" };
export const NO_FOLDERS: FolderFilter = { paths: [], recursive: true, mode: "include" };

/** Query parameters of the folder filter (`folders`, `foldersMode`, `foldersRecursive`). */
export function folderQuery(f: FolderFilter): Query {
  if (!f.paths.length) return {};
  return {
    folders: JSON.stringify(f.paths),
    foldersMode: f.mode === "exclude" ? "exclude" : undefined,
    foldersRecursive: f.recursive ? undefined : "0"
  };
}

export function initialTheme(): "light" | "dark" {
  return currentTheme();
}

/** The record key for the address; redraws the caller when a view opens another record. */
function useUrlRecord(): string | null {
  const [r, setR] = useState(getUrlRecord());
  useEffect(() => {
    setR(getUrlRecord());
    return subscribeUrlRecord(setR);
  }, []);
  return r;
}

/** A tree selection from an address, if the case has its group ("All" otherwise). Category and
 *  description stay as named: a view shows an empty list for one the case does not have. */
function knownNav(nav: Nav, meta: CaseMeta): Nav {
  return nav.group === ALL_NAV.group || meta.groups.some((g) => g.key === nav.group) ? nav : ALL_NAV;
}

/** Keeps view, tree selection, search and open record in the address (decision R9, see
 *  `urlState.ts`): a new history entry per view, selection or search, the open record replaces
 *  the current entry. Back and Forward apply the state of their entry; Back never leaves the case. */
function useAddressState(state: UrlState, apply: (s: UrlState) => void) {
  const applyRef = useRef(apply);
  applyRef.current = apply;
  useEffect(() => {
    const here = () => pageAddress(window.location.pathname, window.location.search);
    // Guard entry below the first state of the page: Back from the first state lands on it, and
    // the state goes on top again instead of leaving the case.
    try {
      history.replaceState({ flown6: "base" }, "", here() + window.location.hash);
      history.pushState({ flown6: "top" }, "", here() + window.location.hash);
    } catch {
      // history not available (sandboxed page): the address is not kept
      return;
    }
    const onPop = (e: PopStateEvent) => {
      const s = parseHash(window.location.hash);
      // A record no view has open (any more): shown in the panel over the view (`LinkedRecord`).
      const panel = s.r !== null && s.r !== getUrlRecord();
      applyRef.current(s);
      window.dispatchEvent(new CustomEvent(OPEN_RECORD_EVENT, { detail: panel ? s.r : null }));
      if ((e.state as { flown6?: string } | null)?.flown6 === "base") {
        try {
          history.pushState({ flown6: "top" }, "", here() + window.location.hash);
        } catch {
          // keep the page as it is
        }
      }
    };
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);
  const { view, nav, q, r } = state;
  useEffect(() => {
    const next = buildHash({ view, nav, q, r });
    const current = window.location.hash === "#" ? "" : window.location.hash;
    if (next === current) return;
    const url = pageAddress(window.location.pathname, window.location.search) + next;
    try {
      if (isNewStep(parseHash(current), { view, nav, q, r })) history.pushState({ flown6: "step" }, "", url || window.location.pathname);
      else history.replaceState(history.state, "", url || window.location.pathname);
    } catch {
      // the address is not kept
    }
  }, [view, nav, q, r]);
}

export function AppProvider({ meta, children }: { meta: CaseMeta; children: ReactNode }) {
  // View, tree selection and search start as the address names them (decision R9).
  const [fromAddress] = useState(() => {
    const s = parseHash(window.location.hash);
    return { ...s, nav: knownNav(s.nav, meta) };
  });
  const [view, setView] = useState<View>(fromAddress.view);
  const [nav, setNav] = useState<Nav>(fromAddress.nav);
  const [search, setSearch] = useState(fromAddress.q);
  const [tagFilter, setTagFilter] = useState<{ mode: TagMode; ids: number[] }>({ mode: "all", ids: [] });
  const [commentFilter, setCommentFilter] = useState<CommentMode>("all");
  const [errorsOnly, setErrorsOnly] = useState(false);
  const [bookmarkedOnly, setBookmarkedOnly] = useState(false);
  const [deletedMode, setDeletedMode] = useState<DeletedMode>("all");
  const [carvedMode, setCarvedMode] = useState<CarvedMode>("all");
  const [enrichedMode, setEnrichedMode] = useState<EnrichedMode>("all");
  // Default on: collapsing is a presentation, not a filter (does not count among the active filters).
  const [dedupe, setDedupe] = useState(true);
  const [sourceFilter, setSourceFilter] = useState<string[]>([]);
  const [folderFilter, setFolderFilter] = useState<FolderFilter>(NO_FOLDERS);
  const [mediaFilter, setMediaFilter] = useState<MediaFilter>(NO_MEDIA_FILTER);
  const [pendingFilter, setPendingFilter] = useState<{ key: string; value: string } | null>(null);
  const [filesSel, setFilesSel] = useState({ dir: "", recursive: false });
  const filesDir = filesSel.dir;
  const filesRecursive = filesSel.recursive;
  const setFilesDir = useCallback((dir: string, recursive = false) => setFilesSel({ dir, recursive }), []);
  const [lists, setLists] = useState<ListInfo[]>([]);
  const [listFilter, setListFilter] = useState<{ mode: "with" | "without"; ids: number[] }>({ mode: "with", ids: [] });
  const [alertsOnly, setAlertsOnly] = useState(false);
  const [knownMode, setKnownMode] = useState<KnownMode>("all");
  const [filterPanel, setFilterPanelState] = useState(true);
  /** The panel closed by itself when a record opened; reopening it keeps it open this session. */
  const autoClosed = useRef(false);
  const keptOpen = useRef(filterKeptOpen());
  const setFilterPanel = useCallback((open: boolean, auto = false) => {
    if (open && autoClosed.current && !auto) {
      keptOpen.current = true;
      keepFilterOpen();
    }
    autoClosed.current = false;
    setFilterPanelState(open);
  }, []);
  const filterPanelRef = useRef(filterPanel);
  filterPanelRef.current = filterPanel;
  const noteRecordOpened = useCallback(() => {
    if (!autoCollapses({ width: window.innerWidth, open: filterPanelRef.current, pinned: filterPinned(), keptOpen: keptOpen.current || filterKeptOpen() })) return;
    autoClosed.current = true;
    setFilterPanelState(false);
  }, []);
  const [tags, setTags] = useState<Tag[]>([]);
  const tagsRef = useRef<Tag[]>([]);
  tagsRef.current = tags;
  const [annotationVersion, setAnnotationVersion] = useState(0);
  const [countVersion, setCountVersion] = useState(0);
  /** Whether a filter reads the annotations (tags, comments, bookmarks, lists): only then does a
   *  tag/comment change alter counts. Set below from `baseQuery`. */
  const annotationFiltered = useRef(false);
  const [annotating, setAnnotating] = useState<Annotating>(null);
  const { theme } = useTheme();
  const [zone, setZoneState] = useState<Zone>(getZone());
  const [toasts, setToasts] = useState<Toast[]>([]);
  const [contextMenu, setContextMenu] = useState<ContextMenuState>(null);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const lastTag = useRef<TagUndo | null>(null);
  const [unblur, setUnblur] = useState<{ all: boolean; images: Set<string> }>({ all: true, images: new Set() });

  const toast = useCallback((msg: string, action?: { label: string; run: () => void }) => {
    const id = Date.now() + Math.random();
    setToasts((t) => [...t, { id, msg, action }]);
    // With an action (undo) visible for 8 s, otherwise 3.5 s.
    window.setTimeout(() => setToasts((t) => t.filter((x) => x.id !== id)), action ? 8000 : 3500);
  }, []);

  const reloadTags = useCallback(async () => {
    try {
      setTags(sortTags((await api.tags()).tags));
    } catch (e) {
      toast(t("Could not load tags: {error}", { error: (e as Error).message }));
    }
  }, [toast]);

  const listFilterRef = useRef(listFilter);
  listFilterRef.current = listFilter;
  const reloadLists = useCallback(async () => {
    try {
      const next = (await api.lists()).lists;
      setLists(next);
      // A list deleted here or by someone else must not stay in the data filter: the page would show
      // nothing, and a filter on a missing id could later be read as some other list's.
      const f = listFilterRef.current;
      const ids = f.ids.filter((id) => next.some((l) => l.id === id));
      if (ids.length !== f.ids.length) {
        setListFilter({ ...f, ids });
        toast(t("A deleted list was removed from the data filter."));
      }
    } catch (e) {
      toast(t("Lists could not be loaded: {error}", { error: (e as Error).message }));
    }
  }, [toast]);

  useEffect(() => {
    void reloadLists();
  }, [reloadLists]);

  // While a match is running, poll its status; afterwards the views reload (hits, filters).
  const busyLists = lists.some((l) => l.status === "matching" || l.status === "new" || l.status === "stale");
  useEffect(() => {
    if (!busyLists || api.readOnly) return;
    // A response that only arrives after the next status (e.g. after deleting a list)
    // must not overwrite it.
    let alive = true;
    const timer = window.setTimeout(() => {
      void api
        .lists()
        .then((r) => {
          if (!alive) return;
          setLists(r.lists);
          if (!r.lists.some((l) => l.status === "matching" || l.status === "new" || l.status === "stale")) {
            setAnnotationVersion((v) => v + 1);
            setCountVersion((v) => v + 1);
          }
        })
        // Keep polling after an error: otherwise "Matching running" would stay forever.
        .catch(() => alive && setLists((l) => [...l]));
    }, pollDelay(800));
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [lists, busyLists]);

  useEffect(() => {
    void reloadTags();
    api
      .unblur()
      .then((u) => setUnblur({ all: u.all, images: new Set(u.images) }))
      .catch((e: Error) => toast(t("Could not load the “show images” setting: {error}", { error: e.message })));
  }, [reloadTags]);

  const setTheme = useCallback((t: "light" | "dark") => setThemeMode(t), []);

  const setDisplayZone = useCallback((z: Zone) => {
    // The canonical name (or UTC for an unknown one); also stored for FLOW's case list.
    setZoneState(chooseZone(z));
    setAnnotationVersion((v) => v + 1);
    setCountVersion((v) => v + 1);
  }, []);

  const bumpAnnotations = useCallback(() => {
    setAnnotationVersion((v) => v + 1);
    if (annotationFiltered.current) setCountVersion((v) => v + 1);
    void reloadTags();
  }, [reloadTags]);

  /** Reverts one tag change: the one of the message clicked, without `change` the latest (Ctrl+Z). */
  const undoTag = useCallback(async (change?: TagUndo) => {
    const last = change ?? lastTag.current;
    if (!last || last.undone) return;
    // Each change is undone once, however often the message is clicked.
    last.undone = true;
    if (lastTag.current === last) lastTag.current = null;
    try {
      await api.setTag(last.targets, last.tagId, !last.on, false, last.duplicates);
      bumpAnnotations();
      toast(t("Undone."));
    } catch (e) {
      last.undone = false;
      lastTag.current ??= last;
      toast(t("Could not set tag: {error}", { error: (e as Error).message }));
    }
  }, [bumpAnnotations, toast]);

  const applyTag = useCallback(
    async (targets: string[], tagId: number, on: boolean, duplicates?: boolean) => {
      const name = tagsRef.current.find((x) => x.id === tagId)?.name ?? "";
      let lostComments = 0;
      let changed: TagChanged;
      try {
        changed = await api.setTag(targets, tagId, on, false, duplicates);
      } catch (e) {
        if (!(e instanceof CommentLossError)) throw e;
        if (!window.confirm(describeCommentLossQuestion(name, e.targets, e.comments))) return false;
        changed = await api.setTag(targets, tagId, on, true, duplicates);
        lostComments = e.comments;
      }
      bumpAnnotations();
      const msg = duplicates
        ? on
          ? tn(targets.length, "Tag “{tag}” set on {n} record and its duplicates", "Tag “{tag}” set on {n} records and their duplicates", { tag: name })
          : tn(targets.length, "Tag “{tag}” removed from {n} record and its duplicates", "Tag “{tag}” removed from {n} records and their duplicates", { tag: name })
        : on
          ? tn(targets.length, "Tag “{tag}” set on {n} record", "Tag “{tag}” set on {n} records", { tag: name })
          : tn(targets.length, "Tag “{tag}” removed from {n} record", "Tag “{tag}” removed from {n} records", { tag: name });
      if (lostComments > 0) {
        // Undo does not bring the comments back; so offer no undo.
        lastTag.current = null;
        toast(`${msg} · ${tn(lostComments, "{n} comment deleted", "{n} comments deleted")}`);
      } else {
        const undo = tagUndo(targets, tagId, on, duplicates, changed);
        lastTag.current = undo;
        // Nothing changed (every record had the tag already): nothing to undo.
        if (!undo) toast(msg);
        else toast(msg, { label: t("Undo"), run: () => void undoTag(undo) });
      }
      return true;
    },
    [bumpAnnotations, toast, undoTag]
  );

  // Ctrl+Z / Cmd+Z: undo the last tag change (not in input fields).
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      const el = e.target as HTMLElement | null;
      if (el && (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.isContentEditable)) return;
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && e.key.toLowerCase() === "z" && lastTag.current) {
        e.preventDefault();
        void undoTag();
      }
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [undoTag]);

  const isUnblurred = useCallback((m: MediaRef) => !m.blocked && (unblur.all || unblur.images.has(m.sha256)), [unblur]);
  const setUnblurAll = useCallback(
    (on: boolean) => {
      api
        .setUnblur({ all: on })
        .then((u) => setUnblur({ all: u.all, images: new Set(u.images) }))
        .catch((e: Error) => toast(e.message));
    },
    [toast]
  );
  const unblurImage = useCallback(
    (m: MediaRef, on: boolean) => {
      if (m.blocked) return;
      api
        .setUnblur({ image: m.sha256, on })
        .then((u) => setUnblur({ all: u.all, images: new Set(u.images) }))
        .catch((e: Error) => toast(e.message));
    },
    [toast]
  );

  const urlRecord = useUrlRecord();
  /** View and selection that Back/Forward just applied: their record stays in the address. */
  const popped = useRef<{ view: View; nav: Nav } | null>(null);
  useAddressState({ view, nav, q: search, r: urlRecord }, (s) => {
    const next = knownNav(s.nav, meta);
    popped.current = { view: s.view, nav: next };
    setView(s.view);
    setNav(next);
    setSearch(s.q);
    setUrlRecord(s.r);
  });
  // The open record belongs to its view and selection: another one closes it in the address.
  const firstNav = useRef(true);
  useEffect(() => {
    if (firstNav.current) {
      firstNav.current = false;
      return;
    }
    const p = popped.current;
    popped.current = null;
    if (p && p.view === view && p.nav === nav) return;
    setUrlRecord(null);
  }, [view, nav]);

  // Emoji or punctuation only: the server would add no search clause and show everything.
  const searchIgnored = search !== "" && !searchable(search);
  const effectiveSearch = searchIgnored ? "" : search;
  const baseQuery = useMemo<Query>(
    () => ({
      q: effectiveSearch || undefined,
      tagMode: tagFilter.mode === "all" ? undefined : tagFilter.mode,
      tags: tagFilter.ids.length ? tagFilter.ids.join(",") : undefined,
      commentMode: commentFilter === "all" ? undefined : commentFilter,
      errors: errorsOnly ? "only" : undefined,
      bookmarked: bookmarkedOnly ? "only" : undefined,
      deleted: deletedMode === "all" ? undefined : deletedMode,
      carved: carvedMode === "all" ? undefined : carvedMode,
      enriched: enrichedMode === "all" ? undefined : enrichedMode,
      lists: listFilter.ids.length ? listFilter.ids.join(",") : undefined,
      listMode: listFilter.ids.length && listFilter.mode === "without" ? "without" : undefined,
      alerts: alertsOnly ? "only" : undefined,
      known: knownMode === "all" ? undefined : knownMode,
      dedupe: dedupe ? "1" : undefined,
      sources: sourceFilter.length ? sourceFilter.join(",") : undefined,
      ...folderQuery(folderFilter)
    }),
    [effectiveSearch, tagFilter, commentFilter, errorsOnly, bookmarkedOnly, deletedMode, carvedMode, enrichedMode, listFilter, alertsOnly, knownMode, dedupe, sourceFilter, folderFilter]
  );

  /** Query parameters whose results depend on the annotations (sidecar `notes.` in the server's SQL);
   *  the full-text search does not read comments. */
  annotationFiltered.current = ["tags", "tagMode", "commentMode", "bookmarked", "lists", "listMode"].some((k) => baseQuery[k] !== undefined);

  const activeFilterCount =
    (effectiveSearch ? 1 : 0) +
    (tagFilter.mode !== "all" ? 1 : 0) +
    (commentFilter !== "all" ? 1 : 0) +
    (errorsOnly ? 1 : 0) +
    (bookmarkedOnly ? 1 : 0) +
    (deletedMode !== "all" ? 1 : 0) +
    (carvedMode !== "all" ? 1 : 0) +
    (enrichedMode !== "all" ? 1 : 0) +
    (listFilter.ids.length ? 1 : 0) +
    (alertsOnly ? 1 : 0) +
    (knownMode !== "all" ? 1 : 0) +
    (sourceFilter.length ? 1 : 0) +
    (folderFilter.paths.length ? 1 : 0) +
    // Origin and capture place act on pictures and videos in the data view only.
    (view === "data" ? Object.keys(mediaFilterQuery(nav, mediaFilter)).length : 0);

  // The objects change identity only when a contained field changes: otherwise every
  // render of this provider (every message, every context menu) would redraw all `useApp()` users. The setters
  // from `useState` and the `useCallback` functions are stable.
  // Also a case that the server shares for viewing only (ADR 0079).
  const readOnly = api.readOnly || serverViewOnly();
  const unblurAll = unblur.all;
  const value = useMemo<Ctx>(
    () => ({
      meta, readOnly, view, setView, nav, setNav, search, setSearch, searchIgnored, tagFilter, setTagFilter, commentFilter, setCommentFilter,
      errorsOnly, setErrorsOnly, bookmarkedOnly, setBookmarkedOnly, deletedMode, setDeletedMode, carvedMode, setCarvedMode, enrichedMode, setEnrichedMode, dedupe, setDedupe, sourceFilter, setSourceFilter, folderFilter, setFolderFilter, mediaFilter, setMediaFilter, pendingFilter, setPendingFilter, filesDir, filesRecursive, setFilesDir, lists, reloadLists, listFilter, setListFilter,
      alertsOnly, setAlertsOnly, knownMode, setKnownMode, filterPanel, setFilterPanel, noteRecordOpened, tags, reloadTags, annotationVersion, countVersion,
      bumpAnnotations, setAnnotating, theme, setTheme, zone, setDisplayZone, unblurAll, isUnblurred, setUnblurAll,
      unblurImage, toast, applyTag, undoTag, setContextMenu, setShortcutsOpen, baseQuery, activeFilterCount
    }),
    [
      meta, readOnly, view, nav, search, searchIgnored, tagFilter, commentFilter, errorsOnly, bookmarkedOnly, deletedMode, carvedMode, enrichedMode, dedupe, sourceFilter, folderFilter, mediaFilter, pendingFilter, filesDir, filesRecursive, setFilesDir, lists, reloadLists, listFilter,
      alertsOnly, knownMode, filterPanel, tags, reloadTags, annotationVersion, countVersion, bumpAnnotations, theme, setTheme, zone, setDisplayZone, unblurAll, isUnblurred, setUnblurAll,
      unblurImage, toast, applyTag, undoTag, baseQuery, activeFilterCount
    ]
  );
  const ui = useMemo<Ui>(() => ({ toasts, contextMenu, annotating, shortcutsOpen }), [toasts, contextMenu, annotating, shortcutsOpen]);
  return (
    <AppContext.Provider value={value}>
      <SearchContext.Provider value={effectiveSearch}>
        <UnblurContext.Provider value={isUnblurred}>
          <UiContext.Provider value={ui}>{children}</UiContext.Provider>
        </UnblurContext.Provider>
      </SearchContext.Provider>
    </AppContext.Provider>
  );
}

/** What the case was made from, in words (status lines, source panels): the stored image kind is a
 *  technical name ("fall", "directory", "raw+fat32"). Unknown kinds are shown as stored. */
export function scopeLabel(meta: CaseMeta): string {
  const kind = meta.meta.image_kind;
  if (!kind) return t("Image");
  const n = meta.sources?.length ?? 0;
  switch (kind) {
    case "fall":
      return n ? tn(n, "Case with {n} exhibit", "Case with {n} exhibits", { n }) : t("Case with exhibits");
    case "merge":
      return t("Merged case");
    case "directory":
      return t("Folder");
    case "itunes-backup":
      return t("iTunes backup");
    case "adb-backup":
      return t("Android backup (adb)");
  }
  // Container and file system of a disk image: "raw+fat32" → "Disk image (RAW, FAT32)".
  const parts = kind.split("+").filter(Boolean);
  if (parts.length > 1 && !parts.includes("vorschau")) return t("Disk image ({format})", { format: parts.map((p) => p.toUpperCase()).join(", ") });
  return t("Image ({kind})", { kind: imageKindLabel(kind) });
}

/**
 * Readable form of the stored `image_kind` ("e01+mbr+ntfs", "directory", "vorschau+…"): the
 * layers joined with "+" stay, words get their translation; format names (e01, ntfs, …) are
 * names and stay as they are. Only for display – the stored value is unchanged.
 */
export function imageKindLabel(kind: string): string {
  const words: Record<string, () => string> = {
    directory: () => t("folder"),
    // Preview of a running system (flown6-acquire preview.rs `PREVIEW_KIND`).
    vorschau: () => t("live preview"),
    merge: () => t("merged case"),
    fall: () => t("Case index"),
    "itunes-backup": () => t("iTunes backup")
  };
  return kind
    .split("+")
    .map((part) => words[part]?.() ?? part)
    .join("+");
}
