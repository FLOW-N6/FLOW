// Sections of the detail area of a record ("Details" tab): the path in segments, the hash in
// groups, the four file times as a grid, a short provenance, and what a call, a contact, an
// e-mail or a web address is about. Every block shows only what the record or the case says;
// a block without data is not drawn.

import { useEffect, useState, type ReactNode } from "react";
import { api, type ArtifactDetail, type ArtifactRow, type DescriptionInfo, type SourceFile } from "../adapter";
import { formatTime, formatTimeMs, formatWallClock, getZone, recordTime, zoneName } from "../format";
import { openLinkedRecord } from "../recordLink";
import { t, tn } from "../i18n";
import { ALL_NAV, displaySummary, fieldValue } from "../model";
import type { Direction } from "../calls";
import { CONTACT_IDS_SHOWN, callLabel, callOf, contactIdentifiers } from "../present";
import { formatDuration, readableLabel, readableStructured, readableValue } from "../readable";
import { scopeLabel, useApp } from "../state";
import { sourceUnknown } from "../versions";
import { LoadError } from "./Busy";
import { useActiveFilters } from "./FilterPanel";
import { Hl } from "./Highlight";

/** One section: label line (with an optional note or tool on the right), then the content. */
export function Sec({ title, note, children, className }: { title?: string; note?: ReactNode; children: ReactNode; className?: string }) {
  return (
    <section className={className ? `st-sec ${className}` : "st-sec"}>
      {title || note ? (
        <div className="st-sec__head">
          {title ? <h4 className="st-k">{title}</h4> : <span />}
          {note ? <span className="st-sec__note">{note}</span> : null}
        </div>
      ) : null}
      {children}
    </section>
  );
}

function useCopy() {
  const { toast } = useApp();
  return (text: string) => {
    navigator.clipboard
      ?.writeText(text)
      .then(() => toast(t("Copied")))
      .catch(() => toast(t("Could not copy")));
  };
}

function CopyIcon() {
  return (
    <svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <rect x="5.5" y="5.5" width="8" height="8" rx="1.5" />
      <path d="M10.5 5.5v-2a1 1 0 0 0-1-1h-6a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2" />
    </svg>
  );
}

export type Row = { label: ReactNode; value: ReactNode; /** Plain text the copy button takes; no button without it. */ copy?: string; title?: string };

/** Name and value side by side; the copy button of a row appears on hover or keyboard focus. */
export function Rows({ rows }: { rows: Row[] }) {
  const copy = useCopy();
  return (
    <dl className="st-kv st-rows">
      {rows.map((r, i) => (
        <div key={i} className="st-rows__row">
          <dt title={r.title}>{r.label}</dt>
          <dd>
            <span className="st-rows__value">{r.value}</span>
            {r.copy ? (
              <button type="button" className="st-rows__copy" aria-label={t("Copy")} title={t("Copy")} onClick={() => copy(r.copy!)}>
                <CopyIcon />
              </button>
            ) : null}
          </dd>
        </div>
      ))}
    </dl>
  );
}

/** Path in segments: the folders dimmed, the file name strong. The text stays the path as stored. */
export function PathValue({ path }: { path: string }) {
  const parts = path.split("/");
  const name = parts.pop() ?? "";
  return (
    <span className="st-path" title={path}>
      {parts.length ? <span className="st-path__dir">{parts.map((p) => `${p} / `).join("")}</span> : null}
      <span className="st-path__name">
        <Hl text={name} />
      </span>
    </span>
  );
}

/** Opens the folder of a file in the file-system view. */
export function FilesLink({ path }: { path: string }) {
  const { setFilesDir, setView } = useApp();
  return (
    <button
      type="button"
      className="st-link"
      onClick={() => {
        setFilesDir(path.split("/").slice(0, -1).join("/"));
        setView("files");
      }}
    >
      {t("Show in file system")} →
    </button>
  );
}

const HASH = /^[0-9a-f]{64}$/i;
/** SHA-256 the record itself names (a file record), or null. */
export function recordHash(data: Record<string, unknown>): { field: string; value: string } | null {
  for (const field of ["sha256", "sha256_hash", "hash_sha256", "content_sha256"]) {
    const v = data[field];
    if (typeof v === "string" && HASH.test(v)) return { field, value: v.toLowerCase() };
  }
  return null;
}

/** Hash in groups of eight (easier to compare by eye), with copy; the copied text is the hash in one piece. */
export function HashBlock({ title = "SHA-256", hash, note }: { title?: string; hash: string; note?: ReactNode }) {
  const copy = useCopy();
  const groups = hash.match(/.{1,8}/g) ?? [hash];
  return (
    <Sec
      title={title}
      note={
        <button type="button" className="st-btn st-btn--small" onClick={() => copy(hash)}>
          {t("Copy")}
        </button>
      }
    >
      <div className="st-box st-hash st-mono" title={hash}>
        {groups.map((g, i) => (
          <span key={i}>{g}</span>
        ))}
      </div>
      {note ? <div className="st-hint">{note}</div> : null}
    </Sec>
  );
}

const MACB: Array<{ letter: string; fields: string[]; label: () => string }> = [
  { letter: "M", fields: ["mtime", "modified_time"], label: () => t("Modified") },
  { letter: "A", fields: ["atime", "accessed_time"], label: () => t("Accessed") },
  { letter: "C", fields: ["ctime", "changed_time"], label: () => t("Metadata") },
  { letter: "B", fields: ["btime", "crtime", "birth_time"], label: () => t("Created") }
];
/** The file times of a record (modified, accessed, metadata changed, created): field name and value as stored. */
export function macbOf(data: Record<string, unknown>): Array<{ letter: string; field: string; label: string; raw: unknown }> {
  const out: Array<{ letter: string; field: string; label: string; raw: unknown }> = [];
  for (const m of MACB) {
    const field = m.fields.find((f) => data[f] !== undefined && data[f] !== null && data[f] !== "");
    if (field) out.push({ letter: m.letter, field, label: m.label(), raw: data[field] });
  }
  return out.length >= 2 ? out : [];
}

/** `localTimes` names (`mtime`, …) of a MACB letter. */
const MACB_FS: Record<string, string> = { M: "mtime", A: "atime", C: "ctime", B: "btime" };

/** Marks a file-system time that is local wall-clock time without a zone (FAT, exFAT, classic HFS;
 *  ADR 0088): FLOW keeps it as if it were UTC, so the shown hour may be off by the unknown offset. */
export function LocalTimeMark({ field }: { /** A time field of the record (`tz: local`), not a file-system time. */ field?: boolean }) {
  return (
    <span
      className="wb-badge"
      title={
        field
          ? t("The source writes the local time of the device without a time zone; it is kept as if it were UTC, the true offset is unknown.")
          : t("The file system stores the local time of the writing computer without a time zone; it is kept as if it were UTC, the true offset is unknown.")
      }
    >
      {t("local time, zone unknown")}
    </span>
  );
}

/** A file-system time in seconds (`ms`: the same in milliseconds where the file system keeps
 *  sub-second precision, schema 12); a local time without zone is shown as its wall-clock time
 *  (not converted to the display zone) and marked. */
export function FsTime({ v, ms, local }: { v: number | null | undefined; ms?: number | null; local?: boolean }) {
  if (v === null || v === undefined) return <>–</>;
  if (!local) return <>{ms != null ? formatTimeMs(ms) : formatTime(v * 1000)}</>;
  return (
    <span>
      <span className="st-mono">{wallClock(v)}</span> <LocalTimeMark />
    </span>
  );
}

/** An NTFS `$FILE_NAME` time (ms) next to its `$STANDARD_INFORMATION` time (`si`, ms or seconds
 *  × 1000): a difference is marked, it hints at changed time stamps (timestomping). */
export function FnTime({ v, si }: { v: number | null | undefined; si: number | null | undefined }) {
  if (v === null || v === undefined) return <>–</>;
  const differs = si !== null && si !== undefined && Math.abs(v - si) >= 1000;
  return (
    <span>
      {formatTimeMs(v)}
      {differs ? (
        <>
          {" "}
          <span className="wb-badge" title={t("Differs from the $STANDARD_INFORMATION time. The $FILE_NAME times are rarely changed by tools; a difference can mean that the time stamps were altered (timestomping).")}>
            {t("differs")}
          </span>
        </>
      ) : null}
    </span>
  );
}

/** Rows of the NTFS `$FILE_NAME` times of a source file; empty for other file systems. */
export function fnTimeRows(sf: SourceFile | undefined): Array<[string, ReactNode]> {
  if (!sf || [sf.fnMtime, sf.fnCtime, sf.fnAtime, sf.fnBtime].every((x) => x == null)) return [];
  const si = (ms: number | undefined, s: number | null) => ms ?? (s === null ? null : s * 1000);
  return [
    ["$FN mtime", <FnTime v={sf.fnMtime} si={si(sf.mtimeMs, sf.mtime)} />],
    ["$FN ctime", <FnTime v={sf.fnCtime} si={si(sf.ctimeMs, sf.ctime)} />],
    ["$FN atime", <FnTime v={sf.fnAtime} si={si(sf.atimeMs, sf.atime)} />],
    ["$FN btime", <FnTime v={sf.fnBtime} si={si(sf.btimeMs, sf.btime)} />]
  ];
}

/** Note for a record whose source file is unknown (its entry was lost through damage, ADR 0065), or null. */
export function sourceUnknownText(path: string | null | undefined, sha256: string | null | undefined): string | null {
  return path && sourceUnknown(path, sha256) ? t("Source file unknown: its entry was lost through damage to the case file") : null;
}

/** Why the hashes of a source file do not cover the whole file (schema 12), or null. */
export function hashNoteText(sf: SourceFile | undefined): string | null {
  // An unknown source file has its own note; whether it was hashed is not known.
  if (!sf?.hashNote || sourceUnknown(sf.path, sf.sha256)) return null;
  if (sf.hashNote.startsWith("not hashed: ")) return t("Not hashed: {reason}", { reason: sf.hashNote.slice(12) });
  if (sf.hashNote.startsWith("partial: ")) return t("The hashes cover only the first {n} bytes: {reason}", { n: String(sf.hashedBytes ?? 0), reason: sf.hashNote.slice(9) });
  return sf.hashNote;
}

/** Wall-clock text of a local time without zone (seconds, kept as if UTC): not converted to the
 *  display zone, since the true offset is unknown. */
export function wallClock(v: number): string {
  return formatWallClock(v * 1000);
}

/** How the record's file was read, when that is worth a note (ADR 0088): the reading ended early
 *  (records may be missing), limits of the reading, content only in the SQLite WAL. */
export function ExtractionNotes({ record }: { record: ArtifactDetail }) {
  const ex = record.extraction;
  const rows: Row[] = [];
  if (ex?.error) rows.push({ label: t("Incomplete file"), value: <span className="wb-error">{ex.error}</span>, copy: ex.error, title: t("Reading this file ended early; the records read up to then are in the case, later ones may be missing.") });
  for (const n of ex?.notes ?? []) rows.push({ label: t("Reading limit"), value: n, copy: n });
  if (record.origin === "wal") rows.push({ label: t("Origin of the content"), value: t("Only in the WAL, not in the main database file"), title: t("Committed in the SQLite WAL next to the database, not yet written to the main file.") });
  if (!rows.length) return null;
  return (
    <Sec title={t("Reading of the source file")}>
      <Rows rows={rows} />
    </Sec>
  );
}

/** The four file times as a 2×2 grid; a time that differs from the others is set off. `local`:
 *  file-system times in local time without zone (`sourceFile.localTimes`, only for file records). */
export function MacbBlock({ data, local }: { data: Record<string, unknown>; local?: string[] }) {
  const times = macbOf(data);
  if (!times.length) return null;
  const shown = times.map((x) => {
    const isLocal = !!local?.includes(MACB_FS[x.letter] ?? "");
    const ms = typeof x.raw === "string" ? Date.parse(x.raw) : NaN;
    // A local time without zone is shown as stored (ADR 0088), never converted to the display zone.
    const wall = isLocal && Number.isFinite(ms) ? wallClock(ms / 1000) : null;
    // FAT keeps only the date of the last access: a local access time at exactly midnight is a
    // date, not a time of day.
    const dateOnly = wall !== null && x.letter === "A" && wall.endsWith(" 00:00:00");
    const text = dateOnly ? wall.slice(0, 10) : wall ?? fieldValue("datetime", x.raw);
    // Compared at the precision the value has: a date only by its day.
    const key = dateOnly ? null : text;
    return { ...x, isLocal, dateOnly, text, key, day: wall?.slice(0, 10) ?? null };
  });
  // The UTC note applies only when every shown time is a UTC value.
  const utc = getZone() === "UTC" && shown.every((x) => !x.isLocal);
  const counts = new Map<string, number>();
  for (const x of shown) if (x.key !== null) counts.set(x.key, (counts.get(x.key) ?? 0) + 1);
  const most = [...counts.entries()].sort((a, b) => b[1] - a[1])[0] ?? ["", 0];
  // "Differs" needs a majority to differ from: with two times that are not equal, neither is the odd one.
  const majority = most[1] > 1;
  const same = counts.size <= 1;
  // A date-only value differs only if its day is not the day of the majority time.
  const differsOf = (x: (typeof shown)[number]) => (x.key === null ? majority && x.day !== most[0].slice(0, 10) : majority && !same && x.key !== most[0]);
  return (
    <Sec title={t("Timestamps (MACB)")} note={shown.every((x) => !x.isLocal) ? zoneName() : undefined}>
      <div className="st-macb">
        {shown.map((x) => {
          const differs = differsOf(x);
          return (
            <div key={x.letter} className={differs ? "st-macb__cell st-macb__cell--differs" : "st-macb__cell"} title={x.field}>
              <span className="st-macb__label">
                {x.letter} · {x.label}
              </span>
              <span className="st-mono">{utc ? x.text.replace(/ UTC$/, "") : x.text}</span>
              {x.dateOnly ? (
                <span className="wb-badge" title={t("The file system stores only the date of this time (FAT access date); 00:00:00 is not a time of day.")}>
                  {t("date only")}
                </span>
              ) : null}
              {x.isLocal ? <LocalTimeMark /> : null}
            </div>
          );
        })}
      </div>
      <div className="st-hint">
        {same && shown.every((x) => x.key !== null)
          ? tn(shown.length, "{n} timestamp.", "All {n} timestamps are identical.")
          : shown.some(differsOf)
            ? t("Timestamps that differ from the others are set off.")
            : same
              ? t("No timestamp differs from the others.")
              : t("The timestamps differ from each other.")}
      </div>
    </Sec>
  );
}

/** Short provenance directly under the details: which description, where in the source, which exhibit. */
export function ProvenanceBrief({ record, d, status, onFull }: { record: ArtifactDetail; d: DescriptionInfo | undefined; status?: ReactNode; /** Opens the full provenance (the "Source" tab). */ onFull?: () => void }) {
  const { meta } = useApp();
  const source = (meta.sources ?? []).find((s) => record.path === s.prefix || record.path.startsWith(`${s.prefix}/`));
  const file = record.path.split("/").pop() ?? "";
  const unknown = sourceUnknownText(record.path, record.sourceSha256);
  return (
    <Sec title={t("Provenance")} note={status} className="st-sec--provenance">
      <Rows
        rows={[
          { label: t("Description"), value: <code className="st-mono">{d?.id ?? record.descriptionId}</code>, copy: d?.id ?? record.descriptionId },
          ...(file ? [{ label: t("Source file"), value: unknown ? <span className="wb-error" title={record.path}>{unknown}</span> : <span title={record.path}>{file}</span>, copy: record.path }] : []),
          { label: t("Location"), value: <code className="st-mono">{record.sourceRef || "–"}</code>, copy: record.sourceRef || undefined, title: t("Place of the record inside the source file (row, key, offset)") },
          { label: meta.fall ? t("Exhibit") : t("Source"), value: source ? source.name : scopeLabel(meta) }
        ]}
      />
      {d?.seed && !d.local ? <div className="st-hint">{t("Seed – not verified against real data")}</div> : null}
      {onFull ? (
        <button type="button" className="st-link" onClick={onFull}>
          {t("Full provenance")} →
        </button>
      ) : null}
    </Sec>
  );
}

// ------------------------------------------------------------------ fields of the record

type Field = { name: string; label: string; type: string | undefined; key: boolean; raw: unknown; shown: string };

/** All fields with a value: declaration order, then the keys the description does not name. */
function fieldsOf(record: ArtifactRow, d: DescriptionInfo | undefined): Field[] {
  const out: Field[] = [];
  const seen = new Set<string>();
  const data = record.data && typeof record.data === "object" ? record.data : {};
  for (const f of d?.fields ?? []) {
    seen.add(f.name);
    const raw = data[f.name];
    const v = fieldValue(f.type, raw);
    if (v !== "–") out.push({ name: f.name, label: f.label ?? readableLabel(f.name), type: f.type, key: f.key, raw, shown: readableValue(f.name, raw) ?? (f.type === "blob" ? null : readableStructured(f.name, raw)) ?? v });
  }
  for (const [k, raw] of Object.entries(data)) {
    if (seen.has(k) || raw === null || raw === undefined || raw === "") continue;
    out.push({ name: k, label: readableLabel(k), type: undefined, key: false, raw, shown: readableValue(k, raw) ?? readableStructured(k, raw) ?? fieldValue(undefined, raw) });
  }
  return out;
}

const stored = (raw: unknown) => (typeof raw === "string" ? raw : JSON.stringify(raw));

/**
 * What the record says ("Content") and when ("Time"). Readable: labels and values as words
 * (durations, sizes, yes/no); as stored: the field names and values of the case file, with the raw
 * value of each time field. The file path is drawn in segments; hash and file times have their own
 * blocks and are left out here (`omit`).
 */
export function FieldSections({ record, d, omit, shownAbove, word }: {
  record: ArtifactDetail;
  d: DescriptionInfo | undefined;
  omit: Set<string>;
  /** Fields a block above already shows in readable form: left out of the readable list, kept under "As stored". */
  shownAbove?: Set<string>;
  word?: (name: string, shown: string, raw: unknown) => string;
}) {
  const [raw, setRaw] = useState(false);
  const known = fieldsOf(record, d).filter((f) => !omit.has(f.name));
  const all = raw || !shownAbove ? known : known.filter((f) => !shownAbove.has(f.name));
  const hidden = known.length - all.length;
  const isTime = (f: Field) => f.type === "datetime";
  /** Wall-clock text of a time field kept as local time without zone (`localTimes`), else null:
   *  shown as stored, never converted to the display zone. */
  const localWall = (f: Field): string | null => {
    if (!isTime(f) || !record.localTimes?.includes(f.name) || typeof f.raw !== "string") return null;
    const ms = Date.parse(f.raw);
    return Number.isFinite(ms) ? formatWallClock(ms) : null;
  };
  const path = typeof record.data.path === "string" && record.data.path.includes("/") ? record.data.path : null;
  const row = (f: Field): Row => {
    const keyMark = f.key ? (
      <span className="st-rows__key" title={t("Key field: identifies the record in its source")}>
        {t("key")}
      </span>
    ) : null;
    if (raw) {
      const rawTime = record.timeRaw?.[f.name] ?? record.rawValues?.[f.name];
      return {
        label: (
          <>
            <code className="st-mono">{f.name}</code>
            {keyMark}
          </>
        ),
        value: (
          <code className="st-mono">
            <Hl text={stored(f.raw)} />
            {rawTime !== undefined ? <span className="st-mut" title={t("Raw value")}> ← {typeof rawTime === "object" ? JSON.stringify(rawTime) : String(rawTime)}</span> : null}
          </code>
        ),
        copy: stored(f.raw)
      };
    }
    const shown = word ? word(f.name, f.shown, f.raw) : f.shown;
    // The record's time fell back to this field (its primary time field is empty; schema 12).
    const tsMark =
      record.tsField === f.name ? (
        <span className="wb-badge" title={t("The record's primary time field is empty; this field is used as its time (sorting, timeline, time filters).")}>
          {t("record time")}
        </span>
      ) : null;
    const wall = localWall(f);
    return {
      label: (
        <>
          {f.label}
          {keyMark}
          {tsMark ? <> {tsMark}</> : null}
        </>
      ),
      title: f.name,
      value:
        wall !== null ? (
          <span>
            <span className="st-mono">{wall}</span> <LocalTimeMark field={d?.sourceKind !== "file"} />
          </span>
        ) : f.name === "path" && path ? (
          <PathValue path={path} />
        ) : (
          <Hl text={shown} />
        ),
      copy: wall ?? (f.name === "path" && path ? path : shown)
    };
  };
  const content = all.filter((f) => !isTime(f));
  const times = all.filter(isTime);
  const utc = getZone() === "UTC";
  const toggle = (
    <span className="st-seg st-seg--small" role="group" aria-label={t("Field display")}>
      <button type="button" aria-pressed={!raw} onClick={() => setRaw(false)}>
        {t("Readable")}
      </button>
      <button type="button" aria-pressed={raw} title={t("Field names and values as they are stored in the case file")} onClick={() => setRaw(true)}>
        {t("As stored")}
      </button>
    </span>
  );
  return (
    <>
      {content.length || hidden ? (
        <Sec title={t("Content")} note={toggle}>
          {content.length ? <Rows rows={content.map(row)} /> : <div className="st-hint">{t("All content fields are shown above.")}</div>}
          {path ? <FilesLink path={path} /> : null}
        </Sec>
      ) : null}
      {times.length || (!d?.primaryTime && record.ts !== null) ? (
        <Sec title={t("Time")} note={content.length || hidden ? zoneName() : toggle}>
          <Rows
            rows={[
              ...(d?.primaryTime || record.ts === null ? [] : [{ label: t("Time"), value: recordTime(record), copy: recordTime(record) }]),
              ...times.map((f) => {
                const r = row(f);
                return raw || !utc || localWall(f) !== null ? r : { ...r, value: <span className="st-mono">{f.shown.replace(/ UTC$/, "")}</span> };
              })
            ]}
          />
        </Sec>
      ) : null}
    </>
  );
}

// ------------------------------------------------------------------ what the case says about a value

/** Number of records in the case whose text contains the value (full-text search); null while loading, "failed" when the search fails. */
function useHits(value: string): number | "failed" | null {
  const [n, setN] = useState<number | "failed" | null>(null);
  useEffect(() => {
    setN(null);
    if (!value.trim()) return;
    const ac = new AbortController();
    api
      .artifacts({ q: `"${value.replace(/"/g, " ")}"`, limit: 1 }, ac.signal)
      .then((p) => setN(p.total))
      .catch(() => !ac.signal.aborted && setN("failed"));
    return () => ac.abort();
  }, [value]);
  return n;
}

/** "n records in the case" for a value, as a link that runs the search over the whole case. */
function CaseHits({ value }: { value: string }) {
  const { setSearch, setNav, setView, toast } = useApp();
  const { active, removeAll } = useActiveFilters();
  const n = useHits(value);
  if (n === null) return <span className="st-mut">…</span>;
  if (n === "failed") return <span className="st-mut" title={t("Could not load the data.")}>–</span>;
  return (
    <button
      type="button"
      className="st-link"
      title={t("Search the whole case for “{value}”", { value })}
      onClick={() => {
        // The number counts the whole case: with filters left on, the list would show fewer.
        if (active.some((f) => f.key !== "q")) toast(t("Filters removed: the search covers the whole case."));
        removeAll();
        setNav(ALL_NAV);
        setSearch(`"${value.replace(/"/g, " ")}"`);
        setView("data");
      }}
    >
      {tn(n, "{n} record in the case", "{n} records in the case")}
    </button>
  );
}

// ------------------------------------------------------------------ call

const arrow = (d: Direction) => (d === "outgoing" ? "→" : d === "incoming" ? "←" : "–");

/** Records around a point in time (± 30 minutes), oldest first; a click opens the record over the view. */
function Nearby({ record }: { record: ArtifactDetail }) {
  const { meta } = useApp();
  const [rows, setRows] = useState<ArtifactRow[] | null>(null);
  const [more, setMore] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const SPAN = 30 * 60_000;
  const LIMIT = 8;
  useEffect(() => {
    setRows(null);
    setError(null);
    if (record.ts === null) return;
    const ac = new AbortController();
    api
      .artifacts({ from: record.ts - SPAN, to: record.ts + SPAN, sort: "ts.asc", limit: LIMIT + 1 }, ac.signal)
      .then((p) => {
        const others = p.rows.filter((r) => r.id !== record.id);
        setRows(others.slice(0, LIMIT));
        setMore(Math.max(0, p.total - 1 - Math.min(others.length, LIMIT)));
      })
      .catch((e: Error) => !ac.signal.aborted && setError(e.message));
    return () => ac.abort();
  }, [record.id, record.ts, attempt]);
  if (error !== null)
    return (
      <Sec title={t("Around this time")} note="± 30 min">
        <LoadError variant="block" message={error} onRetry={() => setAttempt((n) => n + 1)} />
      </Sec>
    );
  if (record.ts === null || rows === null || rows.length === 0) return null;
  const byId = new Map(meta.descriptions.map((d) => [d.id, d]));
  return (
    <Sec title={t("Around this time")} note="± 30 min">
      <ul className="st-nearby">
        {rows.map((r) => {
          const d = byId.get(r.descriptionId);
          const text = (displaySummary(d, r.data) || "").split(" · ")[0];
          return (
            <li key={r.id}>
              <button type="button" className="st-nearby__row" title={t("Open record")} onClick={() => openLinkedRecord(r.recordKey)}>
                <span className="st-mono st-mut">{formatTime(r.ts).split(" ")[1]}</span>
                <span className="st-dot" data-group={d?.group} aria-hidden="true" />
                <span className="st-nearby__type">{d?.title ?? r.descriptionId}</span>
                <span className="st-nearby__text">{text}</span>
              </button>
            </li>
          );
        })}
      </ul>
      {more > 0 ? <div className="st-hint">{tn(more, "{n} further record in this time span.", "{n} further records in this time span.")}</div> : null}
    </Sec>
  );
}

/** Call: who called whom, the direction and the duration between them; then what else happened around it. */
export function CallBlock({ record, d }: { record: ArtifactDetail; d: DescriptionInfo | undefined }) {
  const call = callOf(record, d);
  if (!call) return null;
  const other = (
    <div className="st-call__party">
      <strong>{call.name || call.number || "–"}</strong>
      {call.name && call.number ? <span className="st-mono st-mut">{call.number}</span> : null}
    </div>
  );
  const owner = (
    <div className="st-call__party">
      <strong>{t("Device owner")}</strong>
    </div>
  );
  const known = call.direction !== "unknown";
  return (
    <>
      <Sec title={t("Call")}>
        <div className="st-call st-box">
          {known ? (call.direction === "outgoing" ? owner : other) : other}
          <div className="st-call__mid">
            <span className={call.outcome === "missed" ? "st-pill st-pill--del" : "st-pill"}>{known || call.outcome ? callLabel(call.direction, call.outcome) : t("Direction unknown")}</span>
            <span className="st-call__arrow" aria-hidden="true">
              {known ? "→" : arrow(call.direction)}
            </span>
            {call.duration !== null ? <span className="st-mono">{formatDuration(call.duration)}</span> : null}
          </div>
          {known ? (call.direction === "outgoing" ? other : owner) : null}
        </div>
      </Sec>
      <Nearby record={record} />
    </>
  );
}

// ------------------------------------------------------------------ contact

/** Contact: the identifiers the record names, each with the number of records in the case that contain it. */
export function ContactBlock({ record, d }: { record: ArtifactDetail; d: DescriptionInfo | undefined }) {
  const ids = contactIdentifiers(record, d);
  if (!ids.length) return null;
  const label = (k: string) => (k === "phone" ? t("Phone") : k === "email" ? t("E-mail") : t("Account"));
  const SHOWN = CONTACT_IDS_SHOWN;
  return (
    <Sec title={t("Identifiers")} note={t("Occurrence in the case")}>
      <ul className="st-ids">
        {ids.slice(0, SHOWN).map((id) => (
          <li key={`${id.kind}:${id.value}`}>
            <span className="st-ids__kind">{label(id.kind)}</span>
            <span className="st-mono st-ids__value" title={id.value}>
              <Hl text={id.value} />
            </span>
            <CaseHits value={id.value} />
          </li>
        ))}
      </ul>
      {ids.length > SHOWN ? <div className="st-hint">{tn(ids.length - SHOWN, "{n} further identifier under “Content”.", "{n} further identifiers under “Content”.")}</div> : null}
      <div className="st-hint">{t("Counted is where the identifier occurs as text; the same person under another number or name is not found this way.")}</div>
    </Sec>
  );
}

// ------------------------------------------------------------------ web address

/** Web address taken apart: protocol, host, path and each parameter; then how often the host occurs in the case. */
export function WebBlock({ url, host, term, visits }: { url: string; host: string; term?: string; visits: number | null }) {
  let parsed: URL | null = null;
  try {
    parsed = new URL(url);
  } catch {
    parsed = null;
  }
  const params = parsed ? [...parsed.searchParams.entries()] : [];
  const SHOWN = 8;
  return (
    <Sec title={t("Address")} note={visits !== null ? tn(visits, "{n} visit", "{n} visits") : undefined}>
      <div className="st-box st-url st-mono" title={url}>
        {parsed ? (
          <>
            <span className="st-mut">{parsed.protocol}//</span>
            <strong>{parsed.host}</strong>
            <span>{parsed.pathname === "/" ? "" : parsed.pathname}</span>
            {parsed.search ? <span className="st-mut">{parsed.search}</span> : null}
            {parsed.hash ? <span className="st-mut">{parsed.hash}</span> : null}
          </>
        ) : (
          url
        )}
      </div>
      <Rows
        rows={[
          ...(term ? [{ label: t("Search term"), value: <strong>{term}</strong>, copy: term }] : []),
          ...(parsed && parsed.pathname !== "/" ? [{ label: t("Path"), value: <code className="st-mono">{decodeSafe(parsed.pathname)}</code>, copy: parsed.pathname }] : []),
          ...params.slice(0, SHOWN).map(([k, v]) => ({ label: <code className="st-mono">{k}</code>, value: <code className="st-mono">{v || "–"}</code>, copy: v || undefined }))
        ]}
      />
      {params.length > SHOWN ? <div className="st-hint">{tn(params.length - SHOWN, "{n} further parameter in the address.", "{n} further parameters in the address.")}</div> : null}
      {host ? (
        <div className="st-url__hits">
          <span className="st-mut">{t("Same host:")}</span> <CaseHits value={host} />
        </div>
      ) : null}
    </Sec>
  );
}

function decodeSafe(s: string): string {
  try {
    return decodeURIComponent(s);
  } catch {
    return s;
  }
}

// ------------------------------------------------------------------ e-mail

export type MailParts = { from: string; to: string; cc: string; body: string; html: string; headers: string; fields: string[] };

/**
 * A message to read: the head rows (sender, recipients …), then the text with a switch to the HTML
 * source and the header lines where the message has them. HTML is shown as source text only; nothing
 * is loaded from the network. Used for a mail record and for the preview of a mail file.
 */
export function MailView({ head, text, html, headers }: { head: Row[]; text: string; html: string; headers: string }) {
  const views = [
    ...(text ? ([["text", t("Text")]] as const) : []),
    ...(html ? ([["html", t("HTML source")]] as const) : []),
    ...(headers ? ([["headers", t("Header lines")]] as const) : [])
  ];
  const [view, setView] = useState<string>("text");
  const shown = views.some(([k]) => k === view) ? view : (views[0]?.[0] ?? "text");
  const content = shown === "html" ? html : shown === "headers" ? headers : text;
  return (
    <>
      {head.length ? (
        <Sec title={t("E-mail")}>
          <Rows rows={head} />
        </Sec>
      ) : null}
      {views.length ? (
        <Sec
          title={t("Message")}
          note={
            views.length > 1 ? (
              <span className="st-seg st-seg--small" role="group" aria-label={t("Message")}>
                {views.map(([k, label]) => (
                  <button key={k} type="button" aria-pressed={shown === k} onClick={() => setView(k)}>
                    {label}
                  </button>
                ))}
              </span>
            ) : undefined
          }
        >
          {shown === "text" ? (
            <p className="st-mail__body">
              <Hl text={content} />
            </p>
          ) : (
            <pre className="st-mail__source st-box">
              <Hl text={content} />
            </pre>
          )}
          {shown === "html" ? <div className="st-hint">{t("Shown as source text; nothing is loaded from the network.")}</div> : null}
        </Sec>
      ) : null}
    </>
  );
}

/** Head row of a message: label and a value that can be searched and copied. */
export const mailRow = (label: string, value: string): Row[] => (value ? [{ label, value: <Hl text={value} />, copy: value }] : []);

/** E-mail record: sender, recipients and message; the subject is the title of the viewer, the time stands under it. */
type MailAttachment = { name: string; size: number | null; path: string | null; embedded: boolean };

/** The attachments the message lists (`attachments` of the record): name, size, path, embedded message. */
function mailAttachments(data: Record<string, unknown>): MailAttachment[] {
  const list = data.attachments;
  if (!Array.isArray(list)) return [];
  return list.flatMap((a) => {
    if (!a || typeof a !== "object") return [];
    const x = a as Record<string, unknown>;
    const name = typeof x.name === "string" && x.name ? x.name : typeof x.file_name === "string" ? x.file_name : "";
    return [{ name, size: typeof x.size === "number" ? x.size : null, path: typeof x.path === "string" && x.path ? x.path : null, embedded: x.embedded === true }];
  });
}

const baseName = (p: string | null | undefined) => (p ?? "").split("/").pop() ?? "";

/** E-mail record: sender, recipients and message; the subject is the title of the viewer, the time stands under it.
 *  Attachments: every one the message lists; those that are media of the record open their preview, the
 *  others (embedded messages, attachments without stored content) say why they have none. */
export function MailBlock({ mail, record, onOpenMedia }: { mail: MailParts; record: ArtifactDetail; onOpenMedia?: (sha256: string) => void }) {
  const listed = mailAttachments(record.data && typeof record.data === "object" ? record.data : {});
  const used = new Set<number>();
  const rows = listed.map((a) => {
    const i = record.media.findIndex((m, k) => !used.has(k) && ((a.path !== null && m.path === a.path) || (!!a.name && baseName(m.path) === a.name)));
    if (i >= 0) used.add(i);
    return { a, m: i >= 0 ? record.media[i]! : null };
  });
  // Media of the record the attachment list does not name (other fields, older case files).
  for (const [k, m] of record.media.entries()) if (!used.has(k)) rows.push({ a: { name: baseName(m.path) || m.field, size: m.size, path: m.path, embedded: false }, m });
  if (!rows.length) return <MailView head={[...mailRow(t("From"), mail.from), ...mailRow(t("To"), mail.to), ...mailRow("Cc", mail.cc)]} text={mail.body} html={mail.html} headers={mail.headers} />;
  return (
    <>
      <MailView head={[...mailRow(t("From"), mail.from), ...mailRow(t("To"), mail.to), ...mailRow("Cc", mail.cc)]} text={mail.body} html={mail.html} headers={mail.headers} />
      <Sec title={t("Attachments")} note={String(rows.length)}>
        <ul className="st-attachments">
          {rows.map(({ a, m }, i) =>
            m ? (
              <li key={`m-${m.field}-${m.sha256}-${i}`}>
                <button type="button" className="st-nearby__row" onClick={onOpenMedia ? () => onOpenMedia(m.sha256) : undefined} title={t("Preview")}>
                  <span className="st-nearby__text">{a.name || baseName(m.path) || m.field}</span>
                  <span className="st-mut">{m.mime ?? t("unknown")}</span>
                </button>
              </li>
            ) : (
              <li key={`a-${i}`}>
                <span className="st-nearby__row" title={a.embedded ? t("A message attached to this one; it is a record of its own in this case.") : t("The message names this attachment, but its content is not in the case.")}>
                  <span className="st-nearby__text">{a.name || t("unnamed")}</span>
                  <span className="st-mut">{a.embedded ? t("embedded message (own record)") : t("content not in the case")}</span>
                </span>
              </li>
            )
          )}
        </ul>
      </Sec>
    </>
  );
}

// ------------------------------------------------------------------ medium (image, video, audio, document)

const FAMILY: Record<string, string> = {
  jpg: "image", jpeg: "image", png: "image", gif: "image", heic: "image", heif: "image", webp: "image", bmp: "image", tif: "image", tiff: "image",
  mp4: "av", m4v: "av", mov: "av", avi: "av", mkv: "av", webm: "av", "3gp": "av", mp3: "av", m4a: "av", wav: "av", ogg: "av", opus: "av", aac: "av", amr: "av", flac: "av", caf: "av",
  pdf: "pdf",
  docx: "office", xlsx: "office", pptx: "office", doc: "office", xls: "office", ppt: "office", odt: "office", ods: "office", odp: "office", pages: "office", numbers: "office", key: "office",
  txt: "text", csv: "text", log: "text", html: "text", htm: "text", json: "text", xml: "text", md: "text"
};
const mimeFamily = (mime: string): string | null =>
  mime.startsWith("image/")
    ? "image"
    : mime.startsWith("video/") || mime.startsWith("audio/") || mime === "application/ogg"
      ? "av"
      : mime === "application/pdf"
        ? "pdf"
        : /officedocument|msword|ms-excel|ms-powerpoint|opendocument|x-ole-storage|x-cfb|iwork|x-iwa/.test(mime)
          ? "office"
          : mime.startsWith("text/") || /json|xml/.test(mime)
            ? "text"
            : null;

/**
 * Does the file extension fit the content the run detected (magic bytes)? Only the coarse kind is
 * compared (image, audio/video, PDF, office, text): "fits", "differs", or null when extension or
 * content is not one of these kinds.
 */
export function formatCheck(path: string | null | undefined, mime: string | null | undefined): { ext: string; fits: boolean } | null {
  const ext = /\.([A-Za-z0-9]{1,8})$/.exec(path ?? "")?.[1]?.toLowerCase();
  if (!ext || !mime) return null;
  const want = FAMILY[ext];
  const got = mimeFamily(mime.toLowerCase());
  // Office files are containers (ZIP, OLE): the detected type may name the container.
  if (!want || !got) return null;
  return { ext, fits: want === got };
}

/** Number of places in the case where a file with this content occurs; null while loading or without the server. */
function usePlaces(sha256: string): number | null {
  const [n, setN] = useState<number | null>(null);
  useEffect(() => {
    setN(null);
    let alive = true;
    api
      .copies(sha256)
      .then((c) => alive && setN(c.locationsTotal))
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, [sha256]);
  return n;
}

/** Facts of a medium under its preview: type, size, whether extension and content fit, path, hash and where else the file occurs. */
export function MediaFacts({ field, label, mime, size, path, sha256, md5, match, onCopies, download }: {
  field: string;
  /** Heading: the description's label of the field (the field name when it has none). */
  label?: string;
  mime: string | null;
  size: string;
  path: string | null;
  sha256: string;
  md5?: string | null;
  match: string | null;
  /** Opens the copies of this medium. */
  onCopies?: (sha256: string) => void;
  /** Download of this medium's original, at the right of the heading. */
  download?: ReactNode;
}) {
  const check = formatCheck(path, mime);
  const places = usePlaces(sha256);
  return (
    <>
      <Sec title={label ?? field} note={download}>
        <Rows
          rows={[
            { label: t("Type"), value: mime ?? t("unknown"), copy: mime ?? undefined },
            { label: t("Size"), value: size },
            ...(check
              ? [
                  {
                    label: t("Format check"),
                    value: check.fits ? t("Extension .{ext} fits the content", { ext: check.ext }) : <span className="st-pill st-pill--warn">{t("Extension .{ext} does not fit the content", { ext: check.ext })}</span>,
                    title: t("Compares the file extension with the type detected from the content (first bytes)")
                  }
                ]
              : []),
            ...(match ? [{ label: t("Matching"), value: match }] : []),
            ...(path ? [{ label: t("Path"), value: <PathValue path={path} />, copy: path }] : []),
            ...(md5 ? [{ label: "MD5", value: <code className="st-mono">{md5}</code>, copy: md5 }] : [])
          ]}
        />
      </Sec>
      <HashBlock
        hash={sha256}
        note={
          places === null ? undefined : places > 1 ? (
            <button type="button" className="st-link" onClick={() => onCopies?.(sha256)}>
              {tn(places, "Used in {n} place in the case", "Used in {n} places in the case")} →
            </button>
          ) : (
            t("No other place in the case with this content.")
          )
        }
      />
    </>
  );
}
