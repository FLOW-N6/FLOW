import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { setUrlRecord } from "../urlState";
import { api, type ArtifactDetail, type ArtifactRow, type Histogram, type MediaRef, type Tag, type ThreadRow } from "../adapter";
import { formatClock, formatCount, formatDayLong, formatTime, isoTime, shortHash, zonedToUtc } from "../format";
import { download } from "../geo";
import { CollapseIcon, NextIcon, PrevIcon } from "../icons";
import { Spinner } from "../components/Busy";
import { columnsFor, deletedLabel, deletedRowMark, descriptionsFor, messageDirection, navQuery } from "../model";
import { scopeLabel, useApp } from "../state";
import { cachedDetail, columnFilterQuery, isAbort, loadDetail, useHistogram, usePaged, useRecords } from "../hooks";
import { AnnotationTrigger, DataTable, type Sort, type TableColumn } from "../components/DataTable";
import { OriginBlock, RecordDetails, RecordViewer } from "../components/RecordViewer";
import { useListColumn } from "../components/ListHits";
import { Hl } from "../components/Highlight";
import { recordTarget, tagLabel } from "../components/Annotations";
import { Sparkline, type Range } from "../components/Sparkline";
import { ColumnMenu, ExportMenu, FilterToggle, MoreMenu, WorkspaceToolbar } from "../components/Toolbar";
import { LayoutSwitch, ViewerLayout } from "../components/ViewerLayout";
import { MediaStage, MediaThumb, useBlurMenuEntry } from "../components/Media";
import { isAudio, useEnrichment, useEnrichStatus, useShowTranslations, type Transcript, type Translation } from "../ai/api";
import { TranscriptBlock, TranslationLine } from "../ai/Enriched";
import { t, tn } from "../i18n";
import { useVirtualHistory, VIRTUAL_MIN } from "./virtualHistory";
import { Busy, LoadError } from "../components/Busy";
import { NoHits } from "../components/NoHits";

/** Column filters that are set: how many, and in words (for a list without a hit). */
const columnFilterTexts = (filters: Record<string, string>, columns: Array<{ key: string; label: string }>, range: Range) => [
  ...Object.entries(filters)
    .filter(([, v]) => v.trim())
    .map(([k, v]) => `${columns.find((c) => c.key === k)?.label ?? k} “${v.trim()}”`),
  ...(range ? [t("Period {from} – {to}", { from: formatTime(range.from), to: formatTime(range.to) })] : [])
];

/**
 * Readable form of a conversation address, or null if it already reads well. Only forms that are
 * certain: a WhatsApp user address is the international number without "+". Group addresses and
 * everything else stay as stored.
 */
export function readableAddress(address: string): string | null {
  const m = /^(\d{7,15})@s\.whatsapp\.net$/.exec(address.trim());
  return m ? `+${m[1]}` : null;
}

/** Participants line of the list; names left out of the shortened line are counted ("… +350"). */
function participantsLine(r: ThreadRow): string {
  if (!r.participants) return "–";
  const shown = r.participants.split(", ").filter((p) => p.trim()).length;
  const rest = (r.participantCount ?? 0) - shown;
  return rest > 0 ? `${r.participants} … ${t("+{n} more", { n: formatCount(rest) })}` : r.participants;
}

function threadColumns(titleOf: (d: string) => string): Array<TableColumn<ThreadRow>> {
  return [
    { key: "lastActivity", label: t("Last activity"), width: 200, kind: "timestamp", filterPlaceholder: t("DD.MM.YYYY"), value: (r) => formatTime(r.lastActivity) },
    { key: "title", label: t("Conversation"), width: 200, className: "table-cell--primary table-cell--text", value: (r) => r.thread || t("(no conversation)") },
    { key: "description", label: t("App / source"), width: 170, value: (r) => titleOf(r.descriptionId) },
    { key: "participants", label: t("Participants"), width: 300, kind: "text", value: (r) => participantsLine(r) },
    { key: "messageCount", label: t("Msgs"), width: 72, kind: "text", value: (r) => String(r.messageCount) },
    { key: "attachmentCount", label: t("Att."), width: 72, kind: "compact", value: (r) => String(r.attachmentCount) },
    { key: "path", label: t("Path in image"), width: 280, kind: "text", value: (r) => r.path ?? "–" }
  ];
}

const STEP = 300;
const ATT_STEP = 60;

type MessagesPage = Awaited<ReturnType<typeof api.messages>>;
/** Loaded attachments (pages of messages with media, newest first) and the next page's offset. */
type Attachments = { version: number; items: MediaRef[]; hasMore: boolean; next: number };
/** What a conversation shows first: header, first page of the history. */
type ThreadEntry = { thread?: ThreadRow; first?: MessagesPage; prefetch?: Promise<void> };

/**
 * Recently opened (or prefetched) conversations of this annotation state: switching back to a
 * conversation shows it at once, without waiting for the server. Tags and comments change
 * `annotationVersion` and with it the whole cache.
 */
const threadCache = { version: -1, entries: new Map<string, ThreadEntry>() };
const THREAD_CACHE_SIZE = 40;
function threadEntry(key: string, version: number, create: boolean): ThreadEntry | undefined {
  if (threadCache.version !== version) {
    threadCache.version = version;
    threadCache.entries.clear();
  }
  let e = threadCache.entries.get(key);
  if (e) {
    // Most recently used last (eviction takes the first).
    threadCache.entries.delete(key);
    threadCache.entries.set(key, e);
  } else if (create) {
    e = {};
    threadCache.entries.set(key, e);
    if (threadCache.entries.size > THREAD_CACHE_SIZE) threadCache.entries.delete(threadCache.entries.keys().next().value as string);
  }
  return e;
}

/** Loads header and first page of a conversation into the cache in the background (neighbour rows). */
function prefetchThread(key: string, version: number) {
  const e = threadEntry(key, version, true)!;
  if (e.prefetch || (e.thread && e.first)) return;
  e.prefetch = Promise.all([
    e.thread ? null : api.thread(key).then((r) => void (e.thread = r)),
    e.first ? null : api.messages(key, { offset: 0, limit: STEP }).then((r) => void (e.first = r))
  ])
    .then(() => undefined)
    .catch(() => undefined)
    .finally(() => {
      e.prefetch = undefined;
    });
}

/** Details of the focused message (tab "Record"). */
function FocusedRecord({ id }: { id: number }) {
  const { annotationVersion, meta } = useApp();
  const [record, setRecord] = useState<ArtifactDetail | null>(() => cachedDetail(id, annotationVersion) ?? null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    const hit = cachedDetail(id, annotationVersion);
    if (hit) {
      setRecord(hit);
      setError(null);
      return;
    }
    let alive = true;
    const { promise, release } = loadDetail(id, annotationVersion);
    promise
      .then((r) => alive && (setRecord(r), setError(null)))
      .catch((e: Error) => alive && !isAbort(e) && (setRecord(null), setError(e.message)));
    return () => {
      alive = false;
      release();
    };
  }, [id, annotationVersion]);
  if (error !== null)
    return (
      <div className="wb-error" role="alert">
        {t("Could not load record: {error}", { error })}
      </div>
    );
  if (!record || record.id !== id) return null;
  const d = meta.descriptions.find((x) => x.id === record.descriptionId);
  return (
    <div className="viewer-frame__body">
      <RecordDetails record={record} d={d} />
      <OriginBlock path={record.path} sourceSha256={record.sourceSha256} d={d} detail={record} />
    </div>
  );
}

const str = (v: unknown) => (v === null || v === undefined ? "" : typeof v === "string" ? v : JSON.stringify(v));

type HistoryItem = { m: ArtifactRow; day: string; direction: ReturnType<typeof messageDirection>; sender: string; text: string };

/** A new day starts at item i (day separator above the bubble). */
const isNewDay = (history: HistoryItem[], i: number) => i === 0 || history[i - 1]!.day !== history[i]!.day;
/** The sender stands once per run: again after a new day, another sender or another direction. */
const isNewRun = (history: HistoryItem[], i: number) => isNewDay(history, i) || history[i - 1]!.sender !== history[i]!.sender || history[i - 1]!.direction !== history[i]!.direction;

const historyKey = (h: HistoryItem) => h.m.id;

/** Height of a bubble before it was rendered and measured (px, with its spacing); only steers the scrollbar until then. */
function estimateHeight(history: HistoryItem[], i: number): number {
  const h = history[i]!;
  const lines = Math.max(1, Math.ceil(h.text.length / 70) + (h.text.match(/\n/g)?.length ?? 0));
  return 40 + 17 * (lines - 1) + (isNewDay(history, i) ? 28 : 0) + (isNewRun(history, i) ? 20 : 0) + (h.m.media.length ? 190 : 0);
}

/** One message of the bubble view; memoised, so a click on a bubble only redraws the two whose focus changes. */
const Bubble = memo(function Bubble({ h, index, newDay, newRun, focused, tabStop, translation, transcripts, tagMarks, onFocus, setAnnotating }: {
  h: HistoryItem;
  index: number;
  newDay: boolean;
  newRun: boolean;
  focused: boolean;
  /** Keyboard: the one tab stop of the history (the focused message, else the first). */
  tabStop: boolean;
  translation: Translation | undefined;
  transcripts: Record<string, Transcript> | undefined;
  tagMarks: Map<number, Tag>;
  onFocus: (i: number) => void;
  setAnnotating: ReturnType<typeof useApp>["setAnnotating"];
}) {
  const { m, day, direction, sender, text } = h;
  const who = sender ? (readableAddress(sender) ?? sender) : direction === "outgoing" ? t("Device owner") : "–";
  return (
    <div className={`message-viewer__entry message-viewer__entry--${direction}`} data-index={index}>
      {newDay ? <div className="message-viewer__day">{day || t("No time")}</div> : null}
      {newRun ? (
        <div className="message-viewer__who" title={sender || undefined}>
          {who}
        </div>
      ) : null}
      <article
        data-deleted={m.deleted ? "true" : undefined}
        className={`message-viewer__bubble message-viewer__bubble--${direction}${focused ? " message-viewer__bubble--focused" : ""}`}
        style={{ position: "relative" }}
        onClick={() => onFocus(index)}
        // Keyboard: one tab stop (the focused message, else the first); Enter/Space focuses it.
        tabIndex={tabStop ? 0 : -1}
        aria-current={focused ? "true" : undefined}
        onKeyDown={(e) => {
          if (e.target !== e.currentTarget || (e.key !== "Enter" && e.key !== " ")) return;
          e.preventDefault();
          onFocus(index);
        }}
        title={`${formatTime(m.ts)}${direction === "outgoing" ? ` · ${t("Outgoing")}` : direction === "incoming" ? ` · ${t("Incoming")}` : ""}\n${t("Record #{id}", { id: m.id })} · ${m.path} · Ref ${m.sourceRef}\nSHA-256 ${m.sourceSha256}`}
      >
        <span className="annotation-bubble-trigger">
          <div className="annotation-pair">
            <AnnotationTrigger kind="tag" count={m.tags.length} onClick={(el) => setAnnotating({ kind: "tag", targets: [recordTarget(m)], anchor: el.getBoundingClientRect(), currentTags: m.tags })} />
            <AnnotationTrigger kind="comment" count={m.comments} onClick={(el) => setAnnotating({ kind: "comment", targets: [recordTarget(m)], anchor: el.getBoundingClientRect(), currentTags: [] })} />
          </div>
        </span>
        {m.error || m.deleted ? (
          <header>
            <span>{m.error ? t("Conversion errors") : ""}</span>
            {m.deleted ? <span className="wb-badge wb-badge--deleted" title={deletedLabel(m)}>{t("Deleted")}</span> : null}
          </header>
        ) : null}
        <p>
          <Hl text={text} />
        </p>
        {translation ? <TranslationLine tl={translation} compact /> : null}
        {m.media.length ? (
          <div className="message-attachments">
            {m.media.map((f, j) => (
              <span key={`${f.sha256}-${j}`} className="message-attachments__media" title={`${f.path ?? ""}\nSHA-256 ${f.sha256}`}>
                <MediaThumb m={f} title={f.path ?? f.sha256} className="message-attachments__thumbnail" />
              </span>
            ))}
          </div>
        ) : null}
        {m.media.map((f, j) => (transcripts?.[f.sha256] ? <TranscriptBlock key={`tr-${f.sha256}-${j}`} tr={transcripts[f.sha256]!} compact /> : null))}
        <footer>
          <span className="message-viewer__tags">
            {m.tags.map((id) => {
              const tag = tagMarks.get(id);
              return tag ? (
                <span key={id} className="row-tag" style={{ "--tag": tag.color } as CSSProperties}>
                  {tagLabel(tag.name)}
                </span>
              ) : null;
            })}
          </span>
          {/* Clock time only; the full time with its zone on hover. */}
          <span title={m.ts === null || m.ts === undefined ? undefined : formatTime(m.ts)}>{formatClock(m.ts)}</span>
        </footer>
      </article>
    </div>
  );
});

type Loaded = { key: string; focusId: number | undefined; start: number; messages: ArtifactRow[]; total: number; hasMore: boolean };

/**
 * Bubble view of a conversation. `focusId`: a message opened from a record list; the history then
 * starts at its page, jumps to it and loads newer messages when scrolling up. `onMissing`: the
 * message is not part of the conversation (or the conversation cannot be loaded).
 * `seed`: the conversation's row from the list, shown as header until the server's answer is there.
 * Mounted once per conversation (`key={threadKey}`): nothing of the previous one is left over.
 */
function ThreadViewer({ threadKey, focusId, seed, onCollapse, onMissing }: { threadKey: string; focusId?: number; seed?: ThreadRow; onCollapse: () => void; onMissing?: () => void }) {
  const { annotationVersion, setAnnotating, meta, tags } = useApp();
  // A conversation opened recently (or prefetched as neighbour) is shown at once from the cache.
  const [cached] = useState(() => threadEntry(threadKey, annotationVersion, false));
  const [thread, setThread] = useState<ThreadRow | null>(() => cached?.thread ?? seed ?? null);
  /** Loaded window of messages (newest first) from offset `start`; more pages come when scrolling. */
  const [data, setData] = useState<Loaded | null>(() =>
    focusId === undefined && cached?.first ? { key: threadKey, focusId, start: cached.first.offset, messages: cached.first.messages, total: cached.first.total, hasMore: cached.first.hasMore } : null
  );
  // Attachments load only when their tab is opened, page by page (ATT_STEP messages with media).
  const [attachments, setAttachments] = useState<Attachments | null>(null);
  const attLoading = useRef<AbortController | null>(null);
  /** Attachment opened from the grid (index), shown full size. */
  const [attOpen, setAttOpen] = useState<number | null>(null);
  const loading = useRef<AbortController | null>(null);
  /** Which window of which conversation is loaded: reloading after tags/comments fetches it again, the scroll position stays. */
  const loaded = useRef<{ key: string; focusId: number | undefined; start: number; n: number }>({ key: "", focusId: undefined, start: 0, n: 0 });
  /** Annotation state the shown header and messages belong to (-1: not loaded yet). */
  const headVersion = useRef(cached?.thread ? annotationVersion : -1);
  const dataVersion = useRef(data ? annotationVersion : -1);
  const dataRef = useRef(data);
  dataRef.current = data;
  if (data) loaded.current = { key: data.key, focusId: data.focusId, start: data.start, n: data.messages.length };
  /** After loading around `focusId`: scroll the focused message into view once. */
  const jump = useRef(false);
  /** Before newer messages are prepended: scroll height, to keep the visible messages in place. */
  const anchor = useRef<number | null>(null);
  const [tab, setTab] = useState<"history" | "attachments" | "record" | "raw">("history");
  const [focus, setFocus] = useState(-1);
  const [error, setError] = useState<string | null>(null);
  /** Bumped by "Try again" after a failed first load. */
  const [attempt, setAttempt] = useState(0);
  /** A further page, a jump or the attachments failed while the conversation is shown: said in
   *  place, with a retry; missing messages must not read as the end of the conversation. */
  const [failed, setFailed] = useState<{ message: string; retry: () => void } | null>(null);
  /** A chosen day after the last message: said, instead of a jump that does nothing. */
  const [dayMissed, setDayMissed] = useState(false);
  const body = useRef<HTMLDivElement>(null);
  const conversation = useRef<HTMLDivElement>(null);
  // AI enrichment (ADR 0071): transcripts of voice messages, translations of the texts.
  const enrichStatus = useEnrichStatus(api.mode === "server");
  const hasEnrichment = !!enrichStatus?.counts.present && Object.values({ ...enrichStatus.counts.transcripts, ...enrichStatus.counts.translations }).some((n) => n > 0);
  const audioShas = useMemo(() => (hasEnrichment ? [...new Set((data?.messages ?? []).flatMap((m) => m.media.filter((f) => isAudio(f.mime, f.path)).map((f) => f.sha256)))] : []), [data, hasEnrichment]);
  const recordKeys = useMemo(() => (hasEnrichment ? (data?.messages ?? []).map((m) => m.recordKey).filter(Boolean) : []), [data, hasEnrichment]);
  const enrichment = useEnrichment(audioShas, recordKeys, hasEnrichment);
  const [showTranslations] = useShowTranslations();

  // Conversation header: not again when only the focused message changes.
  useEffect(() => {
    if (headVersion.current === annotationVersion) return;
    let alive = true;
    const ac = new AbortController();
    const fail = (e: Error) => alive && !ac.signal.aborted && setError(e.message);
    const entry = () => threadEntry(threadKey, annotationVersion, true)!;
    api
      .thread(threadKey, ac.signal)
      .then((r) => {
        if (!alive) return;
        entry().thread = r;
        setThread(r);
      })
      .catch((e: Error) => {
        if (focusId !== undefined && alive && !ac.signal.aborted) onMissing?.();
        fail(e);
      });
    headVersion.current = annotationVersion;
    return () => {
      alive = false;
      ac.abort();
      if (headVersion.current === annotationVersion) headVersion.current = -1;
    };
  }, [threadKey, annotationVersion, attempt]);

  useEffect(() => {
    const prev = loaded.current;
    const same = prev.key === threadKey && prev.focusId === focusId;
    // Shown from the cache: nothing to load.
    if (same && dataVersion.current === annotationVersion) return;
    // Another message of the loaded window (paging in a record list): only move the focus.
    const cur = dataRef.current;
    if (focusId !== undefined && cur && cur.key === threadKey && dataVersion.current === annotationVersion) {
      const i = cur.messages.findIndex((m) => m.id === focusId);
      if (i >= 0) {
        setFocus(i);
        jump.current = true;
        setData({ ...cur, focusId });
        return;
      }
    }
    let alive = true;
    setError(null);
    setFailed(null);
    const fail = (e: Error) => {
      if (!alive || ac.signal.aborted) return;
      setError(e.message);
      if (dataRef.current) setFailed({ message: e.message, retry: () => setAttempt((n) => n + 1) });
    };
    const ac = new AbortController();
    loading.current?.abort();
    loading.current = null;
    const page = same ? { offset: prev.start, limit: Math.min(5000, Math.max(STEP, prev.n)) } : focusId !== undefined ? { around: focusId, limit: STEP } : { offset: 0, limit: STEP };
    const version = annotationVersion;
    const pending = !same && focusId === undefined ? threadEntry(threadKey, version, false)?.prefetch : undefined;
    // A prefetch of this conversation that is still running is waited for instead of asking again.
    (pending ? pending.then(() => threadEntry(threadKey, version, false)?.first ?? api.messages(threadKey, page, ac.signal)) : api.messages(threadKey, page, ac.signal))
      .then(async (d) => {
        // More loaded than one answer holds: the rest too, otherwise the history shrinks under the user.
        while (same && d.hasMore && d.messages.length < prev.n && !ac.signal.aborted) {
          const more = await api.messages(threadKey, { offset: d.offset + d.messages.length, limit: Math.min(5000, prev.n - d.messages.length) }, ac.signal);
          if (!more.messages.length) break;
          d = { ...d, messages: [...d.messages, ...more.messages], hasMore: more.hasMore };
        }
        return d;
      })
      .then((d) => {
        if (!alive) return;
        if (!same && focusId !== undefined) {
          const i = d.focus === focusId ? d.messages.findIndex((m) => m.id === focusId) : -1;
          if (i < 0) {
            onMissing?.();
            return;
          }
          setFocus(i);
          jump.current = true;
        }
        if (!same && focusId === undefined) threadEntry(threadKey, version, true)!.first = d;
        dataVersion.current = version;
        setData({ key: threadKey, focusId, start: d.offset, messages: d.messages, total: d.total, hasMore: d.hasMore });
      })
      .catch((e: Error) => {
        if (focusId !== undefined && alive && !ac.signal.aborted) onMissing?.();
        fail(e);
      });
    return () => {
      alive = false;
      ac.abort();
      loading.current?.abort();
      loading.current = null;
    };
  }, [threadKey, focusId, annotationVersion, attempt]);

  /** First (`more` false) or next page of the attachments; at most one request at a time. */
  const loadAttachments = (more: boolean) => {
    if (attLoading.current) return;
    const cur = more ? attachments : null;
    if (more && !cur?.hasMore) return;
    const ac = new AbortController();
    attLoading.current = ac;
    const version = annotationVersion;
    setFailed(null);
    api
      .attachments(threadKey, { offset: cur?.next ?? 0, limit: ATT_STEP }, ac.signal)
      .then((d) => {
        if (ac.signal.aborted) return;
        setAttachments((c) => ({ version, items: [...(more && c ? c.items : []), ...d.attachments], hasMore: d.hasMore, next: d.offset + d.limit }));
      })
      .catch((e: Error) => {
        if (!ac.signal.aborted) setFailed({ message: e.message, retry: () => latest.current.loadAttachments(more) });
      })
      .finally(() => {
        if (attLoading.current === ac) attLoading.current = null;
      });
  };
  useEffect(() => {
    if (tab !== "attachments" || (attachments && attachments.version === annotationVersion)) return;
    attLoading.current?.abort();
    attLoading.current = null;
    setAttOpen(null);
    loadAttachments(false);
  }, [tab, annotationVersion]);
  useEffect(() => () => attLoading.current?.abort(), []);

  /** Loads the window of the history that `page` names and focuses the message `pick` chooses (jump to a day, oldest message). */
  const jumpTo = (page: { offset?: number; at?: number }, pick: (d: MessagesPage) => number) => {
    setFailed(null);
    setDayMissed(false);
    loading.current?.abort();
    const ac = new AbortController();
    loading.current = ac;
    const version = annotationVersion;
    api
      .messages(threadKey, { ...page, limit: STEP }, ac.signal)
      .then((d) => {
        if (ac.signal.aborted) return;
        const i = pick(d);
        setDayMissed(page.at !== undefined && i < 0);
        setTab("history");
        setFocus(i);
        jump.current = i >= 0;
        dataVersion.current = version;
        setData({ key: threadKey, focusId, start: d.offset, messages: d.messages, total: d.total, hasMore: d.hasMore });
      })
      .catch((e: Error) => {
        if (!ac.signal.aborted) setFailed({ message: e.message, retry: () => latest.current.jumpTo(page, pick) });
      })
      .finally(() => {
        if (loading.current === ac) loading.current = null;
      });
  };
  const jumpToOldest = () => {
    const total = data?.total ?? thread?.messageCount ?? 0;
    jumpTo({ offset: Math.max(0, total - STEP) }, (d) => d.messages.length - 1);
  };
  /** `day`: "YYYY-MM-DD" of a date field, as a day in the display zone. */
  const jumpToDay = (day: string) => {
    const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(day);
    if (!m) return;
    jumpTo({ at: zonedToUtc(Number(m[1]), Number(m[2]), Number(m[3])) }, (d) => d.messages.findIndex((x) => x.id === d.focus));
  };

  /** Append the next page; at most one request runs at a time. */
  const loadMore = () => {
    if (!data?.hasMore || loading.current) return;
    setFailed(null);
    const ac = new AbortController();
    loading.current = ac;
    const n = data.messages.length;
    api
      .messages(threadKey, { offset: data.start + n, limit: STEP }, ac.signal)
      .then((d) => {
        if (ac.signal.aborted) return;
        vw.pinFromDom();
        setData((cur) => (cur && cur.key === threadKey && cur.messages.length === n ? { ...cur, messages: [...cur.messages, ...d.messages], total: d.total, hasMore: d.hasMore } : cur));
      })
      .catch((e: Error) => {
        if (!ac.signal.aborted) setFailed({ message: e.message, retry: () => latest.current.loadMore() });
      })
      .finally(() => {
        if (loading.current === ac) loading.current = null;
      });
  };

  /** Prepend the newer messages before the loaded window (opened around a message). */
  const loadNewer = () => {
    if (!data || data.start === 0 || loading.current) return;
    setFailed(null);
    const ac = new AbortController();
    loading.current = ac;
    const { start } = data;
    const from = Math.max(0, start - STEP);
    api
      .messages(threadKey, { offset: from, limit: start - from }, ac.signal)
      .then((d) => {
        if (ac.signal.aborted) return;
        anchor.current = body.current?.scrollHeight ?? null;
        vw.pinFromDom();
        setFocus((f) => (f >= 0 ? f + d.messages.length : f));
        setData((cur) => (cur && cur.key === threadKey && cur.start === start ? { ...cur, start: from, messages: [...d.messages, ...cur.messages], total: d.total } : cur));
      })
      .catch((e: Error) => {
        if (!ac.signal.aborted) setFailed({ message: e.message, retry: () => latest.current.loadNewer() });
      })
      .finally(() => {
        if (loading.current === ac) loading.current = null;
      });
  };

  /** The functions of the last render, for a retry from an older message. */
  const latest = useRef({ loadAttachments, jumpTo, loadMore, loadNewer });
  latest.current = { loadAttachments, jumpTo, loadMore, loadNewer };

  const step = (d: number) => {
    const n = data?.messages.length ?? 0;
    const next = Math.min(n - 1, Math.max(0, focus + d));
    setFocus(next);
    if (next >= n - 50) loadMore();
    if (next <= 50) loadNewer();
    if (virtual) vw.reveal(next, "nearest");
    else body.current?.querySelector<HTMLElement>(`[data-index="${next}"]`)?.scrollIntoView({ block: "nearest", behavior: "smooth" });
  };
  const focused = focus >= 0 ? data?.messages[focus] : undefined;

  const chat = thread ? meta.descriptions.find((d) => d.id === thread.descriptionId)?.views?.chat : undefined;
  const tagMarks = useMemo(() => new Map(tags.map((tag) => [tag.id, tag])), [tags]);
  // Day separators, direction, sender and text: once per loaded window, not on every click on a bubble.
  const history = useMemo(
    () =>
      (data?.messages ?? []).map((m): HistoryItem => ({
        m,
        day: m.ts === null || m.ts === undefined ? "" : formatDayLong(m.ts),
        direction: chat?.direction ? messageDirection(m.data[chat.direction]) : "unknown",
        sender: chat ? str(m.data[chat.sender]) : "",
        text: chat ? str(m.data[chat.body]) : ""
      })),
    [data, chat]
  );
  // Long histories are windowed: only the bubbles near the viewport are rendered (VIRTUAL_MIN).
  // Opened at a message with more pages around it: windowed from the start, so the jump to the
  // message and the pages that follow keep it in place (no switch of mode while paging).
  // The same after a jump to a day or to the oldest message (the window then starts later).
  const virtual = tab === "history" && (history.length > VIRTUAL_MIN || (!!data && (data.start > 0 || (focusId !== undefined && data.hasMore))));
  const heightsReset = useMemo(() => ({}), [showTranslations, enrichment, tagMarks]);
  const vw = useVirtualHistory({
    active: virtual,
    items: history,
    keyOf: historyKey,
    variantOf: (i) => (isNewDay(history, i) ? 2 : 0) + (isNewRun(history, i) ? 1 : 0),
    estimate: (i) => estimateHeight(history, i),
    scroller: body,
    content: conversation,
    resetKey: heightsReset
  });

  useLayoutEffect(() => {
    const el = body.current;
    if (!el || !data) return;
    if (anchor.current !== null) {
      // Windowed: the pin keeps the visible messages in place (see `useVirtualHistory`).
      if (!virtual) el.scrollTop += el.scrollHeight - anchor.current;
      anchor.current = null;
    }
    if (jump.current && tab === "history") {
      jump.current = false;
      if (virtual) vw.reveal(focus, "center");
      else el.querySelector<HTMLElement>(`[data-index="${focus}"]`)?.scrollIntoView({ block: "center" });
    }
  }, [data, tab]);


  if (error && (!thread || !data)) {
    return (
      <div className="message-viewer">
        <div className="viewer-stack">
          <div className="viewer-card" role="alert">
            <h3>{t("Could not load conversation")}</h3>
            <p>{error}</p>
            <button type="button" className="ui-button ui-button--tonal" onClick={() => (setError(null), setAttempt((n) => n + 1))}>
              {t("Try again")}
            </button>
          </div>
        </div>
      </div>
    );
  }
  if (!thread) return <div className="message-viewer" />;
  const desc = meta.descriptions.find((d) => d.id === thread.descriptionId);
  const target = `t:${thread.key}`;
  // The full number from the server; the participants line itself is shortened (50 names per field).
  const participants = thread.participantCount ?? (thread.participants ?? "").split(",").filter((p) => p.trim()).length;
  const readable = readableAddress(thread.thread);

  return (
    <div className="message-viewer">
      <div className="message-viewer__header">
        <div className="message-viewer__identity">
          {/* Readable title; the address as stored stays next to it (and is what filters and exports use). */}
          <strong title={thread.thread}>{readable ?? (thread.thread || t("(no conversation)"))}</strong>
          <span className="message-viewer__participants">
            <span className="message-viewer__app">{desc?.title ?? thread.descriptionId}</span>
            {participants > 1 ? <span>{tn(participants, "1 participant", "{n} participants")}</span> : null}
            {readable ? <code className="message-viewer__address" title={t("Address as stored in the source")}>{thread.thread}</code> : null}
          </span>
        </div>
        <div className="viewer-frame__bar">
          <div className="viewer-frame__bar-start">
            <div className="viewer-frame__nav" role="group" aria-label={t("Browse messages")}>
              <button type="button" className="viewer-frame__action-button" title={t("Previous message")} aria-label={t("Previous message")} onClick={() => step(-1)}>
                <PrevIcon />
              </button>
              <button type="button" className="viewer-frame__action-button" title={t("Next message")} aria-label={t("Next message")} onClick={() => step(1)}>
                <NextIcon />
              </button>
            </div>
            {/* Long conversations: straight to a day or to the first message instead of scrolling page by page. */}
            <input
              type="date"
              className="message-viewer__day"
              title={t("Go to the first message on or after this day")}
              aria-label={t("Go to the first message on or after this day")}
              onChange={(e) => jumpToDay((e.target as HTMLInputElement).value)}
            />
            <button type="button" className="ui-button ui-button--tonal ui-button--sm" title={t("Go to the oldest message of the conversation")} onClick={jumpToOldest}>
              {t("Oldest")}
            </button>
          </div>
          <div className="message-viewer__header-actions">
            <AnnotationTrigger kind="tag" count={thread.tags.length} comments={thread.comments} onClick={(el) => setAnnotating({ kind: "tag", targets: [target], anchor: el.getBoundingClientRect(), currentTags: thread.tags })} />
          </div>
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
      <div className="wb-origin-strip">
        <OriginBlock path={thread.path} sourceSha256={thread.sourceSha256} d={desc} />
      </div>
      <div className="message-viewer__tabs" role="tablist" aria-label={t("Viewer tabs")}>
        {(
          [
            ["history", `${t("History")} ${formatCount(data?.total ?? thread.messageCount)}`],
            ["attachments", t("Attachments ({n})", { n: thread.attachmentCount })],
            ...(focused ? ([["record", t("Record")]] as const) : []),
            ["raw", t("Raw data")]
          ] as const
        ).map(([k, label]) => (
          <button key={k} type="button" role="tab" aria-selected={tab === k} className={tab === k ? "message-viewer__tab message-viewer__tab--active" : "message-viewer__tab"} onClick={() => setTab(k)}>
            {label}
          </button>
        ))}
      </div>
      <div
        className="message-viewer__body"
        role="tabpanel"
        ref={body}
        onScroll={(e) => {
          const el = e.currentTarget;
          if (tab === "history") vw.onScroll();
          if (tab === "history" && el.scrollTop < 400) loadNewer();
          if (el.scrollTop + el.clientHeight <= el.scrollHeight - 800) return;
          // Only the history and the attachment grid grow when scrolled; the raw data shows one message.
          if (tab === "attachments" && attOpen === null) loadAttachments(true);
          else if (tab === "history") loadMore();
        }}
      >
        {failed ? (
          <div className="message-viewer__failed" role="alert">
            <span>
              {t("Could not load the data.")} {failed.message}
            </span>
            <button type="button" className="ui-button ui-button--tonal ui-button--sm" onClick={failed.retry}>
              {t("Try again")}
            </button>
          </div>
        ) : dayMissed ? (
          <div className="message-viewer__failed" role="status">
            <span>{t("No message on or after the chosen day.")}</span>
            <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setDayMissed(false)}>
              {t("Close")}
            </button>
          </div>
        ) : null}
        {tab === "record" && focused ? (
          <FocusedRecord id={focused.id} />
        ) : tab === "raw" ? (
          // The conversation and the selected message only: all loaded messages as one block grew
          // to megabytes in long conversations.
          <>
            {focused ? null : <p className="reports-hint" role="status">{t("Select a message in the history to see its raw data here.")}</p>}
            <pre className="json-preview">{JSON.stringify({ thread, message: focused ? { id: focused.id, sourceRef: focused.sourceRef, data: focused.data } : undefined }, null, 2)}</pre>
          </>
        ) : tab === "attachments" ? (
          <div className="viewer-stack">
            {!attachments ? (
              failed ? null : <Busy variant="inline" label={t("loading …")} />
            ) : attachments.items.length === 0 ? (
              <div className="viewer-card">
                <h3>{t("Attachments")}</h3>
                <p>{t("No attachments found in the selected conversation.")}</p>
              </div>
            ) : attOpen !== null && attachments.items[attOpen] ? (
              // One attachment full size (original); the grid shows thumbnails only.
              <figure className="message-attachments-grid__card">
                <button type="button" className="ui-button ui-button--tonal ui-button--sm" onClick={() => setAttOpen(null)}>
                  {t("Back")}
                </button>
                <MediaStage m={attachments.items[attOpen]} />
                <figcaption>
                  <strong title={attachments.items[attOpen].path ?? ""}>{attachments.items[attOpen].path ?? attachments.items[attOpen].field}</strong>
                  <span title={attachments.items[attOpen].sha256}>
                    {formatTime(attachments.items[attOpen].ts)} · {shortHash(attachments.items[attOpen].sha256)}
                  </span>
                </figcaption>
              </figure>
            ) : (
              <>
                <div className="viewer-card viewer-card--soft">
                  <strong>{t("Attachments")}</strong>
                  <span>{tn(thread.attachmentCount, "1 attachment", "{n} attachments")}</span>
                </div>
                <div className="message-attachments-grid">
                  {attachments.items.map((a, i) => (
                    <figure key={`${a.artifactId}-${a.sha256}-${i}`} className="message-attachments-grid__card">
                      <button type="button" className="message-attachments-grid__open" title={a.path ?? a.sha256} onClick={() => setAttOpen(i)}>
                        <MediaThumb m={a} title={a.path ?? a.sha256} className="message-attachments-grid__thumbnail" />
                      </button>
                      <figcaption>
                        <strong title={a.path ?? ""}>{a.path ?? a.field}</strong>
                        <span title={a.sha256}>
                          {formatTime(a.ts)} · {shortHash(a.sha256)}
                        </span>
                      </figcaption>
                    </figure>
                  ))}
                </div>
                {attachments.hasMore && !failed ? <Busy variant="inline" label={t("loading …")} /> : null}
              </>
            )}
          </div>
        ) : (
          <div
            // Opened from a record list: the neighbours of the message stand back until the pointer or the arrow keys reach them.
            className={`message-viewer__conversation${focusId !== undefined && focus >= 0 ? " message-viewer__conversation--context" : ""}${virtual ? " message-viewer__conversation--virtual" : ""}`}
            ref={conversation}
            tabIndex={focusId !== undefined ? 0 : undefined}
            onKeyDown={
              focusId !== undefined
                ? (e) => {
                    if (e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
                    e.preventDefault();
                    step(e.key === "ArrowUp" ? -1 : 1);
                  }
                : undefined
            }
          >
            {virtual ? <div aria-hidden="true" style={{ height: vw.padTop }} /> : null}
            {history.slice(vw.start, vw.end).map((h, k) => {
              const i = vw.start + k;
              const newDay = isNewDay(history, i);
              const newRun = isNewRun(history, i);
              const tl = showTranslations && chat ? enrichment?.translations[h.m.recordKey]?.[chat.body] : undefined;
              return (
                <Bubble
                  key={h.m.id}
                  h={h}
                  index={i}
                  newDay={newDay}
                  newRun={newRun}
                  focused={i === focus}
                  tabStop={i === focus || (focus < 0 && i === 0)}
                  translation={tl}
                  transcripts={enrichment?.transcripts}
                  tagMarks={tagMarks}
                  onFocus={setFocus}
                  setAnnotating={setAnnotating}
                />
              );
            })}
            {virtual ? <div aria-hidden="true" style={{ height: vw.padBottom }} /> : null}
          </div>
        )}
      </div>
    </div>
  );
}

/** Conversation key (`<description>|<thread>`) of a chat message; null if the record is not part of a chat view. */
export function chatThreadKey(row: ArtifactRow | undefined, meta: ReturnType<typeof useApp>["meta"]): string | null {
  if (!row) return null;
  const chat = meta.descriptions.find((d) => d.id === row.descriptionId)?.views?.chat;
  if (!chat) return null;
  const v = row.data[chat.thread];
  // Like `coalesce(CAST(json_extract(data, thread) AS TEXT), '')` on the server.
  const thread = v === null || v === undefined ? "" : typeof v === "string" ? v : typeof v === "boolean" ? (v ? "1" : "0") : typeof v === "number" ? String(v) : JSON.stringify(v);
  return thread ? `${row.descriptionId}|${thread}` : null;
}

/**
 * Viewer for a record from a list: chat messages open in the bubble view of their conversation,
 * scrolled to the message; everything else (or a message not found in its conversation) in the record viewer.
 */
export function ListRecordViewer({ id, row, onPrev, onNext, onCollapse, position }: { id: number; row: ArtifactRow | undefined; onPrev?: () => void; onNext?: () => void; onCollapse: () => void; position?: { index: number; total: number } }) {
  const { meta } = useApp();
  const key = row?.id === id ? chatThreadKey(row, meta) : null;
  const [missing, setMissing] = useState<number | null>(null);
  if (key && missing !== id) return <ThreadViewer key={key} threadKey={key} focusId={id} onCollapse={onCollapse} onMissing={() => setMissing(id)} />;
  return <RecordViewer id={id} row={row?.id === id ? row : undefined} onPrev={onPrev} onNext={onNext} onCollapse={onCollapse} position={position} />;
}

type ThreadPage = Awaited<ReturnType<typeof api.threads>>;

/** CSV cell as the server writes it (`csv_escape`): formula prefixes (= + - @ Tab CR) get a ',
 *  plain numbers stay; quoted where needed. */
function csvCell(raw: string): string {
  const v = raw.trim();
  const number = /^[0-9+\-.eE]+$/.test(v) && !Number.isNaN(Number(v));
  const s = /^[=+\-@\t\r]/.test(raw) && !number ? `'${raw}` : raw;
  return /[;"\n\r]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}

/** Rows of the conversation list fetched per request for the export. */
const EXPORT_PAGE = 2000;

function Conversations({ onTab, descriptions }: { onTab: (t: ChatTab) => void; descriptions: string }) {
  const { baseQuery, annotationVersion, meta, nav, setAnnotating, toast, noteRecordOpened } = useApp();
  const [exporting, setExporting] = useState(false);
  const blurEntry = useBlurMenuEntry();
  const [sort, setSort] = useState<Sort>(null);
  const [filters, setFilters] = useState<Record<string, string>>({});
  const [showFilters, setShowFilters] = useState(false);
  const [range, setRange] = useState<Range>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [collapsed, setCollapsed] = useState(false);
  const [hidden, setHidden] = useState<Set<string>>(new Set());
  const titleOf = (d: string) => meta.descriptions.find((x) => x.id === d)?.title ?? d;
  const allColumns = useMemo(() => threadColumns(titleOf), [meta]);

  const query = useMemo(
    () => ({ ...baseQuery, descriptions, sort: sort ? `${sort.key}.${sort.dir}` : undefined, from: range?.from, to: range?.to, ...columnFilterQuery(filters, new Set(["lastActivity"])) }),
    [baseQuery, descriptions, sort, range, filters]
  );
  const { rows, total, loadMore, first, loading, error, retry } = usePaged<ThreadRow, ThreadPage>((q, signal) => api.threads(q, signal), query, annotationVersion);
  const all = first?.all ?? 0;
  const messages = first?.messages ?? 0;
  const hist: Histogram | null = first?.histogram ?? null;

  // Stable between renders: the table measures its rows again whenever `columns` changes.
  const columns = useMemo(() => allColumns.filter((c) => !hidden.has(c.key)), [allColumns, hidden]);
  const selectedIndex = selected === null ? -1 : rows.findIndex((r) => r.key === selected);
  const selectedRow = selectedIndex >= 0 ? rows[selectedIndex] : undefined;
  // The neighbours of the opened conversation load in the background once it is shown: stepping
  // through the list with the arrow keys then opens them without waiting.
  const prevKey = selectedIndex > 0 ? rows[selectedIndex - 1]!.key : null;
  const nextKey = selectedIndex >= 0 && selectedIndex < rows.length - 1 ? rows[selectedIndex + 1]!.key : null;
  useEffect(() => {
    if (selected === null || api.mode !== "server") return;
    const timer = window.setTimeout(() => {
      for (const k of [nextKey, prevKey]) if (k) prefetchThread(k, annotationVersion);
    }, 400);
    return () => window.clearTimeout(timer);
  }, [selected, prevKey, nextKey, annotationVersion]);
  /** The conversation list as filtered and sorted, with the visible columns; times in UTC. */
  const exportThreads = async () => {
    setExporting(true);
    try {
      const all: ThreadRow[] = [];
      for (let offset = 0; ; offset += EXPORT_PAGE) {
        const page = await api.threads({ ...query, offset, limit: EXPORT_PAGE });
        all.push(...page.rows);
        if (page.rows.length < EXPORT_PAGE || (page.total >= 0 && all.length >= page.total)) break;
      }
      const head = columns.map((c) => csvCell(c.key === "lastActivity" ? `${c.label} (UTC)` : c.label)).join(";");
      const lines = all.map((r) => columns.map((c) => csvCell(c.key === "lastActivity" ? isoTime(r.lastActivity) : c.key === "title" ? r.thread : c.value(r))).join(";"));
      download("conversations.csv", "﻿" + [head, ...lines].join("\r\n") + "\r\n", "text/csv;charset=utf-8");
    } catch (e) {
      toast((e as Error).message);
    } finally {
      setExporting(false);
    }
  };
  const own = columnFilterTexts(filters, allColumns, range);
  const clearOwn = () => {
    setFilters({});
    setRange(null);
  };
  // After a failed load nothing is known: "–", never "0".
  const count = (n: number) => (error ? "–" : formatCount(n));
  const main = (
    <>
      <Sparkline hist={hist} label={t("{shown} of {total} chats", { shown: count(total), total: count(all) })} range={range} onRange={setRange} />
      <WorkspaceToolbar where={<span className="workspace-toolbar__pill">{scopeLabel(meta)}</span>} what={t("{threads} conversations · {messages} messages", { threads: count(total), messages: count(messages) })}>
        <FilterToggle on={showFilters} active={own.length} onToggle={() => setShowFilters(!showFilters)} />
        <ColumnMenu
          columns={allColumns.map((c) => ({ key: c.key, label: c.label, visible: !hidden.has(c.key) }))}
          changed={hidden.size > 0}
          onReset={() => setHidden(new Set())}
          onToggle={(k) => {
            const next = new Set(hidden);
            if (next.has(k)) next.delete(k);
            else {
              next.add(k);
              // A hidden column does not keep filtering and sorting invisibly.
              setFilters((f) => {
                if (!(k in f)) return f;
                const { [k]: _gone, ...rest } = f;
                return rest;
              });
              if (sort?.key === k) setSort(null);
            }
            setHidden(next);
          }}
        />
        {exporting ? (
          <Spinner size="sm" />
        ) : (
          <ExportMenu
            label={t("Export all filtered conversations")}
            onExport={() => void exportThreads()}
            extra={
              selected !== null
                ? [
                    {
                      label: t("Messages of the opened conversation as CSV"),
                      onSelect: () =>
                        void api
                          .downloadCsv(
                            { ...baseQuery, thread: selected },
                            columnsFor(nav, meta).map((c) => ({ key: c.key, label: c.label }))
                          )
                          .catch((e: Error) => toast(e.message))
                    }
                  ]
                : []
            }
          />
        )}
        <MoreMenu entries={[{ kind: "heading", label: t("Show") }, blurEntry, { kind: "heading", label: t("Columns") }, { kind: "item", label: t("Reset columns"), disabled: hidden.size === 0, onSelect: () => setHidden(new Set()) }]} />
      </WorkspaceToolbar>
      <div className="analysis-stage wb-stage">
        <div className="wb-stage__main">
          {error && !loading ? <LoadError message={error} onRetry={retry} /> : null}
          <DataTable
            rows={rows}
            total={total}
            loading={loading}
            noHits={error ? null : <NoHits title={t("No conversations match.")} own={own} onClearOwn={clearOwn} />}
            columns={columns}
            rowKey={(r) => r.key}
            selectedKey={selected}
            onSelect={(r) => {
              setSelected(r.key);
              setCollapsed(false);
              noteRecordOpened();
            }}
            sort={sort}
            onSort={setSort}
            filters={filters}
            onFilter={(k, v) => setFilters((f) => ({ ...f, [k]: v }))}
            showFilters={showFilters}
            onNeedMore={loadMore}
            annotations={{
              tagCount: (r) => r.tags.length,
              commentCount: (r) => r.comments,
              onTag: (r, el) => setAnnotating({ kind: "tag", targets: [`t:${r.key}`], anchor: el.getBoundingClientRect(), currentTags: r.tags })
            }}
          />
        </div>
      </div>
    </>
  );
  return (
    <ViewerLayout
      main={
        <MessagesTabs active="threads" onTab={onTab}>
          {main}
        </MessagesTabs>
      }
      viewer={selected !== null ? <ThreadViewer key={selected} threadKey={selected} seed={selectedRow} onCollapse={() => setCollapsed(true)} /> : null}
      collapsed={collapsed || selected === null}
      empty={selected === null}
      onCollapsed={setCollapsed}
    />
  );
}

function MessagesList({ onTab }: { onTab: (t: ChatTab) => void }) {
  const listColumn = useListColumn();
  const { nav, meta, baseQuery, annotationVersion, countVersion, setAnnotating, toast, noteRecordOpened } = useApp();
  const [sort, setSort] = useState<Sort>(null);
  const [filters, setFilters] = useState<Record<string, string>>({});
  const [showFilters, setShowFilters] = useState(false);
  const [range, setRange] = useState<Range>(null);
  const [selected, setSelected] = useState<number | null>(null);
  const [collapsed, setCollapsed] = useState(false);
  const columns = useMemo(() => columnsFor(nav, meta), [nav, meta]);
  const dateKeys = useMemo(() => new Set(columns.filter((c) => c.date).map((c) => c.key)), [columns]);
  // Different category, different columns: sorting and column filters of the previous one no longer apply.
  const navKey = `${nav.group}/${nav.category}/${nav.app ?? ""}/${nav.description}`;
  const lastNav = useRef(navKey);
  useEffect(() => {
    if (lastNav.current === navKey) return;
    lastNav.current = navKey;
    setSort(null);
    setFilters({});
    setRange(null);
    setSelected(null);
  }, [navKey]);
  const query = useMemo(
    () => ({ ...baseQuery, ...navQuery(nav, meta), sort: sort ? `${sort.key}.${sort.dir}` : undefined, from: range?.from, to: range?.to, ...columnFilterQuery(filters, dateKeys) }),
    [baseQuery, nav, meta, sort, range, filters, dateKeys]
  );
  const { rows, total, loadMore, loading, error, retry } = useRecords(query, annotationVersion);
  // Without sorting: it does not change the histogram and must not reload it.
  const hist = useHistogram({ ...query, from: undefined, to: undefined, sort: undefined }, countVersion);
  const index = rows.findIndex((r) => r.id === selected);
  // Stable between renders: the table measures its rows again whenever `columns` changes.
  const tableColumns = useMemo(() => [...(listColumn ? [listColumn] : []), ...columns.map((c) => ({ ...c, filterPlaceholder: c.date ? t("DD.MM.YYYY") : undefined }))], [listColumn, columns]);
  const own = columnFilterTexts(filters, columns, range);
  const clearOwn = () => {
    setFilters({});
    setRange(null);
  };
  // After a failed load nothing is known: "–", never "0".
  const count = (n: number) => (error ? "–" : formatCount(n));
  const main = (
    <>
      <Sparkline hist={hist} label={t("{shown} of {total} messages", { shown: count(rows.length), total: count(total) })} range={range} onRange={setRange} />
      <WorkspaceToolbar where={<span className="workspace-toolbar__pill">{scopeLabel(meta)}</span>} what={tn(total, "{n} message", "{n} messages", { n: count(total) })}>
        <FilterToggle on={showFilters} active={own.length} onToggle={() => setShowFilters(!showFilters)} />
        <ExportMenu onExport={() => api.downloadCsv(query, columns.map((c) => ({ key: c.key, label: c.label }))).catch((e: Error) => toast(e.message))} />
      </WorkspaceToolbar>
      <div className="analysis-stage wb-stage">
        <div className="wb-stage__main">
          {error && !loading ? <LoadError message={error} onRetry={retry} /> : null}
          <DataTable
            rows={rows}
            total={total}
            loading={loading}
            noHits={error ? null : <NoHits own={own} onClearOwn={clearOwn} />}
            columns={tableColumns}
            rowKey={(r) => String(r.id)}
            rowMark={deletedRowMark}
            selectedKey={selected === null ? null : String(selected)}
            onSelect={(r) => {
              setSelected(r.id);
              setCollapsed(false);
              noteRecordOpened();
              setUrlRecord(r.recordKey || null);
            }}
            sort={sort}
            onSort={setSort}
            filters={filters}
            onFilter={(k, v) => setFilters((f) => ({ ...f, [k]: v }))}
            showFilters={showFilters}
            onNeedMore={loadMore}
            annotations={{
              tagCount: (r) => r.tags.length,
              commentCount: (r) => r.comments,
              onTag: (r, el) => setAnnotating({ kind: "tag", targets: [recordTarget(r)], anchor: el.getBoundingClientRect(), currentTags: r.tags })
            }}
          />
        </div>
      </div>
    </>
  );
  return (
    <ViewerLayout
      main={
        <MessagesTabs active="messages" onTab={onTab}>
          {main}
        </MessagesTabs>
      }
      viewer={
        selected !== null ? (
          <ListRecordViewer
            id={selected}
            row={index >= 0 ? rows[index] : undefined}
            onPrev={index > 0 ? () => setSelected(rows[index - 1].id) : undefined}
            onNext={index >= 0 && index < rows.length - 1 ? () => setSelected(rows[index + 1].id) : undefined}
            onCollapse={() => setCollapsed(true)}
          />
        ) : null
      }
      collapsed={collapsed || selected === null}
      empty={selected === null}
      onCollapsed={setCollapsed}
    />
  );
}

type ChatTab = "threads" | "messages";

function MessagesTabs({ active, onTab, children }: { active: ChatTab; onTab: (t: ChatTab) => void; children: ReactNode }) {
  return (
    <>
      <div className="messages-view-switch" role="tablist" aria-label={t("Chat display")}>
        {(
          [
            ["threads", t("Conversation view")],
            ["messages", t("Message view")]
          ] as const
        ).map(([k, label]) => (
          <button key={k} type="button" role="tab" aria-selected={active === k} className={active === k ? "messages-view-switch__tab messages-view-switch__tab--active" : "messages-view-switch__tab"} onClick={() => onTab(k)}>
            {label}
          </button>
        ))}
      </div>
      {children}
    </>
  );
}

/** Chats: description files with `views.chat`; conversation = value of the thread field. */
export function ChatsView() {
  const { nav, meta } = useApp();
  const [tab, setTab] = useState<ChatTab>("threads");
  const descriptions = descriptionsFor(nav, meta)
    .filter((d) => d.views?.chat)
    .map((d) => d.id)
    .join(",");
  return tab === "threads" ? <Conversations onTab={setTab} descriptions={descriptions} /> : <MessagesList onTab={setTab} />;
}
