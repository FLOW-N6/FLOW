import { Spinner } from "../components/Busy";
import { tagLabel } from "../components/Annotations";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { api, type Activity, type Report, type ReportDisplay, type TagRun } from "../adapter";
import { runState, runSummary, UndoRunButton } from "../components/QueryTag";
import { download } from "../geo";
import { streamDownload } from "../download";
import { formatCount, formatTime, isoTime, shortHash } from "../format";
import { DownloadSmall, TrashIcon } from "../icons";
import { useApp } from "../state";
import { t, tn } from "../i18n";
import { reportLabels } from "../i18n/report";

const ACTION: Record<string, () => string> = {
  "tag.create": () => t("Tag created"),
  "tag.delete": () => t("Tag deleted"),
  "tag.rename": () => t("Tag renamed"),
  "tag.recolor": () => t("Tag recoloured"),
  "tag.set": () => t("Tag set"),
  "tag.unset": () => t("Tag removed"),
  "tag.query.start": () => t("All hits: tagging started"),
  "tag.query.end": () => t("All hits: tagging finished"),
  "tag.query.undo.start": () => t("All hits: undo started"),
  "tag.query.undo.end": () => t("All hits: undo finished"),
  "note.add": () => t("Comment"),
  "note.delete": () => t("Comment deleted"),
  "bookmark.set": () => t("Bookmark set"),
  "bookmark.unset": () => t("Bookmark removed"),
  "report.create": () => t("Report created"),
  "report.delete": () => t("Report deleted"),
  "list.create": () => t("List created"),
  "list.update": () => t("List changed"),
  "list.entries": () => t("List entries replaced"),
  "list.delete": () => t("List deleted"),
  "export.csv": () => t("CSV export"),
  "export.jsonl": () => t("JSONL export"),
  "export.parquet": () => t("Parquet export"),
  "export.case": () => t("CASE/UCO export"),
  "export.html": () => t("HTML export"),
  "relation.label": () => t("Relation: label"),
  "relation.note": () => t("Relation: note"),
  "relation.pin": () => t("Relation: pinned"),
  "relation.unpin": () => t("Relation: unpinned"),
  "relation.exclude": () => t("Relation: excluded"),
  "relation.include": () => t("Relation: included again"),
  "relation.merge": () => t("Relation: merged"),
  "relation.detach": () => t("Relation: detached"),
  "relation.unmerge": () => t("Relation: merge undone"),
  "relation.hide": () => t("Relation: connection hidden"),
  "relation.unhide": () => t("Relation: connection shown"),
  "verify.start": () => t("Verification started"),
  "verify.result": () => t("Verification result"),
  "verify.cancel": () => t("Verification cancelled"),
  "tag.migrate.drop": () => t("Duplicate tag dropped (migration)"),
  "bookmark.migrate.drop": () => t("Duplicate bookmark dropped (migration)"),
  "note.migrate": () => t("Comments assigned to a tag (migration)"),
  "bookmark.migrate": () => t("Bookmarks moved into a tag (migration)"),
  "relation.migrate.drop": () => t("Duplicate relation curation dropped (migration)"),
  "key.migrate": () => t("Annotations moved to the new record key (re-processed case)"),
  "key.migrate.kept": () => t("Annotations kept on their record key, content changed (re-processed case)"),
  "key.migrate.unmatched": () => t("Record not found in the re-processed case; annotations stay"),
  "key.migrate.summary": () => t("Record keys of the re-processed case checked"),
  "verification.start": () => t("Device verification started"),
  "verification.done": () => t("Device verification completed"),
  "verification.not_possible": () => t("Device verification not possible"),
  "verification.export": () => t("Device verification handed over"),
  "agent.ask": () => t("Agent search: question"),
  "agent.consent": () => t("Agent search: consent to the model service"),
  "agent.delete": () => t("Agent search: conversation deleted"),
  "agent.share": () => t("Agent search: conversation shared"),
  "agent.unshare": () => t("Agent search: sharing withdrawn"),
  "ai.consent": () => t("AI services: consent to the service"),
  "ai.enrich": () => t("Transcription and translation started"),
  "ai.embed": () => t("Search by meaning: index created"),
  "ai.clear": () => t("AI results deleted"),
  "case.open": () => t("Case opened"),
  "case.replace": () => t("Case file replaced by a new run"),
  "fall.create": () => t("Case with exhibits created"),
  "fall.case_node": () => t("Case node changed"),
  "fall.wrap": () => t("Case file taken over as the first exhibit"),
  "fall.exhibit.add": () => t("Exhibit added"),
  "fall.exhibit.remove": () => t("Exhibit removed"),
  "contrib.supplement.add": () => t("Supplement source added"),
  "contrib.supplement.reject": () => t("Supplement source rejected"),
  "contrib.verification.apply": () => t("Verification results applied"),
  "merge.import": () => t("Annotations taken over from another sidecar")
};

/** One entry of the log. */
function LogEntry({ a, children }: { a: Activity; children?: ReactNode }) {
  return (
    <li className="lr-log__item">
      <div className="lr-log__top">
        <strong>{ACTION[a.action]?.() ?? a.action}</strong>
        <span className="list-match__muted">{a.author}</span>
      </div>
      {a.detail || a.target ? (
        <div className="lr-log__detail">
          {a.detail}
          {a.target ? (
            <span className="list-match__muted" title={a.target}>
              {a.detail ? " · " : ""}
              {a.target.length > 40 ? `${a.target.slice(0, 39)}…` : a.target}
            </span>
          ) : null}
        </div>
      ) : null}
      <div className="lr-log__time">{formatTime(a.at)}</div>
      {children}
    </li>
  );
}

/** Entries of a run read per page when expanded: a run can have millions. */
const RUN_PAGE = 200;

/** A bulk run as one entry of the log: what it did, by whom, with which filter; its per-record
 *  entries on demand. */
function RunEntry({ a, run }: { a: Activity; run: TagRun }) {
  const { toast, annotationVersion } = useApp();
  const [open, setOpen] = useState(false);
  const [items, setItems] = useState<Activity[]>([]);
  const [more, setMore] = useState(false);
  const [busy, setBusy] = useState(false);
  const load = async (after?: number) => {
    setBusy(true);
    try {
      const r = await api.activityRun!(run.id, after, RUN_PAGE);
      setItems((x) => (after ? [...x, ...r.activity] : r.activity));
      setMore(r.activity.length === RUN_PAGE);
    } catch (e) {
      toast((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  // Expanded entries follow changes (a running run, an undo) like the log itself.
  useEffect(() => {
    if (open) void load();
  }, [open, annotationVersion]);
  const state = runState(run);
  return (
    <li className="lr-log__item lr-log__run" data-testid="activity-run">
      <div className="lr-log__top">
        <strong>{runSummary(run)}</strong>
        <span className="list-match__muted">{a.author}</span>
      </div>
      <div className="lr-log__detail">
        {ACTION[a.action]?.() ?? a.action}
        <span className="list-match__muted" title={run.query}>
          {" · "}
          {t("Filter: {filter}", { filter: run.query.length > 80 ? `${run.query.slice(0, 79)}…` : run.query })}
        </span>
      </div>
      {state ? <div className="lr-log__detail list-match__muted">{state}</div> : null}
      <div className="lr-log__time">
        {formatTime(a.at)}
        {" · "}
        <button type="button" className="reports-link-button" aria-expanded={open} onClick={() => setOpen(!open)}>
          {open ? t("Hide entries") : t("Show entries")}
        </button>{" "}
        <UndoRunButton run={run} />
      </div>
      {open ? (
        <ul className="lr-log__list lr-log__sub">
          {items.map((x) => (
            <LogEntry key={x.id} a={x} />
          ))}
          {busy ? (
            <li className="lr-log__item">
              <Spinner size="sm" />
            </li>
          ) : more ? (
            <li className="lr-log__item">
              <button type="button" className="reports-link-button" onClick={() => void load(items[items.length - 1]?.id)}>
                {t("Load more")}
              </button>
            </li>
          ) : null}
        </ul>
      ) : null}
    </li>
  );
}

/** The latest runs of tagging all hits with their undo state and "Undo". */
function RecentRuns() {
  const { toast, annotationVersion } = useApp();
  const [runs, setRuns] = useState<TagRun[]>([]);
  useEffect(() => {
    if (!api.annotateRuns) return;
    let live = true;
    api
      .annotateRuns(5)
      .then((r) => live && setRuns(r.runs))
      .catch((e: Error) => toast(e.message));
    return () => void (live = false);
  }, [annotationVersion]);
  if (!runs.length) return null;
  return (
    <div className="lr-log__runs" data-testid="recent-runs">
      <h4 className="lr-log__runs-title">{t("Tagging of all hits")}</h4>
      <ul className="lr-log__list">
        {runs.map((r) => (
          <li key={r.id} className="lr-log__item">
            <div className="lr-log__top">
              <strong>{runSummary(r)}</strong>
              <span className="list-match__muted">{r.author}</span>
            </div>
            {runState(r) ? <div className="lr-log__detail list-match__muted">{runState(r)}</div> : null}
            <div className="lr-log__time">
              {formatTime(r.at)} <UndoRunButton run={r} />
            </div>
          </li>
        ))}
      </ul>
    </div>
  );
}

/** Activity log: append-only, in the sidecar; reports and exports with SHA-256. Bulk runs show
 *  as one entry each (their per-record entries on demand). */
function ActivityLog() {
  const { toast, annotationVersion } = useApp();
  const [items, setItems] = useState<Activity[]>([]);
  const [runs, setRuns] = useState<Record<string, TagRun>>({});
  const [more, setMore] = useState(false);
  const [exporting, setExporting] = useState(false);
  // Increases with every reload: "Load older" of an earlier list does not attach to the new one.
  const seq = useRef(0);
  const load = (before?: number) => {
    const s = before ? seq.current : ++seq.current;
    const page = api.activityGrouped ? api.activityGrouped(200, before) : api.activity(200, before).then((r) => ({ ...r, runs: {} as Record<string, TagRun> }));
    return page
      .then((r) => {
        if (s !== seq.current) return;
        setItems((x) => (before ? [...x, ...r.activity] : r.activity));
        setRuns((x) => (before ? { ...x, ...r.runs } : r.runs));
        setMore(r.activity.length === 200);
      })
      .catch((e: Error) => toast(e.message));
  };
  useEffect(() => {
    void load();
  }, [annotationVersion]);
  /** The whole log including every line of bulk runs: streamed by the server where there is
   *  one; otherwise (HTML export) from the pages. */
  const csv = async () => {
    if (api.activityCsvUrl) {
      streamDownload(api.activityCsvUrl());
      return;
    }
    setExporting(true);
    try {
      const all: Activity[] = [];
      let before: number | undefined;
      for (;;) {
        const r = await api.activity(5000, before);
        all.push(...r.activity);
        if (r.activity.length < 5000) break;
        before = r.activity[r.activity.length - 1]!.id;
      }
      const esc = (v: string) => `"${(/^[=+\-@\t\r]/.test(v) ? `'${v}` : v).replace(/"/g, '""')}"`;
      const lines = ["Time (UTC);Author;Action;Target;Detail", ...all.map((a) => [isoTime(a.at), a.author, a.action, a.target ?? "", a.detail ?? ""].map(esc).join(";"))];
      download("activity.csv", "\uFEFF" + lines.join("\r\n") + "\r\n", "text/csv;charset=utf-8");
    } catch (e) {
      toast((e as Error).message);
    } finally {
      setExporting(false);
    }
  };
  const runOf = (a: Activity) => (a.target?.startsWith("run:") ? runs[a.target.slice(4)] : undefined);
  return (
    <section className="lr-log">
      <header className="lr-head lr-head--sub">
        <h3 className="lr-head__title">{t("Activity log")}</h3>
        <span className="lr-head__meta">{formatCount(items.length)}{more ? "+" : ""}</span>
        <span className="lr-head__spacer" />
        <button type="button" className="reports-link-button" disabled={!items.length || exporting} onClick={() => void csv()}>
          {t("As CSV")}
        </button>
      </header>
      <RecentRuns />
      <ul className="lr-log__list">
        {items.map((a) => {
          const run = runOf(a);
          return run ? <RunEntry key={a.id} a={a} run={run} /> : <LogEntry key={a.id} a={a} />;
        })}
      </ul>
      {more ? (
        <button type="button" className="reports-link-button lr-log__more" onClick={() => void load(items[items.length - 1]?.id)}>
          {t("Load older")}
        </button>
      ) : null}
      <p className="reports-hint lr-pad">{t("Who added or produced what and when; append-only, in the sidecar. Reports and exports with SHA-256.")}</p>
    </section>
  );
}

export function ReportsView() {
  const { tags, meta, toast, annotationVersion, zone } = useApp();
  const [chosen, setChosen] = useState<Set<number>>(new Set());
  const [docx, setDocx] = useState(false);
  const [provenance, setProvenance] = useState(true);
  const [comments, setComments] = useState(true);
  const [reports, setReports] = useState<Report[]>([]);
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState<number | null>(null);
  // Presentation per category: communication as a thread, media as thumbnails, otherwise a list.
  const categories = meta.groups.flatMap((g) => g.categories.map((c) => ({ ...c, group: g.label }))).filter((c, i, all) => all.findIndex((x) => x.key === c.key) === i);
  const chatCats = new Set(meta.descriptions.filter((d) => d.views?.chat).map((d) => d.category));
  const mediaCats = new Set(meta.descriptions.filter((d) => d.views?.gallery || d.category === "media").map((d) => d.category));
  const [display, setDisplay] = useState<Record<string, ReportDisplay>>(() =>
    Object.fromEntries([...[...chatCats].map((c) => [c, "chat"]), ...[...mediaCats].filter((c) => !chatCats.has(c)).map((c) => [c, "thumbs"])])
  );
  const [limit, setLimit] = useState(500);

  const reload = () =>
    api
      .reports()
      .then((r) => setReports(r.reports))
      .catch((e: Error) => toast(t("Could not load reports: {error}", { error: e.message })));
  useEffect(() => {
    void reload();
  }, []);

  // Remove deleted tags from the selection: otherwise "n of m selected" would count wrong and the report
  // would get a tag that no longer exists.
  useEffect(() => {
    setChosen((c) => {
      const next = new Set([...c].filter((id) => tags.some((x) => x.id === id)));
      return next.size === c.size ? c : next;
    });
  }, [tags]);

  const toggle = (id: number) => {
    const next = new Set(chosen);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    setChosen(next);
  };

  const create = async () => {
    setBusy(true);
    try {
      const r = await api.createReport([...chosen], docx ? ["pdf", "docx"] : ["pdf"], provenance, { display, limit, comments, ...reportLabels() });
      await reload();
      // Characters no installed font covers print as boxes in the PDF (ADR 0068 addendum).
      toast(
        r.uncoveredChars
          ? t("Report created. Warning: no installed font covers {n} characters ({chars}); they print as boxes in the PDF.", { n: formatCount(r.uncoveredChars), chars: r.uncoveredCodePoints ?? "" })
          : t("Report created.")
      );
    } catch (e) {
      toast(t("Report failed: {error}", { error: (e as Error).message }));
    } finally {
      setBusy(false);
    }
  };

  const items = tags.filter((x) => chosen.has(x.id)).reduce((s, x) => s + x.count, 0);
  const summary =
    chosen.size === 0
      ? t("Select at least one tag.")
      : `${tn(chosen.size, "{n} tag", "{n} tags")} · ${tn(items, "{n} entry", "{n} entries", { n: formatCount(items) })} · ${docx ? "PDF, DOCX" : "PDF"}`;

  // Outline preview: per selected tag the counts per description, as the report counts them (the
  // server reads them from the tag's assignments; the HTML export filters its tree). If the
  // response is missing, the preview shows only the tags.
  const [outline, setOutline] = useState<Record<number, Array<{ descriptionId: string; count: number }>>>({});
  const requested = useRef(new Set<number>());
  /** Increases with every annotation change: answers to older requests carry old counts. */
  const outlineGen = useRef(0);
  useEffect(() => {
    outlineGen.current += 1;
    requested.current.clear();
    setOutline({});
  }, [annotationVersion]);
  useEffect(() => {
    const gen = outlineGen.current;
    for (const id of chosen) {
      if (requested.current.has(id)) continue;
      requested.current.add(id);
      (api.reportOutline ? api.reportOutline(id) : api.tree({ tagMode: "with", tags: String(id) }))
        .then((r) => gen === outlineGen.current && setOutline((o) => ({ ...o, [id]: r.items.filter((x) => x.count > 0) })))
        .catch(() => gen === outlineGen.current && requested.current.delete(id));
    }
  }, [chosen, annotationVersion]);

  const displayLabel = (d: ReportDisplay) => (d === "chat" ? t("Chat history") : d === "thumbs" ? t("Thumbnails") : t("List"));
  /** Sections of a tag as in the report: category by category, in tree order. */
  const sections = (tagId: number) => {
    const counts = new Map<string, number>();
    for (const item of outline[tagId] ?? []) {
      const d = meta.descriptions.find((x) => x.id === item.descriptionId);
      if (d) counts.set(d.category, (counts.get(d.category) ?? 0) + item.count);
    }
    return categories.filter((c) => counts.has(c.key)).map((c) => ({ ...c, count: counts.get(c.key) ?? 0 }));
  };
  const chosenTags = tags.filter((x) => chosen.has(x.id));
  const caseFile = meta.path.split(/[\\/]/).pop() || meta.name;

  return (
    <section className="panel lr-view" aria-label={t("Reports")}>
      <div className="lr-reports">
        <section className="lr-reports__builder" aria-labelledby="reports-new-title">
          <div className="lr-reports__scroll">
            <header className="lr-reports__intro">
              <h3 id="reports-new-title">{t("New report")}</h3>
              <p>{t("Report from tagged records — one section per tag, as PDF and/or DOCX.")}</p>
            </header>
            <section className="lr-step">
              <div className="lr-step__head">
                <span className="lr-step__num">1</span>
                <h4>{t("Tags")}</h4>
                <span className="lr-head__meta">{t("{n} of {total} selected", { n: chosen.size, total: tags.length })}</span>
                <span className="lr-head__spacer" />
                <button type="button" className="reports-link-button" onClick={() => setChosen(chosen.size === tags.length ? new Set() : new Set(tags.map((x) => x.id)))}>
                  {chosen.size === tags.length && tags.length > 0 ? t("Select none") : t("Select all")}
                </button>
              </div>
              <div className="lr-choices">
                {tags.length === 0 ? <p className="reports-hint">{t("No tags in this case yet — tag records in the data view.")}</p> : null}
                {tags.map((x) => (
                  <label key={x.id} className={chosen.has(x.id) ? "lr-choice is-on" : "lr-choice"}>
                    <input type="checkbox" checked={chosen.has(x.id)} onChange={() => toggle(x.id)} />
                    <span className="reports-tag__dot" style={{ background: x.color }} />
                    <span className="lr-choice__label">{tagLabel(x.name)}</span>
                    <span className="lr-choice__count">{formatCount(x.count)}</span>
                  </label>
                ))}
              </div>
            </section>
            <section className="lr-step">
              <div className="lr-step__head">
                <span className="lr-step__num">2</span>
                <h4>{t("Display")}</h4>
              </div>
              <div className="lr-display">
                {categories
                  .filter((c) => meta.descriptions.some((d) => d.category === c.key && d.count > 0))
                  .map((c) => (
                    <label key={c.key} className="lr-display__row">
                      <span>{c.label}</span>
                      <select className="list-match__input list-match__input--inline" value={display[c.key] ?? "list"} onChange={(e) => setDisplay({ ...display, [c.key]: (e.target as HTMLSelectElement).value as ReportDisplay })}>
                        <option value="list">{t("List")}</option>
                        {chatCats.has(c.key) ? <option value="chat">{t("Chat history")}</option> : null}
                        {mediaCats.has(c.key) || chatCats.has(c.key) ? <option value="thumbs">{t("Thumbnails")}</option> : null}
                      </select>
                    </label>
                  ))}
                <label className="lr-display__row">
                  <span>{t("At most per section")}</span>
                  <input className="list-match__input list-match__input--inline" type="number" min={1} max={20000} value={limit} onChange={(e) => setLimit(Math.max(1, Math.min(20000, Number((e.target as HTMLInputElement).value) || 500)))} />
                </label>
              </div>
              <p className="reports-hint">{t("Anything above the limit is listed by count in the report (“… more not in the report”).")}</p>
              <p className="reports-hint">
                {t("One section per tag; within it conversations and records by category › subgroup, in chronological order. Times in UTC.")}
                {/* Reports stay in UTC whatever the display zone (ADR 0062 addendum 2026-11-27). */}
                {zone !== "UTC" ? ` ${t("The display zone {zone} does not apply to reports.", { zone })}` : null}
              </p>
            </section>
            <section className="lr-step">
              <div className="lr-step__head">
                <span className="lr-step__num">3</span>
                <h4>{t("Output")}</h4>
              </div>
              <div className="lr-formats" role="group" aria-label={t("Formats")}>
                <label className="lr-choice is-on">
                  <input type="checkbox" checked disabled />
                  <span className="lr-choice__label">PDF</span>
                </label>
                <label className={docx ? "lr-choice is-on" : "lr-choice"}>
                  <input type="checkbox" checked={docx} onChange={(e) => setDocx(e.currentTarget.checked)} />
                  <span className="lr-choice__label">DOCX</span>
                </label>
              </div>
              <label className="reports-check reports-check--block">
                <input type="checkbox" checked={provenance} onChange={(e) => setProvenance(e.currentTarget.checked)} />
                <span>
                  {t("Include provenance details")}
                  <span className="reports-check__hint">{t("Path in image, SHA-256 of the source file, source reference, record ID and description file (version, SHA-256, seed status).")}</span>
                </span>
              </label>
              <label className="reports-check reports-check--block">
                <input type="checkbox" checked={comments} onChange={(e) => setComments(e.currentTarget.checked)} />
                <span>
                  {t("Include comments")}
                  <span className="reports-check__hint">{t("Comments on the reported tag assignments with author and time (UTC), marked as annotations of the examiner.")}</span>
                </span>
              </label>
            </section>
          </div>
          <footer className="lr-reports__foot">
            <div className="lr-reports__summary" role="status">
              {summary}
            </div>
            <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={chosen.size === 0 || busy} onClick={() => void create()}>
              {busy ? <><Spinner />{t("Creating …")}</> : t("Create report")}
            </button>
          </footer>
        </section>
        <section className="lr-reports__preview" aria-label={t("Outline preview")}>
          <div className="lr-preview__caption">
            {t("Outline preview")} · {t("changes with the selection")}
          </div>
          <div className="lr-paper">
            <div className="lr-paper__mono">
              {caseFile} · SHA-256 {shortHash(meta.caseSha256)}
            </div>
            <div className="lr-paper__title">{t("Report – {case}", { case: caseFile })}</div>
            <div className="lr-paper__muted">
              {meta.author} · {docx ? "PDF, DOCX" : "PDF"}
            </div>
            <hr />
            {chosenTags.length === 0 ? <p className="lr-paper__muted">{t("Select at least one tag.")}</p> : null}
            {chosenTags.map((x, i) => (
              <div key={x.id} className="lr-paper__section">
                <div className="lr-paper__heading">
                  <span>
                    {i + 1} · <span className="reports-tag__dot" style={{ background: x.color }} /> {tagLabel(x.name)}
                  </span>
                  <span className="lr-num">{formatCount(x.count)}</span>
                </div>
                <div className="lr-paper__lines">
                  {sections(x.id).map((c) => (
                    <div key={c.key} className="lr-paper__line">
                      <span>
                        {c.group} › {c.label} <span className="lr-paper__muted">{t("as {display}", { display: displayLabel(display[c.key] ?? "list") })}</span>
                        {c.count > limit ? <span className="lr-paper__muted"> · {t("at most {n}", { n: formatCount(limit) })}</span> : null}
                      </span>
                      <span className="lr-num">{formatCount(c.count)}</span>
                    </div>
                  ))}
                </div>
              </div>
            ))}
            {(provenance || comments) && chosenTags.length ? (
              <>
                <hr />
                {provenance ? <div className="lr-paper__muted lr-paper__small">{t("Include provenance details")}</div> : null}
                {comments ? <div className="lr-paper__muted lr-paper__small">{t("Include comments")}</div> : null}
              </>
            ) : null}
          </div>
        </section>
        <aside className="lr-reports__side">
          <section className="lr-jobs">
            <header className="lr-head lr-head--sub">
              <h3 className="lr-head__title">{t("Created reports")}</h3>
              <span className="lr-head__meta">{reports.length}</span>
            </header>
            {reports.length === 0 ? <p className="reports-hint lr-pad">{t("No reports yet (stored in the sidecar case.notes.db).")}</p> : null}
            {reports.length ? (
              <ul className="lr-jobs__list">
                {reports.map((r) => {
                  // Tag names as the report was created with them (its stored title lists them in
                  // the order of `tagIds`); the current tag only lends its colour.
                  const stored = r.title.split(", ");
                  const named = stored.length === r.tagIds.length;
                  return (
                  <li key={r.id} className="lr-job" data-job-state="completed">
                    <div className="reports-job__tags" title={r.title}>
                      {r.tagIds.map((id, i) => {
                        const tag = tags.find((x) => x.id === id);
                        const name = named ? stored[i]! : tag?.name;
                        return (
                          <span key={id} className="reports-job__tag">
                            <span className="reports-tag__dot" title={tag ? undefined : t("This tag no longer exists")} style={{ background: tag?.color ?? "var(--outline)" }} />
                            {name !== undefined ? tagLabel(name) : t("deleted tag")}
                          </span>
                        );
                      })}
                    </div>
                    <div className="lr-log__time">{formatTime(r.createdAt)}</div>
                    <div className="list-match__muted">
                      {r.author || "–"} · {r.formats.map((f) => f.toUpperCase()).join(", ")}
                    </div>
                    <div className="lr-job__actions">
                      {r.formats.map((f) => (
                        <a key={f} className="ui-button ui-button--ghost ui-button--sm" href={api.reportUrl(r.id, f)} download title={t("Download {format}", { format: f.toUpperCase() })} aria-label={t("Download {format}", { format: f.toUpperCase() })}>
                          <DownloadSmall />
                          {f.toUpperCase()}
                        </a>
                      ))}
                      <span className="lr-head__spacer" />
                      {confirm === r.id ? (
                        <button
                          type="button"
                          className="ui-button ui-button--danger ui-button--sm"
                          title={t("Really delete")}
                          aria-label={t("Really delete")}
                          onClick={() =>
                            void api
                              .deleteReport(r.id)
                              .then(() => {
                                setConfirm(null);
                                return reload();
                              })
                              .catch((e: Error) => toast(t("Could not delete report: {error}", { error: e.message })))
                          }
                        >
                          ✓
                        </button>
                      ) : (
                        <button type="button" className="ui-button ui-button--ghost ui-button--sm lr-job__delete" title={t("Delete report")} aria-label={t("Delete report")} onClick={() => setConfirm(r.id)}>
                          <TrashIcon />
                        </button>
                      )}
                    </div>
                  </li>
                  );
                })}
              </ul>
            ) : null}
          </section>
          <ActivityLog />
        </aside>
      </div>
    </section>
  );
}
