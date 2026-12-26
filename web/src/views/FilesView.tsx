// File system: directories and files of the image. Read live with the image; without the image from the
// paths in the case file (files that were read from) – then with a subtle hint.
// Versions (ADR 0064): deleted files and those from shadow copies stand at their
// original location; several versions of a path are one row that can be expanded.

import { Busy } from "../components/Busy";
import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { api, type FileEntry, type FileListing, type FileVersionRow, type MediaRef } from "../adapter";
import { formatBytes, formatBytesExact, formatCount, formatTime, shortHash } from "../format";
import { ALL_NAV } from "../model";
import { useApp } from "../state";
import { DataTable, type Sort, type TableColumn } from "../components/DataTable";
import { FILE_PAGE, useFileSource } from "./filePages";
import { Breadcrumb, MoreMenu, WorkspaceToolbar } from "../components/Toolbar";
import { ViewerLayout } from "../components/ViewerLayout";
import { cachedListing, folderLabel, inUnassigned, isUnassigned, listDir, splitUnassigned, useFilesEpoch, useFolderMenu } from "../components/DirTree";
import { ViewerHeader } from "../components/RecordViewer";
import { EyeButton, MediaStage } from "../components/Media";
import { mediaDownload } from "../components/viewers/media-kind";
import { HexView } from "../components/viewers/HexView";
import { IworkPane } from "../components/viewers/lazy";
import { IWORK_EXTENSIONS } from "../components/viewers/iwork/iwork";
import { TextPreview } from "../components/viewers/TextPreview";
import { MailPreview } from "../components/viewers/mail/MailPreview";
import { MAIL_EXTENSIONS } from "../components/viewers/mail/mail-parse";
import { ONENOTE_EXTENSIONS, OneNotePreview } from "../components/viewers/onenote/OneNotePreview";
import { looksLikeSqliteFile } from "../components/viewers/sqlite/sqlite-detect";
import { SqlitePane } from "../components/viewers/lazy";
import { Hl } from "../components/Highlight";
import { FsTime, sourceUnknownText, wallClock } from "../components/DetailSections";
import { t, tn } from "../i18n";
import { isAbort } from "../hooks";
import { sourceUnknown } from "../versions";
import { DownloadSmall, FolderIcon, Icon } from "../icons";
import { PlistView } from "../components/viewers/plist/PlistView";

const unix = (v: number | null | undefined) => (v === null || v === undefined ? "–" : formatTime(v * 1000));
type TimeKey = "mtime" | "ctime" | "atime" | "btime";
/** Text of a file time; a local time without zone (ADR 0088) as its wall-clock time. */
const fileTime = (f: FileEntry, k: TimeKey) => {
  const v = f[k];
  return v != null && f.localTimes?.includes(k) ? wallClock(v) : unix(v);
};
/** Table cell of a file time: a local time without zone gets a compact marker with tooltip. */
function TimeCell({ f, k }: { f: FileEntry; k: TimeKey }) {
  if (f[k] == null || !f.localTimes?.includes(k)) return <>{unix(f[k])}</>;
  return (
    <span title={t("The file system stores the local time of the writing computer without a time zone; it is kept as if it were UTC, the true offset is unknown.")}>
      {wallClock(f[k])} <span className="wb-badge">{t("local")}</span>
    </span>
  );
}
const TEXT_EXT = /\.(txt|log|csv|tsv|json|xml|ini|conf|cfg|md|html?|js|css|yaml|yml|sql|vcf|ics)$/i;
/** Property lists: binary ones decoded as a tree, XML ones as text (the "Plist" tab). */
const PLIST_EXT = /\.plist$/i;
const PLIST_MIME = /^application\/(x-)?(bplist|plist)/i;

type Tab = "preview" | "iwork" | "mail" | "onenote" | "plist" | "text" | "sqlite" | "hex" | "info";

function FileViewer({ f, onCollapse, onPrev, onNext }: { f: FileEntry; onCollapse: () => void; onPrev?: () => void; onNext?: () => void }) {
  const { setNav, setView, meta, setPendingFilter, isUnblurred } = useApp();
  const url = api.fileContentUrl(f.path);
  const media: MediaRef | null = f.media
    ? { sha256: f.media, md5: f.md5 ?? null, field: "file", mime: f.mime ?? null, size: f.size, hasThumb: f.hasThumb ?? true, path: f.path, blocked: false, available: meta.image.available ? "image" : "store", match: "exact", candidates: 1, lists: [], stack: null, frames: [] }
    : null;
  /** The file as the blur setting knows it. */
  const asRef = { sha256: f.sha256 ?? "", blocked: false } as MediaRef;
  const sqlite = looksLikeSqliteFile(f.name);
  const iwork = IWORK_EXTENSIONS.test(f.name) && f.kind === "file";
  const plist = f.kind === "file" && (PLIST_EXT.test(f.name) || PLIST_MIME.test(f.mime ?? ""));
  const text = TEXT_EXT.test(f.name);
  // Mail file that is not in the media store: read from the image like the text tab.
  const mail = MAIL_EXTENSIONS.test(f.name) && f.kind === "file" && !media;
  // OneNote section or table of contents (ADR 0092): read on the server, not in the HTML export.
  const onenote = ONENOTE_EXTENSIONS.test(f.name) && f.kind === "file" && !!api.oneNote;
  // Only the name is known (or the content was overwritten): there is nothing to show but the details.
  const tabs: Array<[Tab, string]> = f.contentUnknown ? [["info", t("Details")]] : [
    ...((media ? [["preview", t("Preview")]] : []) as Array<[Tab, string]>),
    ...((iwork && !media ? [["iwork", "iWork"]] : []) as Array<[Tab, string]>),
    ...((mail ? [["mail", t("E-mail")]] : []) as Array<[Tab, string]>),
    ...((onenote ? [["onenote", "OneNote"]] : []) as Array<[Tab, string]>),
    ...((sqlite ? [["sqlite", "SQLite"]] : []) as Array<[Tab, string]>),
    ...((plist ? [["plist", "Plist"]] : []) as Array<[Tab, string]>),
    ...((text ? [["text", t("Text")]] : []) as Array<[Tab, string]>),
    ["hex", "Hex"],
    ["info", t("Details")]
  ];
  const [tab, setTab] = useState<Tab>(tabs[0][0]);
  const available = meta.image.available || !!f.media;
  // The original as a file, named `<sha8>_<name>` (decision D7b): from the media store when it is
  // a medium (the server names the download), otherwise read from the image.
  const fromStore = media ? mediaDownload(media, api) : null;
  const dlName = fromStore?.name ?? (f.sha256 ? `${f.sha256.slice(0, 8)}_${f.name}` : f.name);
  const dlHref = fromStore?.href ?? url;
  const download =
    available && f.kind === "file" && dlHref !== "#" ? (
      <a className="viewer-frame__action-button" href={dlHref} download={dlName} title={t("Download original")} aria-label={t("Download original")}>
        <DownloadSmall />
      </a>
    ) : null;
  return (
    <div className="viewer-frame">
      <ViewerHeader title={f.name} subtitle={`${sourceUnknownText(f.path, f.sha256) ?? formatBytes(f.size)} · ${f.path}`} onPrev={onPrev} onNext={onNext} navLabel={t("Previous/next file")} onCollapse={onCollapse} actions={download} />
      <div className="viewer-tab-bar" role="tablist" aria-label={t("Viewer tabs")}>
        {tabs.map(([k, l]) => (
          <button key={k} type="button" role="tab" aria-selected={tab === k} className={tab === k ? "viewer-tab viewer-tab--active" : "viewer-tab"} onClick={() => setTab(k)}>
            {l}
          </button>
        ))}
      </div>
      <div className="viewer-frame__body" role="tabpanel">
        {tab !== "info" && !available ? (
          <p className="reports-hint">{t("Content not available: without image only files in the media store.")}</p>
        ) : tab === "preview" && media ? (
          <MediaStage m={media} />
        ) : tab === "iwork" ? (
          // Pages of a document are pictures too; without a hash only the switch for all applies.
          <IworkPane url={url} blurred={!isUnblurred(asRef)} eye={f.sha256 ? <EyeButton m={asRef} on={isUnblurred(asRef)} doc /> : null} />
        ) : tab === "mail" ? (
          <MailPreview url={url} size={f.size} fallback={<HexView url={url} size={f.size} />} />
        ) : tab === "onenote" ? (
          <OneNotePreview path={f.path} fallback={<HexView url={url} size={f.size} />} />
        ) : tab === "sqlite" ? (
          <SqlitePane contentUrl={url} fileSize={f.size} />
        ) : tab === "plist" ? (
          <PlistView url={url} size={f.size} />
        ) : tab === "text" ? (
          <TextPreview url={url} size={f.size} />
        ) : tab === "hex" ? (
          <HexView url={url} size={f.size} />
        ) : (
          <div className="viewer-stack">
            <dl className="list-match__facts">
              <dt>{t("Path")}</dt>
              <dd>
                <code>{f.path}</code>
              </dd>
              <dt>{t("Size")}</dt>
              <dd>{sourceUnknownText(f.path, f.sha256) ? "–" : formatBytesExact(f.size)}</dd>
              {f.recordedSize != null && (
                <>
                  <dt>{t("Size in the file system record")}</dt>
                  <dd title={t("The content is lost (clusters reused); the file system record still names this size.")}>{formatBytes(f.recordedSize)}</dd>
                </>
              )}
              <dt>mtime</dt>
              <dd>
                <FsTime v={f.mtime} local={f.localTimes?.includes("mtime")} />
              </dd>
              <dt>ctime</dt>
              <dd>
                <FsTime v={f.ctime} local={f.localTimes?.includes("ctime")} />
              </dd>
              <dt>atime</dt>
              <dd>
                <FsTime v={f.atime} local={f.localTimes?.includes("atime")} />
              </dd>
              <dt>btime</dt>
              <dd>
                <FsTime v={f.btime} local={f.localTimes?.includes("btime")} />
              </dd>
              <dt>SHA-256</dt>
              <dd title={sourceUnknownText(f.path, f.sha256) ?? (f.contentUnknown ? t("Only the name is known or the content was overwritten: there is no hash, the file is not counted as an empty file.") : undefined)}>
                {f.sha256 ? <code>{f.sha256}</code> : f.contentUnknown ? t("content unknown") : t("not in the case")}
              </dd>
              {f.md5 ? (
                <>
                  <dt>MD5</dt>
                  <dd>
                    <code>{f.md5}</code>
                  </dd>
                </>
              ) : null}
              <dt>{t("Records")}</dt>
              <dd>{formatCount(f.records)}</dd>
            </dl>
            {f.records > 0 ? (
              <button
                type="button"
                className="ui-button ui-button--tonal ui-button--sm"
                onClick={() => {
                  setNav(ALL_NAV);
                  // Exactly this file: a "contains" filter would also match `x.db-wal` or the deleted `[deleted]/…/x.db`.
                  setPendingFilter({ key: "path", value: `=${JSON.stringify([f.path])}` });
                  setView("data");
                }}
              >
                {t("Show records from this file")}
              </button>
            ) : null}
          </div>
        )}
      </div>
    </div>
  );
}

/** Table row: file, folder or expanded version of a file. */
type Row = FileEntry & { versionOf?: string; compare?: FileVersionRow["compare"]; source?: string; snapshot?: number };

/** Marker of the state of a file or version. */
export function stateLabel(r: { state?: string; source?: string; snapshot?: number }): string {
  switch (r.state) {
    case "current":
      return t("today");
    case "snapshot":
      return r.snapshot ? t("shadow copy {n}", { n: r.snapshot }) : t("only in shadow copy");
    case "earlier":
      return t("earlier state");
    case "deleted":
      return t("deleted");
    case "name-only":
      return t("deleted, name only");
    case "carved":
      return t("carved");
    default:
      return "";
  }
}

/** What is with the content of a file, in plain words (no mark, no colour). */
/** A version compared with today's file, in plain words. */
function compareLabel(c: FileVersionRow["compare"] | undefined): string {
  return c === "differs" ? t("differs from today") : c === "same" ? t("same as today") : c === "no-current" ? t("not present today") : "";
}

export function contentState(r: { kind: string; path: string; state?: string; snapshot?: number; deleted?: boolean; recordedSize?: number; size: number }): string {
  if (r.kind === "dir") return r.deleted && !inUnassigned(r.path) ? t("no file in it today") : "";
  // Placeholder of a lost source file: whether that file exists today is not known (ADR 0065).
  if (r.size === 0 && sourceUnknown(r.path, null)) return t("unknown");
  switch (r.state) {
    case undefined:
    case "current":
      return t("present");
    case "snapshot":
      return r.snapshot ? t("only in shadow copy {n}", { n: r.snapshot }) : t("only in shadow copy");
    case "earlier":
      return t("earlier state");
    case "deleted":
      return r.recordedSize != null ? t("deleted, content overwritten") : r.size > 0 ? t("deleted, content recovered") : t("deleted, empty");
    case "name-only":
      return r.recordedSize != null ? t("deleted, content overwritten") : t("deleted, name only");
    case "carved":
      return t("carved, without name and folder");
    default:
      return "";
  }
}

/** Versions opened at once by "Earlier versions below the file" (one request per file). */
const AUTO_VERSIONS = 300;

export function FilesView() {
  const { toast, filesDir: dir, filesRecursive: recursive, setFilesDir, setFolderFilter, setView } = useApp();
  const folderMenu = useFolderMenu();
  // The folder comes from the directory tree on the left (or "Show in file system" in the context menu).
  const setDir = setFilesDir;
  const [q, setQ] = useState("");
  const [query, setQuery] = useState("");
  const [data, setData] = useState<FileListing | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [retry, setRetry] = useState(0);
  const [moreHint, setMoreHint] = useState(false);
  const [selected, setSelected] = useState<FileEntry | null>(null);
  // Selected subfolder row (highlight only; double click or Enter opens it).
  const [selectedDir, setSelectedDir] = useState<string | null>(null);
  // Expanded versions per original path.
  const [expanded, setExpanded] = useState<Record<string, FileVersionRow[] | "loading" | "error">>({});
  // Order of the folder's files, asked from the server per folder (files-04); null = by name.
  const [sort, setSort] = useState<Sort>(null);
  // Switches of the "…" menu: show the earlier versions below every file; only those that differ.
  const [allVersions, setAllVersions] = useState(false);
  const [differingOnly, setDifferingOnly] = useState(false);
  // Other folder: selection and search belong to the previous one.
  useEffect(() => {
    setSelected(null);
    setSelectedDir(null);
    setQuery("");
    setQ("");
    setExpanded({});
    setSort(null);
  }, [dir, recursive]);
  /** `auto`: opened by "Earlier versions below the file"; a failure then stands in the row only. */
  const toggleVersions = (r: FileEntry, auto = false) => {
    const orig = r.orig ?? r.path;
    // After a failed load the click tries again.
    if (expanded[orig] && expanded[orig] !== "error") {
      setExpanded((e) => {
        const n = { ...e };
        delete n[orig];
        return n;
      });
      return;
    }
    setExpanded((e) => ({ ...e, [orig]: "loading" }));
    api
      .fileVersions(orig)
      .then((v) => setExpanded((e) => (e[orig] ? { ...e, [orig]: v.versions } : e)))
      .catch((err: Error) => {
        if (!auto) toast(err.message);
        // Kept as failed: without the entry the switch for all files would ask again without end.
        setExpanded((e) => (e[orig] ? { ...e, [orig]: "error" } : e));
      });
  };

  // Every list comes page by page, loaded where the table is (files-04).
  const flat = recursive || !!query;
  const sortParam = !flat && sort ? `${sort.key}.${sort.dir}` : undefined;
  const gen = useRef(0);
  const epoch = useFilesEpoch();
  const shown = useRef("");
  useEffect(() => {
    const g = ++gen.current;
    const ac = new AbortController();
    // A completed listing of the same folder replaces the preliminary one without flicker.
    const same = shown.current === `${dir}|${query}|${recursive}|${sortParam ?? ""}`;
    shown.current = `${dir}|${query}|${recursive}|${sortParam ?? ""}`;
    setError(null);
    // A folder opened before (or just listed by the tree) is drawn at once, without a loading state.
    const known = flat || sortParam ? undefined : cachedListing(dir);
    if (known) {
      setData(known);
      return () => {
        gen.current++;
        ac.abort();
      };
    }
    if (!same) setData(null);
    (flat || sortParam ? api.files(dir, query || undefined, { recursive, limit: FILE_PAGE, sort: sortParam }, ac.signal) : listDir(dir))
      .then((d) => g === gen.current && setData(d))
      .catch((e: Error) => {
        if (g !== gen.current || isAbort(e)) return;
        setError(e.message);
        toast(e.message);
      });
    return () => {
      gen.current++;
      ac.abort();
    };
  }, [dir, query, recursive, retry, epoch, sortParam]);

  // The table shows the subfolders of the selected folder first (also in the tree on the left), then its
  // files; recursively or, for a search, all (matching) files below it with a path relative to the folder.
  // Folders for files without a folder (carved, orphaned) stand last, as in the tree.
  const dirRows: Row[] = useMemo(() => (data && !data.flat ? [...splitUnassigned(data.dirs).placed, ...splitUnassigned(data.dirs).unassigned] : []), [data]);
  // Files are loaded page by page where the table is (a jump to the end of 150 000 files asks for
  // that page only); opened versions stand below their file.
  const fetchFiles = useCallback(
    (offset: number, limit: number, signal: AbortSignal) => api.files(dir, flat ? query || undefined : undefined, { recursive: flat ? recursive : false, offset, limit, sort: sortParam }, signal),
    [dir, flat, query, recursive, sortParam]
  );
  const source = useFileSource(data, dirRows, `${dir}|${query}|${recursive}|${sortParam ?? ""}|${epoch}`, fetchFiles, expanded, differingOnly, (msg, run) => toast(msg, { label: t("Try again"), run }));
  const rows: Row[] = source.loaded;
  // "Earlier versions below the file": open the stacks of the loaded files, a few at a time.
  useEffect(() => {
    if (!allVersions) return;
    const loadingNow = Object.values(expanded).filter((v) => v === "loading").length;
    if (loadingNow >= 6 || Object.keys(expanded).length >= AUTO_VERSIONS) return;
    const next = rows.filter((f) => f.kind === "file" && !f.versionOf && f.versions && !expanded[f.orig ?? f.path]).slice(0, 6 - loadingNow);
    next.forEach((f) => toggleVersions(f, true));
  }, [allVersions, rows, expanded]);
  const versionsCapped = allVersions && Object.keys(expanded).length >= AUTO_VERSIONS && rows.some((f) => f.kind === "file" && !f.versionOf && f.versions && !expanded[f.orig ?? f.path]);
  const withVersions = rows.some((f) => f.kind === "file" && !f.versionOf && f.versions);
  const parts = dir ? dir.split("/") : [];
  const largest = rows.reduce((n, r) => Math.max(n, r.size ?? 0), 0);
  // The "State" column only says something when a row has a state or versions: otherwise it is left out.
  // Stable between renders (a click selects a row): the table measures its rows again whenever `columns` changes.
  const allColumns = useMemo<Array<TableColumn<Row>>>(() => [
    {
      key: "name",
      label: t("Name"),
      width: 300,
      kind: "primary",
      // Sortable in a folder listing (files-04), display only in flat lists.
      display: flat,
      value: (r) => r.name,
      render: (r) =>
        r.versionOf ? (
          <span className="files__version" title={r.path}>
            ↳ {stateLabel(r)}
            {r.source && r.state !== "snapshot" ? ` (${r.source})` : ""}
          </span>
        ) : (
          <span className={[r.kind === "dir" ? "files__dir" : r.inCase ? "" : "files__outside", r.deleted || r.state ? "files__gone" : ""].join(" ")} title={r.orig ?? r.path}>
            {r.kind === "dir" ? <FolderIcon /> : null}
            {r.kind === "dir" && isUnassigned(r.name) ? `${t("Not assignable")} – ${folderLabel(r.name)}` : <Hl text={r.name} />}
          </span>
        )
    },
    {
      key: "state",
      label: t("State"),
      width: 270,
      kind: "compact",
      display: true,
      value: (r) => (r.versionOf ? compareLabel(r.compare) : [contentState(r), r.versions ? tn(r.versions, "+1 version", "+{n} versions", { n: r.versions }) : ""].filter(Boolean).join(" · ")),
      // Plain words, no mark and no colour; the stack of earlier versions opens from here.
      render: (r) =>
        r.versionOf ? (
          <span className="files__state-text">{compareLabel(r.compare)}</span>
        ) : (
          <span className="files__state-line">
            <span className="files__state-text">{contentState(r)}</span>
            {r.versions ? (
              <button
                type="button"
                className="files__stack-toggle"
                aria-expanded={Array.isArray(expanded[r.orig ?? r.path])}
                title={expanded[r.orig ?? r.path] === "error" ? t("The versions could not be loaded; click to try again.") : t("More versions of this file – expand to view")}
                onClick={(e) => {
                  e.stopPropagation();
                  toggleVersions(r);
                }}
              >
                {expanded[r.orig ?? r.path] === "error" ? "⚠ " : expanded[r.orig ?? r.path] ? "▾ " : "▸ "}
                {tn(r.versions, "+1 version", "+{n} versions", { n: r.versions })}
                {r.differs ? ` · ${tn(r.differs, "1 differs", "{n} differ", { n: r.differs })}` : ""}
              </button>
            ) : null}
          </span>
        )
    },
    {
      key: "size",
      label: t("Size"),
      width: 110,
      kind: "compact",
      className: "table-cell--num",
      display: flat,
      value: (r) => (sourceUnknownText(r.path, r.sha256) ? "–" : formatBytes(r.size)),
      // A fine bar under the size: share of the largest entry in this listing.
      render: (r) => (
        <span
          className="size-cell"
          style={{ "--share": r.size && largest ? `${Math.max(2, Math.round((r.size / largest) * 100))}%` : "0%" } as CSSProperties}
          title={r.recordedSize != null ? `${t("Size in the file system record")}: ${formatBytes(r.recordedSize)}` : undefined}
        >
          {sourceUnknownText(r.path, r.sha256) ? "–" : formatBytes(r.size)}
          {r.recordedSize != null && <span className="muted"> ({formatBytes(r.recordedSize)})</span>}
        </span>
      )
    },
    { key: "files", label: t("Files"), width: 90, kind: "compact", className: "table-cell--num", display: true, value: (r) => (r.kind === "dir" ? formatCount(r.files ?? 0) : "") },
    { key: "mtime", label: t("Modified"), width: 170, kind: "timestamp", display: flat, value: (r) => (r.kind === "dir" ? "" : fileTime(r, "mtime")), render: (r) => (r.kind === "dir" ? "" : <TimeCell f={r} k="mtime" />) },
    { key: "btime", label: t("Created"), width: 170, kind: "timestamp", display: flat, value: (r) => (r.kind === "dir" ? "" : fileTime(r, "btime")), render: (r) => (r.kind === "dir" ? "" : <TimeCell f={r} k="btime" />) },
    { key: "sha256", label: "SHA-256", width: 120, kind: "compact", display: true, value: (r) => (r.sha256 ? shortHash(r.sha256) : r.contentUnknown ? t("content unknown") : "") },
    // Folders: how many files below them were read into the case (not records).
    { key: "records", label: t("Records"), width: 100, kind: "compact", display: true, value: (r) => (r.kind === "dir" ? (r.inCase ? tn(Number(r.inCase), "{n} file in the case", "{n} files in the case", { n: formatCount(Number(r.inCase)) }) : "") : r.records ? formatCount(r.records) : "") }
  ], [expanded, largest, flat]);
  const columns = allColumns;

  const main = (
    <>
      <WorkspaceToolbar
        where={
          <Breadcrumb
            trail={[{ label: t("File system"), onClick: () => setDir("") }, ...parts.slice(0, -1).map((p, i) => ({ label: isUnassigned(p) ? `${t("Not assignable")} – ${folderLabel(p)}` : p, onClick: () => setDir(parts.slice(0, i + 1).join("/")) }))]}
            current={`${parts.length ? (isUnassigned(parts[parts.length - 1]) ? `${t("Not assignable")} – ${folderLabel(parts[parts.length - 1])}` : parts[parts.length - 1]) : t("Root")}${recursive ? ` · ${t("recursive")}` : ""}`}
          />
        }
        what={
          !data
            ? error ?? <Busy variant="inline" label={t("loading …")} />
            : flat
              ? `${query ? tn(data.totalFiles, "{n} hit", "{n} hits", { n: formatCount(data.totalFiles) }) : t("{n} files in all subfolders", { n: formatCount(data.totalFiles) })}${data.truncated ? ` · ${t("{n} loaded", { n: formatCount(data.files.length) })}` : ""}`
              : `${tn(data.dirs.length, "{n} folder", "{n} folders", { n: formatCount(data.dirs.length) })} · ${tn(data.totalFiles, "{n} file", "{n} files", { n: formatCount(data.totalFiles) })}${data.truncated ? ` · ${t("the first {n}", { n: formatCount(data.files.length) })}` : ""}`
        }
      >
        {dir ? (
          <button
            type="button"
            className="ui-button ui-button--tonal files__to-data"
            title={t("Show the records read from files in this folder (folder filter)")}
            onClick={() => {
              setFolderFilter({ paths: [dir], recursive: true, mode: "include" });
              setView("data");
            }}
          >
            {t("Filter data by this folder")}
          </button>
        ) : null}
        <form
          className="files__search"
          role="search"
          onSubmit={(e) => {
            e.preventDefault();
            setQuery(q.trim());
          }}
        >
          <input type="search" placeholder={t("Path contains … (below this folder)")} aria-label={t("Path contains …")} value={q}
            onInput={(e) => {
              const v = (e.target as HTMLInputElement).value;
              setQ(v);
              // Field cleared (also via the search field's ✕): the search no longer applies.
              if (!v.trim()) setQuery("");
            }}
          />
        </form>
        <MoreMenu
          entries={[
            { kind: "heading", label: t("Versions") },
            {
              kind: "item",
              label: t("Earlier versions below the file"),
              checked: allVersions,
              disabled: !withVersions && !allVersions,
              title: t("Opens the earlier states (deleted, shadow copies) below today's file for every file of this listing, each compared with today's file."),
              onSelect: () => {
                if (allVersions) setExpanded({});
                setAllVersions(!allVersions);
              }
            },
            { kind: "item", label: t("Only versions that differ"), checked: differingOnly, title: t("Hides versions with the same content as today's file."), onSelect: () => setDifferingOnly(!differingOnly) },
            { kind: "item", label: t("Collapse all versions"), disabled: Object.keys(expanded).length === 0, onSelect: () => { setAllVersions(false); setExpanded({}); } }
          ]}
        />
      </WorkspaceToolbar>
      {data?.pending ? (
        <p className="files__notice" role="status">
          {t("The image is still being read: shown so far are the files known from the case. The view completes itself.")}
        </p>
      ) : null}
      {versionsCapped ? (
        <p className="files__notice" role="status">
          {t("Earlier versions are open for the first {n} files; open those of the others in the “State” column.", { n: formatCount(AUTO_VERSIONS) })}
        </p>
      ) : null}
      {data?.source === "case" ? (
        <p className="files__notice files__notice--hint" role="note">
          <Icon name="info" />
          <span>
            {t("Opened without image: the tree shows only the {n} paths from the case file.", { n: formatCount(data.caseFiles ?? 0) })}{" "}
            {moreHint ? (
              `${t("Files without a description are missing; contents come only from the media store.")} ${t("Open with --image to see all files of the image.")}`
            ) : (
              <button type="button" className="reports-link-button" onClick={() => setMoreHint(true)}>
                {t("More about this")}
              </button>
            )}
          </span>
        </p>
      ) : null}
      <div className="analysis-stage wb-stage">
        <div className="wb-stage__main">
          <DataTable
            rows={rows}
            source={source}
            loading={!data && !error}
            total={source.count}
            scrollKey={`${dir}|${query}|${recursive}|${sortParam ?? ""}`}
            columns={columns}
            rowKey={(r) => `${r.kind}:${r.path}`}
            rowMark={(r) => (r.state && r.state !== "current" ? { title: stateLabel(r), deleted: true, className: r.versionOf ? "files__row--version" : undefined } : r.deleted ? { title: t("No file in this folder today"), deleted: true } : null)}
            selectedKey={selected ? `file:${selected.path}` : selectedDir !== null ? `dir:${selectedDir}` : null}
            onSelect={(r) => {
              if (r.kind === "dir") {
                setSelected(null);
                setSelectedDir(r.path);
              } else {
                setSelectedDir(null);
                setSelected(r);
              }
            }}
            onActivate={(r) => {
              if (r.kind === "dir") setDir(r.path);
            }}
            onRowContextMenu={(r, e) => {
              if (r.kind === "dir") folderMenu(r.path, e);
            }}
            // Files of a folder sort on the server, per folder and on request (files-04); flat lists
            // (all files below, search) keep the path order.
            sort={flat ? null : sort}
            onSort={(s) => !flat && setSort(s)}
            filters={{}}
            onFilter={() => undefined}
            showFilters={false}
            empty={
              <div className="media-gallery__empty">
                {error ? (
                  <div role="alert">
                    <p>{error}</p>
                    <button type="button" className="ui-button ui-button--tonal" onClick={() => setRetry((r) => r + 1)}>{t("Try again")}</button>
                  </div>
                ) : !data ? null : query ? t("No matches below this folder.") : recursive ? t("No files below this folder.") : t("Empty folder.")}
              </div>
            }
          />
        </div>
      </div>
    </>
  );
  // Previous/next file of the table (folders and version rows are skipped).
  const fileRows = rows.filter((r) => r.kind === "file" && !r.versionOf);
  const at = selected ? fileRows.findIndex((r) => r.path === selected.path) : -1;
  const prev = at > 0 ? fileRows[at - 1] : undefined;
  const next = at >= 0 && at + 1 < fileRows.length ? fileRows[at + 1] : undefined;
  // One viewer per file (`key`): its tabs start over, and the previous file's tab never asks for the new file.
  return (
    <ViewerLayout
      main={main}
      viewer={selected ? <FileViewer key={selected.path} f={selected} onCollapse={() => setSelected(null)} onPrev={prev ? () => setSelected(prev) : undefined} onNext={next ? () => setSelected(next) : undefined} /> : null}
      collapsed={!selected}
      empty={!selected}
      onCollapsed={(c) => c && setSelected(null)}
    />
  );
}
