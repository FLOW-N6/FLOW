import { Busy } from "./Busy";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { api, type ArtifactDetail, type ArtifactRow, type DescriptionInfo } from "../adapter";
import { formatBytesExact, formatCount, recordTime, shortHash } from "../format";
import { CollapseIcon, DownloadSmall, NextIcon, PrevIcon } from "../icons";
import { deletedLabel, detailFields, isOwnImporter, STATUS_LABEL } from "../model";
import { useApp, useSearch } from "../state";
import { cachedDetail, isAbort, loadDetail } from "../hooks";
import { callOf, contactShownFields, detailHead, eventDataOf, logonType, mailOf, postOf, textOf, urlOf } from "../present";
import { CallBlock, ContactBlock, ExtractionNotes, FieldSections, FsTime, HashBlock, fnTimeRows, hashNoteText, sourceUnknownText, MacbBlock, MailBlock, MediaFacts, ProvenanceBrief, Sec, WebBlock, macbOf, recordHash } from "./DetailSections";
import { recordLink } from "../recordLink";
import { tagLabel } from "./Annotations";
import { looksLikeSqliteFile } from "./viewers/sqlite/sqlite-detect";
import { SqlitePane } from "./viewers/lazy";
import { readableLabel } from "../readable";
import { t, tn } from "../i18n";
import { useSeedMark } from "../designs";
import { recordTarget } from "./Annotations";
import { MediaDownload, MediaStage, mediaMatch, mediaSummary } from "./Media";
import { mediaDownload, mediaFileName } from "./viewers/media-kind";
import { isAudio, useEnrichment, useEnrichStatus } from "../ai/api";
import { TranscriptBlock } from "../ai/Enriched";
import { ListHitChips, ListHitDetails } from "./ListHits";
import { CopiesPanel } from "./Copies";
import { HitNavigator, Hl, useHitNavigation } from "./Highlight";
import { LayoutSwitch } from "./ViewerLayout";
import { SourceTab } from "./SourcePanel";

export function ViewerHeader({ title, subtitle, kicker, group, marks, position, onPrev, onNext, actions, onCollapse, navLabel = t("Previous/next record") }: {
  /** Small line above the title naming the kind of record. */
  kicker?: string;
  /** Record group (communication, media …): a dot in its colour before the kicker. */
  group?: string;
  /** Marks at the end of the kicker line (tags, deleted). */
  marks?: ReactNode;
  /** Position in the list the record was opened from ("3 / 110"). */
  position?: string;
  title: string;
  subtitle?: string;
  onPrev?: () => void;
  onNext?: () => void;
  actions?: ReactNode;
  onCollapse: () => void;
  navLabel?: string;
}) {
  return (
    <div className="viewer-frame__header">
      <div className={position !== undefined || marks !== undefined || group !== undefined ? "viewer-frame__title viewer-frame__title--record" : "viewer-frame__title"}>
        {kicker || marks ? (
          <span className="viewer-frame__kicker-line">
            {group ? <span className="st-dot" data-group={group} aria-hidden="true" /> : null}
            {kicker ? <span className="viewer-frame__kicker" title={kicker}>{kicker}</span> : null}
            {marks ? <span className="viewer-frame__marks">{marks}</span> : null}
          </span>
        ) : null}
        <strong title={title}>{title}</strong>
        {subtitle ? <span title={subtitle}>{subtitle}</span> : null}
      </div>
      <div className="viewer-frame__bar">
        <div className="viewer-frame__bar-start">
          <div className="viewer-frame__nav" role="group" aria-label={navLabel}>
            <button type="button" className="viewer-frame__action-button" title={t("Previous item")} aria-label={t("Previous item")} disabled={!onPrev} onClick={onPrev}>
              <PrevIcon />
            </button>
            <button type="button" className="viewer-frame__action-button" title={t("Next item")} aria-label={t("Next item")} disabled={!onNext} onClick={onNext}>
              <NextIcon />
            </button>
          </div>
          {position ? <span className="viewer-frame__position">{position}</span> : null}
        </div>
        <div className="viewer-frame__actions">{actions}</div>
        <div className="viewer-frame__bar-end">
          <span className="viewer-window-buttons">
            <LayoutSwitch />
            <button type="button" className="viewer-window-button" aria-label={t("Collapse viewer")} title={t("Collapse viewer")} onClick={onCollapse}>
              <CollapseIcon />
            </button>
          </span>
        </div>
      </div>
    </div>
  );
}

/** Name and value side by side; the copy button of a row appears on hover or keyboard focus and
 *  copies the value as it is shown. */
export function KeyValues({ rows, title }: { rows: Array<[string, ReactNode]>; title?: string }) {
  const { toast } = useApp();
  const copy = (el: HTMLElement) => {
    const text = el.previousElementSibling?.textContent ?? "";
    navigator.clipboard
      ?.writeText(text)
      .then(() => toast(t("Copied")))
      .catch(() => toast(t("Could not copy")));
  };
  return (
    <div className="key-value-list">
      {title ? <h4 className="key-value-list__title">{title}</h4> : null}
      {rows.map(([k, v], i) => (
        <div key={`${k}-${i}`} className="key-value-list__row">
          <span>{k}</span>
          <strong>{v}</strong>
          <button type="button" className="key-value-list__copy" aria-label={t("Copy {label}", { label: k })} title={t("Copy")} onClick={(e) => copy(e.currentTarget)}>
            <CopyIcon />
          </button>
        </div>
      ))}
    </div>
  );
}

function CopyIcon() {
  return (
    <svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <rect x="5.5" y="5.5" width="8" height="8" rx="1.5" />
      <path d="M10.5 5.5v-2a1 1 0 0 0-1-1h-6a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2" />
    </svg>
  );
}

function Provenance({ title, rows, open }: { title: string; rows: Array<[string, ReactNode]>; open?: boolean }) {
  if (rows.length === 0) return null;
  return (
    <details className="viewer-provenance" open={open}>
      <summary className="viewer-provenance__summary">
        {title}
        <span className="viewer-provenance__count">{rows.length}</span>
      </summary>
      <div className="viewer-provenance__body">
        <KeyValues rows={rows} />
      </div>
    </details>
  );
}

export function SeedBadge({ d }: { d: DescriptionInfo | undefined }) {
  const seedMark = useSeedMark();
  if (!d) return null;
  if (d.local && isOwnImporter(d.id)) return <span className="wb-badge wb-badge--local" title={t("Read by an own importer of this installation (importer folder), not by the official catalog")}>{t("Own importer")}</span>;
  if (d.local) return <span className="wb-badge wb-badge--local" title={t("Written by FLOW Identify for a case; enters the official catalog only after device verification and the pull request")}>{t("Local – not in the official catalog")}</span>;
  if (d.seed) return seedMark ? <span className="wb-badge" title={t("Seed – not verified against real data")}>Seed</span> : null;
  if (d.verifiedBy.length) return <span className="wb-badge wb-badge--ok" title={d.verifiedBy.map((v) => `${v.by} (${v.date})`).join(", ")}>{t("verified by {names}", { names: d.verifiedBy.map((v) => v.by).join(", ") })}</span>;
  return <span className="wb-badge">{STATUS_LABEL[d.status] ?? d.status}</span>;
}

/** Source of a merged case (ADR 0022): the prefix under which the path lies. */
function mergedSource(path: string | null, sources: Array<{ name: string; prefix: string }> | undefined): string | null {
  if (!path || !sources?.length) return null;
  return sources.find((s) => path === s.prefix || path.startsWith(`${s.prefix}/`))?.name ?? null;
}

/** Provenance block: in every viewer the same collapsible block "Provenance" at the end of the details
 *  (source, origin, collection, record key, path, hashes, deleted, description file).
 *  With `detail`, raw time values, media mapping and timestamps of the source file are added. */
export function OriginBlock({ path, sourceSha256, d, detail, open, extra, summary }: {
  /** Text of the fold line; default "Provenance". */
  summary?: string;
  path: string | null;
  sourceSha256: string | null;
  d: DescriptionInfo | undefined;
  detail?: ArtifactDetail;
  open?: boolean;
  extra?: Array<[string, ReactNode]>;
}) {
  const { meta } = useApp();
  const seedMark = useSeedMark();
  const source = mergedSource(path, meta.sources);
  const sf = detail?.sourceFile;
  const fsTime = (name: "mtime" | "ctime" | "atime" | "btime") => <FsTime v={sf?.[name]} ms={sf?.[`${name}Ms`]} local={sf?.localTimes?.includes(name)} />;
  const hashNote = hashNoteText(sf);
  const unknown = sourceUnknownText(path, sourceSha256);
  const ex = detail?.extraction;
  const code = (v: string | null | undefined) => <code title={v ?? ""}>{v ?? "–"}</code>;
  const rows: Array<[string, ReactNode]> = [
    ...(source ? ([[t("Source"), source]] as Array<[string, ReactNode]>) : []),
    [t("Collection"), d ? `${d.title} (${d.id})` : (detail?.descriptionId ?? "–")],
    ...(detail
      ? ([
          [t("Origin"), code(detail.sourceRef)],
          [t("Record"), `#${detail.id}`],
          [t("Record key"), <code title={t("Stable across re-runs; tags and comments are attached to it")}>{detail.recordKey}</code>],
          [t("Deleted"), detail.deleted ? deletedLabel(detail) : t("no")],
          ...(detail.origin === "wal" ? ([[t("Origin of the content"), t("Only in the WAL, not in the main database file")]] as Array<[string, ReactNode]>) : []),
          ...(ex?.variant ? ([[t("Variant"), <code>{ex.variant}</code>]] as Array<[string, ReactNode]>) : []),
          ...(ex?.error ? ([[t("Incomplete file"), <span className="wb-error">{ex.error}</span>]] as Array<[string, ReactNode]>) : []),
          ...(ex?.notes ?? []).map((n) => [t("Reading limit"), n] as [string, ReactNode])
        ] as Array<[string, ReactNode]>)
      : []),
    ...(unknown ? ([[t("Source file"), <span className="wb-error">{unknown}</span>]] as Array<[string, ReactNode]>) : []),
    [t("Path"), code(path)],
    [t("SHA-256 source"), code(sourceSha256 || null)],
    ...(hashNote ? ([[t("Hash"), <span className="wb-error">{hashNote}</span>]] as Array<[string, ReactNode]>) : []),
    ...(detail?.tsField ? ([[t("Record time"), t("from field {field}", { field: detail.tsField })]] as Array<[string, ReactNode]>) : []),
    ...(sf ? ([["MD5", code(sf.md5 || null)], [t("Size"), unknown ? "–" : formatBytesExact(sf.size)]] as Array<[string, ReactNode]>) : []),
    [t("Description file"), d ? <code title={`${d.id} v${d.version}\nSHA-256 ${d.sha256}`}>{`${d.id} v${d.version} · ${shortHash(d.sha256, 16)}`}</code> : "–"],
    ...(seedMark || !d?.seed || d.local ? ([[t("Status"), <SeedBadge d={d} />]] as Array<[string, ReactNode]>) : []),
    ...(extra ?? [])
  ];
  const times = Object.entries(detail?.timeRaw ?? {}).map(([field, raw]) => [
    field,
    <span key={field}>
      {t("Raw value")} <code>{String(raw)}</code> → {String(detail?.data[field] ?? "–")}
    </span>
  ]) as Array<[string, ReactNode]>;
  const rawValues = Object.entries(detail?.rawValues ?? {}).map(([field, raw]) => [
    field,
    <span key={field}>
      {t("Raw value")} <code>{typeof raw === "object" ? JSON.stringify(raw) : String(raw)}</code> → {String(detail?.data[field] ?? "–")}
    </span>
  ]) as Array<[string, ReactNode]>;
  return (
    <details className="viewer-provenance wb-origin" open={open} aria-label={t("Provenance")}>
      <summary className="viewer-provenance__summary">{summary ?? t("Provenance")}</summary>
      <div className="viewer-provenance__body">
        <KeyValues rows={rows} />
        {detail ? (
          <>
            {detail.tsNs ? <KeyValues rows={[["ts (ns, UTC)", <code>{detail.tsNs}</code>]]} /> : null}
            <Provenance title={t("Time fields")} rows={times} />
            <Provenance title={t("Raw values")} rows={rawValues} />
            <Provenance title={t("Media matching")} rows={detail.media.map((m) => [m.field, `${m.path ?? "–"} · ${mediaMatch(m) ?? t("embedded")}`])} />
            {sf ? (
              <Provenance
                title={t("Source file")}
                rows={[
                  ["mtime", fsTime("mtime")],
                  ["ctime", fsTime("ctime")],
                  ["atime", fsTime("atime")],
                  ["btime", fsTime("btime")],
                  ...fnTimeRows(sf),
                  ["Inode", sf.inode ?? "–"]
                ]}
              />
            ) : null}
          </>
        ) : null}
      </div>
    </details>
  );
}

export function RecordDetails({ record, d, omit }: { record: ArtifactRow; d: DescriptionInfo | undefined; /** Field names shown elsewhere in a better form. */ omit?: string[] }) {
  const media = record.media.map((m) => [m.field, mediaSummary(m)] as [string, ReactNode]);
  // Two groups: what the record says, and when. Time fields are the description's `datetime` fields.
  const timeLabels = new Set((d?.fields ?? []).filter((f) => f.type === "datetime").map((f) => f.label ?? readableLabel(f.name)));
  const hidden = new Set((omit ?? []).map((n) => d?.fields.find((f) => f.name === n)?.label ?? readableLabel(n)));
  // The logon type of the Windows security log in words; the number stays next to it.
  const worded = (k: string, v: string) => (d?.category === "accounts" && k === readableLabel("logon_type") && logonType(Number(v)) !== v ? `${logonType(Number(v))} (${v})` : v);
  const fields = detailFields(record, d)
    .filter(([k]) => !hidden.has(k))
    .map(([k, v]) => [k, <Hl text={worded(k, v)} />] as [string, ReactNode]);
  const content = fields.filter(([k]) => !timeLabels.has(k));
  const times = [...(d?.primaryTime ? [] : ([[t("Time"), recordTime(record)]] as Array<[string, ReactNode]>)), ...fields.filter(([k]) => timeLabels.has(k))];
  return (
    <div className="viewer-stack">
      {record.deleted ? (
        <div className="wb-deleted-note" role="note">
          <span className="wb-badge wb-badge--deleted">{t("Deleted")}</span> {deletedLabel(record)}
        </div>
      ) : null}
      {content.length ? <KeyValues title={times.length ? t("Content") : undefined} rows={content} /> : null}
      {times.length ? <KeyValues title={content.length ? t("Time") : undefined} rows={times} /> : null}
      {record.error ? <div className="wb-error">{t("Conversion error: {error}", { error: record.error })}</div> : null}
      <Provenance title={t("Media")} rows={media} open />
    </div>
  );
}

type Tab = "preview" | "details" | "copies" | "source" | "raw";

/** Tab of a newly shown record: media start on "Preview", without media "Preview"/"Copies" fall back to
 *  "Details"; any other tab chosen (source, raw data) stays while paging. */
function tabFor(tab: Tab, hasMedia: boolean): Tab {
  if (hasMedia && tab === "details") return "preview";
  if (!hasMedia && (tab === "preview" || tab === "copies")) return "details";
  return tab;
}

export function RecordViewer({ id, row, onPrev, onNext, onCollapse, position }: {
  id: number;
  /** The list row of the record, when at hand: its header shows at once while the detail loads. */
  row?: ArtifactRow;
  onPrev?: () => void;
  onNext?: () => void;
  onCollapse: () => void;
  /** Position in the list it was opened from (1-based) and the size of that list. */
  position?: { index: number; total: number };
}) {
  const { annotationVersion, setAnnotating, meta, tags, toast } = useApp();
  // A record already in the cache (opened before, or prefetched as the neighbour of the selection)
  // shows in the first render: no spinner, no previous record in between.
  const [loaded, setLoaded] = useState<ArtifactDetail | null>(() => cachedDetail(id, annotationVersion) ?? null);
  const [error, setError] = useState<{ id: number; message: string } | null>(null);
  const cached = cachedDetail(id, annotationVersion);
  const record = cached ?? loaded;
  // The tab belongs to the record it was chosen for; for a newly shown record it is derived in the
  // same render (no flash of "Details" before "Preview").
  const [tabState, setTabState] = useState<{ id: number | null; tab: Tab }>({ id: null, tab: "details" });
  const hasMediaNow = (record?.media.length ?? 0) > 0;
  const tab = record && tabState.id !== record.id ? tabFor(tabState.tab, hasMediaNow) : tabState.tab;
  const setTab = (next: Tab) => setTabState({ id: record?.id ?? null, tab: next });
  useEffect(() => {
    if (record && tabState.id !== record.id) setTabState({ id: record.id, tab });
  }, [record?.id]);
  const body = useRef<HTMLDivElement>(null);
  // The medium whose copies the "Copies" tab shows (default: the first), and the medium to bring
  // into view on the "Preview" tab (an attachment clicked in the mail block); both per record.
  const [copiesOf, setCopiesOf] = useState<{ id: number; sha256: string } | null>(null);
  const [focusMedia, setFocusMedia] = useState<{ id: number; sha256: string } | null>(null);
  useEffect(() => {
    if (!focusMedia || tab !== "preview" || focusMedia.id !== record?.id) return;
    const card = body.current?.querySelector<HTMLElement>(`[data-media="${focusMedia.sha256}"]`);
    if (!card) return;
    card.scrollIntoView({ block: "start", behavior: "smooth" });
    card.classList.add("wb-media-card--focus");
    window.setTimeout(() => card.classList.remove("wb-media-card--focus"), 1600);
    setFocusMedia(null);
  }, [focusMedia, tab, record?.id]);
  // The applied search (empty while it has nothing searchable).
  const search = useSearch();
  const hits = useHitNavigation(body, [record?.id, tab, search]);

  useEffect(() => {
    let alive = true;
    const { promise, release } = loadDetail(id, annotationVersion);
    promise
      .then((r) => {
        if (!alive) return;
        setLoaded(r);
        setError(null);
      })
      .catch((e: Error) => {
        if (!alive || isAbort(e)) return;
        // Do not stay silently empty: otherwise a failed fetch looks like "nothing selected".
        setError({ id, message: e.message });
      });
    return () => {
      alive = false;
      release();
    };
  }, [id, annotationVersion]);

  const hasMedia = (record?.media.length ?? 0) > 0;
  // AI enrichment (ADR 0071): transcript of an audio medium.
  const enrichStatus = useEnrichStatus(api.mode === "server");
  const audio = useMemo(() => (record?.media ?? []).filter((m) => isAudio(m.mime, m.path)).map((m) => m.sha256), [record]);
  const enrichment = useEnrichment(audio, [], !!enrichStatus?.counts.present && audio.length > 0);

  // Enter / Shift+Enter: next or previous search hit (as in the keyboard shortcut overview);
  // not in input fields, on buttons and in menus/dialogs, where Enter already triggers something.
  useEffect(() => {
    if (!search || !hits.count) return;
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Enter" || e.ctrlKey || e.metaKey || e.altKey || e.defaultPrevented) return;
      const el = e.target instanceof Element ? e.target : null;
      if (el?.closest("input, textarea, select, button, a, summary, [contenteditable], [role='dialog'], [role='menu']")) return;
      e.preventDefault();
      hits.step(e.shiftKey ? -1 : 1);
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  });

  const failed = error !== null && error.id === id ? (
    <div className="wb-error" role="alert">
      {t("Could not load record: {error}", { error: error.message })}
    </div>
  ) : null;
  // Not loaded yet (or another record still shown): with the list row at hand, its header shows at
  // once and the body waits; without it the previous record stays until the new one is there.
  if (!record || (record.id !== id && (row?.id === id || failed))) {
    const head = row?.id === id ? detailHead(row, meta.descriptions.find((x) => x.id === row.descriptionId), meta) : null;
    return (
      <div className="viewer-frame">
        {head && row ? (
          <ViewerHeader
            kicker={head.kicker}
            group={meta.descriptions.find((x) => x.id === row.descriptionId)?.group}
            title={head.title}
            subtitle={[...(row.ts !== null ? [recordTime(row, meta.descriptions.find((x) => x.id === row.descriptionId)?.primaryTime)] : []), ...head.facts.filter((f) => f.tone !== "alert").map((f) => f.text)].join(" · ")}
            position={position && position.total > 0 ? `${formatCount(position.index)} / ${formatCount(position.total)}` : undefined}
            onPrev={onPrev}
            onNext={onNext}
            onCollapse={onCollapse}
          />
        ) : null}
        {failed ?? <Busy variant="block" />}
      </div>
    );
  }
  const d = meta.descriptions.find((x) => x.id === record.descriptionId);
  const target = recordTarget(record);
  const tabs: Array<[Tab, string]> = [
    ...((hasMedia ? [["preview", t("Preview")]] : []) as Array<[Tab, string]>),
    ["details", t("Details")],
    ...((hasMedia ? [["copies", t("Copies")]] : []) as Array<[Tab, string]>),
    ["source", t("Source")],
    ["raw", t("Raw data")]
  ];
  const first = record.media[0];
  const firstDl = first ? mediaDownload(first, api) : null;
  // Media with distinct content, to choose whose copies are shown.
  const copyChoices = record.media.filter((m, i) => record.media.findIndex((x) => x.sha256 === m.sha256) === i);
  const copiesSha = copiesOf?.id === record.id && copyChoices.some((m) => m.sha256 === copiesOf.sha256) ? copiesOf.sha256 : (first?.sha256 ?? "");
  const head = detailHead(record, d, meta);
  const mail = mailOf(record, d);
  const web = urlOf(record, d);
  const post = postOf(record, d);
  const reading = textOf(record, d);
  const eventData = eventDataOf(record, d);

  const anchorOf = (el: HTMLElement) => el.getBoundingClientRect();
  const actions = (
    <>
      {/* Tags, comment and link as one group of named buttons (the tag popover leads to the comments, ADR 0046). */}
      <div className="st-seg viewer-frame__record-actions" role="group" aria-label={t("Record actions")}>
        <button type="button" className={record.tags.length ? "is-on" : undefined} title={record.tags.length ? t("Edit tags and comments") : t("Add tag or comment")} onClick={(e) => setAnnotating({ kind: "tag", targets: [target], anchor: anchorOf(e.currentTarget), currentTags: record.tags })}>
          {t("Tags")}
          {record.tags.length ? <span className="viewer-frame__count">{record.tags.length}</span> : null}
        </button>
        <button type="button" className={record.comments ? "is-on" : undefined} title={record.comments ? t("Show comments") : t("Add comment")} onClick={(e) => setAnnotating({ kind: "comment", targets: [target], anchor: anchorOf(e.currentTarget), currentTags: [] })}>
          {t("Comment")}
          {record.comments ? <span className="viewer-frame__count">{record.comments}</span> : null}
        </button>
        <button
          type="button"
          title={t("Copy a link that opens this record in this case")}
          onClick={() => {
            navigator.clipboard
              ?.writeText(recordLink(record.recordKey))
              .then(() => toast(t("Link copied")))
              .catch(() => toast(t("Could not copy")));
          }}
        >
          {t("Link")}
        </button>
      </div>
      {first && firstDl ? (
        <a className="viewer-frame__action-button" href={firstDl.href} download={firstDl.name} title={t("Download original")} aria-label={t("Download original")}>
          <DownloadSmall />
        </a>
      ) : null}
    </>
  );
  // Kicker line: the tags of the record by name, and "deleted".
  const tagNames = record.tags.flatMap((tid) => tags.find((x) => x.id === tid) ?? []);
  const marks =
    tagNames.length || record.deleted ? (
      <>
        {tagNames.map((tag) => (
          <span key={tag.id} className="row-tag" style={{ ["--tag" as string]: tag.color }}>
            {tagLabel(tag.name)}
          </span>
        ))}
        {record.deleted ? <span className="st-pill st-pill--del">{deletedLabel(record)}</span> : null}
      </>
    ) : undefined;
  // Meta line under the title: the time, then the main facts of the record.
  const metaLine = [...(record.ts !== null ? [recordTime(record, d?.primaryTime)] : []), ...head.facts.filter((f) => f.tone !== "alert").map((f) => f.text)].join(" · ");
  const data = record.data && typeof record.data === "object" ? record.data : {};
  const hash = recordHash(data);
  const macb = macbOf(data);
  // Fields drawn in their own block are left out of the general list.
  const omit = new Set<string>([...(eventData ? ["data"] : []), ...(hash ? [hash.field] : []), ...macb.map((m) => m.field)]);
  const visitField = typeof data.visit_count === "number" ? "visit_count" : typeof data.visits === "number" ? "visits" : null;
  const visits = visitField ? (data[visitField] as number) : null;
  // Fields a block above the list shows in readable form: left out of the readable list, kept under "As stored".
  const shownAbove = new Set<string>([
    ...(mail?.fields ?? []),
    ...(callOf(record, d)?.fields ?? []),
    ...contactShownFields(record, d),
    ...(web ? ["url", ...(visitField ? [visitField] : [])] : []),
    ...(reading?.fields ?? []),
    ...(post?.fields ?? [])
  ]);
  // Row of a database the record was read from (`rowid:<n>`); the table as far as the description names one.
  const rowid = /^rowid:(\d+)$/.exec(record.sourceRef)?.[1] ?? null;
  // The table: the server names it with the raw source row; otherwise the first table the description reads from.
  const rawTable = record.raw && typeof (record.raw as { table?: unknown }).table === "string" ? ((record.raw as { table?: unknown }).table as string) : null;
  const sourceTable = rawTable ?? /^\s*table:\s*["']?([A-Za-z_][\w]*)/m.exec(record.description?.excerpt ?? "")?.[1] ?? /\bFROM\s+["'`\[]?([A-Za-z_][\w]*)/.exec(record.description?.excerpt ?? "")?.[1] ?? null;
  const sourceDb = api.mode === "server" && record.sourceFile && (d?.sourceKind === "sqlite" || looksLikeSqliteFile(record.sourceFile.path.split("/").pop())) ? record.sourceFile : null;

  return (
    <div className="viewer-frame">
      {/* Kind, what the record is about, time. The path stands under "Provenance" (and in the tooltip). */}
      <ViewerHeader
        kicker={head.kicker}
        group={d?.group}
        marks={marks}
        title={head.title}
        subtitle={metaLine}
        position={position && position.total > 0 ? `${formatCount(position.index)} / ${formatCount(position.total)}` : undefined}
        onPrev={onPrev}
        onNext={onNext}
        actions={actions}
        onCollapse={onCollapse}
      />
      {record.lists?.length ? (
        <div className="wb-list-hit-strip" aria-label={t("List hits")}>
          <ListHitChips ids={record.lists} />
        </div>
      ) : null}
      <div className="viewer-tab-bar" role="tablist" aria-label={t("Viewer tabs")}>
        {tabs.map(([key, label]) => (
          <button key={key} type="button" role="tab" aria-selected={tab === key} className={tab === key ? "viewer-tab viewer-tab--active" : "viewer-tab"} onClick={() => setTab(key)}>
            {label}
          </button>
        ))}
      </div>
      {search ? (
        <div className="wb-hit-strip">
          <HitNavigator nav={hits} />
        </div>
      ) : null}
      <div className="viewer-frame__body" role="tabpanel" ref={body}>
        {tab === "preview" && hasMedia ? (
          <div className="preview-stack">
            {record.media.map((m) => (
              <div key={`${m.field}-${m.sha256}`} className="viewer-card wb-media-card" data-media={m.sha256}>
                <MediaStage m={m} />
                <MediaFacts
                  field={m.field}
                  label={d?.fields.find((f) => f.name === m.field)?.label ?? readableLabel(m.field)}
                  mime={m.mime}
                  size={formatBytesExact(m.size)}
                  path={m.path}
                  sha256={m.sha256}
                  md5={m.md5}
                  match={mediaMatch(m)}
                  onCopies={(sha256) => {
                    setCopiesOf({ id: record.id, sha256 });
                    setTab("copies");
                  }}
                  download={<MediaDownload m={m} />}
                />
                {enrichment?.transcripts[m.sha256] ? (
                  <TranscriptBlock
                    tr={enrichment.transcripts[m.sha256]!}
                    // A time mark of the transcript moves the player of this medium there.
                    onSeek={(seconds) => {
                      const el = body.current?.querySelector<HTMLAudioElement>(`[data-media="${m.sha256}"] audio`);
                      if (!el) return;
                      el.currentTime = seconds;
                      void el.play().catch(() => undefined);
                    }}
                  />
                ) : null}
              </div>
            ))}
          </div>
        ) : tab === "copies" && first ? (
          <>
            {copyChoices.length > 1 ? (
              <div className="st-seg st-seg--small wb-copies__pick" role="group" aria-label={t("Medium")}>
                {copyChoices.map((m) => (
                  <button key={m.sha256} type="button" aria-pressed={m.sha256 === copiesSha} title={`SHA-256 ${m.sha256}`} onClick={() => setCopiesOf({ id: record.id, sha256: m.sha256 })}>
                    {mediaFileName(m) ?? shortHash(m.sha256)}
                  </button>
                ))}
              </div>
            ) : null}
            <CopiesPanel sha256={copiesSha} />
          </>
        ) : tab === "source" ? (
          <>
            <SourceTab detail={record} />
            {sourceDb ? <SourceDatabase path={sourceDb.path} size={sourceDb.size} rowid={rowid} table={sourceTable} /> : null}
          </>
        ) : tab === "raw" ? (
          <pre className="json-preview">
            <Hl text={JSON.stringify(record.data, null, 2)} />
          </pre>
        ) : (
          <div className="st-details">
            <ListHitDetails hits={record.listHits} />
            {head.facts.some((f) => f.tone === "alert") ? (
              <div className="detail-facts">
                {head.facts
                  .filter((f) => f.tone === "alert")
                  .map((f, i) => (
                    <span key={i} className="detail-fact detail-fact--alert">
                      {f.text}
                    </span>
                  ))}
              </div>
            ) : null}
            <CallBlock record={record} d={d} />
            <ContactBlock record={record} d={d} />
            {mail ? (
              <MailBlock
                mail={mail}
                record={record}
                onOpenMedia={
                  hasMedia
                    ? (sha256) => {
                        setFocusMedia({ id: record.id, sha256 });
                        setTab("preview");
                      }
                    : undefined
                }
              />
            ) : null}
            {web ? <WebBlock url={web.url} host={web.host} term={web.search?.term} visits={visits} /> : null}
            {reading ? (
              <div className="detail-post">
                <p>
                  <Hl text={reading.text} />
                </p>
                {reading.hint ? <div className="detail-facts"><span className="detail-fact detail-fact--alert">{reading.hint}</span></div> : null}
              </div>
            ) : null}
            {post ? (
              <div className="detail-post">
                {post.name || post.handle ? (
                  <div className="detail-post__author">
                    <strong>{post.name || post.handle}</strong>
                    {post.name && post.handle ? <span>@{post.handle}</span> : null}
                  </div>
                ) : null}
                <p>
                  <Hl text={post.text} />
                </p>
                {post.counts.length ? (
                  <div className="detail-post__counts">
                    {post.counts.map(([k, n]) => (
                      <span key={k}>
                        <strong>{formatCount(n)}</strong> {k}
                      </span>
                    ))}
                  </div>
                ) : null}
              </div>
            ) : null}
            <FieldSections record={record} d={d} omit={omit} shownAbove={shownAbove} word={(name, shown, raw) => (d?.category === "accounts" && name === "logon_type" && logonType(Number(raw)) !== shown ? `${logonType(Number(raw))} (${shown})` : shown)} />
            {hash ? (
              <HashBlock
                hash={hash.value}
                note={record.duplicateCount ? tn(record.duplicateCount, "{n} further record with the same content in this case.", "{n} further records with the same content in this case.") : undefined}
              />
            ) : null}
            <MacbBlock data={data} local={d?.sourceKind === "file" ? record.sourceFile?.localTimes : undefined} />
            {record.error ? <div className="wb-error">{t("Conversion error: {error}", { error: record.error })}</div> : null}
            <ExtractionNotes record={record} />
            {eventData ? (
              <Sec title={t("Data of the event")}>
                <KeyValues rows={eventData.map(([k, v]) => [k, <Hl text={v} />] as [string, ReactNode])} />
              </Sec>
            ) : null}
            <ProvenanceBrief record={record} d={d} status={<SeedBadge d={d} />} onFull={() => setTab("source")} />
          </div>
        )}
      </div>
    </div>
  );
}

/** The database a record was read from, opened on request: tables, rows and CREATE statements, the source row marked. */
function SourceDatabase({ path, size, rowid, table }: { path: string; size: number | null; rowid: string | null; table: string | null }) {
  const [open, setOpen] = useState(false);
  useEffect(() => setOpen(false), [path]);
  return (
    <section className="st-source-db" aria-label={t("Source database")}>
      <div className="st-sec__head">
        <h4 className="st-k">{t("Source database")}</h4>
        {open ? null : (
          <button type="button" className="st-btn" onClick={() => setOpen(true)}>
            {t("Open database")}
          </button>
        )}
      </div>
      {open ? (
        <SqlitePane contentUrl={api.fileContentUrl(path)} fileSize={size} mark={rowid ? { table, rowid } : null} />
      ) : (
        <p className="st-hint">{rowid ? (table ? t("Opens table {table} at row {n}; the row is marked.", { table, n: rowid }) : t("Tables, rows and CREATE statements of the source file. The record comes from rowid {n}.", { n: rowid })) : t("Tables, rows and CREATE statements of the source file.")}</p>
      )}
    </section>
  );
}
