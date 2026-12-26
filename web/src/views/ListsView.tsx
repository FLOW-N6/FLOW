// List matching (ADR 0019): create hash lists, term lists and known images (PDQ) and match them against
// the case. Hits live in the sidecar and take effect everywhere in the viewer (filters, badges).

import { LoadError, Spinner } from "../components/Busy";
import { Fragment, useEffect, useRef, useState, type FormEvent } from "react";
import { api, type ListInfo, type ListKind, type ListMatch, type ListPolicy, type SimilarityStatus } from "../adapter";
import { formatCount, formatTime, shortHash } from "../format";
import { ALL_NAV, KIND_LABEL, POLICY_LABEL } from "../model";
import { useApp } from "../state";
import { RecordViewer } from "../components/RecordViewer";
import { ViewerLayout } from "../components/ViewerLayout";
import { t, tn } from "../i18n";
import { ts } from "../i18n/server";
import { pollDelay } from "../poll";


const MATCH_PAGE = 200;
/** Upper limit of `/api/lists/{id}/matches`. */
const MATCH_MAX = 2000;

const STATUS_LABEL = (l: ListInfo) =>
  l.status === "matching" || l.status === "new" || l.status === "stale"
    ? l.progress
      ? t("Matching … {n} entries read", { n: formatCount(l.progress) })
      : t("Matching …")
    : l.status === "error"
      ? t("Matching failed")
      : `${tn(l.hits, "{n} record", "{n} records", { n: formatCount(l.hits) })} · ${tn(l.fileHits, "{n} file", "{n} files", { n: formatCount(l.fileHits) })}`;

const HINT: Record<ListKind, () => string> = {
  hash: () =>
    t("One hash per line (MD5, SHA-1 or SHA-256), optionally followed by a label; or CSV with a header row, VICS JSON or an NSRL file (RDS) as a path. Unusable lines are reported."),
  keyword: () => t("One term per line (like full-text search); /…/ or re:… for regular expressions. Case does not matter."),
  pdq: () =>
    t("One PDQ hash per line (64 hex characters). Hits are images in the case up to PDQ distance 31 — including resized, re-encoded, rotated or mirrored versions. Requires the case's similarity index.")
};

function SourceFields({ kind, raw, setRaw, path, setPath, format, setFormat, label }: { kind: ListKind; raw: string; setRaw: (s: string) => void; path: string; setPath: (s: string) => void; format: string; setFormat: (s: string) => void; label?: boolean }) {
  const entries = (
    <textarea
      className="list-match__entries lr-entries"
      aria-label={t("Entries (pasted)")}
      placeholder={t("Paste entries …")}
      spellcheck={false}
      rows={4}
      value={raw}
      onChange={(e) => setRaw((e.target as HTMLTextAreaElement).value)}
    />
  );
  return (
    <>
      {label ? (
        <label className="lr-field">
          {t("Entries")}
          {entries}
        </label>
      ) : (
        entries
      )}
      <div className="lr-source">
        <input
          type="text"
          className="list-match__input"
          aria-label={t("or file on this computer (path)")}
          placeholder={t("or file on this computer (path)")}
          value={path}
          onChange={(e) => setPath((e.target as HTMLInputElement).value)}
        />
        {kind !== "keyword" ? (
          <select className="list-match__input" aria-label={t("Format")} value={format} onChange={(e) => setFormat((e.target as HTMLSelectElement).value)}>
            <option value="auto">{t("Format: detect automatically")}</option>
            <option value="lines">{t("One value per line")}</option>
            <option value="csv">{t("CSV with header row")}</option>
            {kind === "hash" ? <option value="nsrl">{t("NSRL (RDS)")}</option> : null}
            <option value="vics">VICS (JSON)</option>
          </select>
        ) : null}
      </div>
    </>
  );
}

function IndexNotice({ onChange }: { onChange: () => void }) {
  const { toast } = useApp();
  const [s, setS] = useState<SimilarityStatus | null>(null);
  // Increases with every start: the query then runs again until the index is no longer being computed.
  const [round, setRound] = useState(0);
  useEffect(() => {
    let alive = true;
    let timer = 0;
    // A run is going on (just started, or reported): a failed poll must not freeze the notice.
    let running = round > 0;
    const load = () =>
      api
        .similarity()
        .then((x) => {
          if (!alive) return;
          setS(x);
          running = x.state === "running";
          if (running) timer = window.setTimeout(load, pollDelay(1000));
        })
        .catch(() => {
          if (alive && running) timer = window.setTimeout(load, pollDelay(3000));
        });
    // After a start wait briefly so that the server already reports the run.
    if (round > 0) timer = window.setTimeout(load, 800);
    else void load();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [round]);
  if (!s) return null;
  if (s.state === "current") {
    // Complete, but images too uniform for PDQ were not compared: 0 hits say nothing about them.
    if (!s.tooUniform) return null;
    return (
      <div className="list-match__notice list-match__notice--warning" role="status">
        <strong>{t("Images not compared")}</strong>
        <span>{t("{n} of {indexed} images are too uniform for PDQ (e.g. a single colour) and were not compared. 0 hits say nothing about these images.", { n: formatCount(s.tooUniform), indexed: formatCount(s.indexed) })}</span>
      </div>
    );
  }
  const start = () =>
    api
      .computeSimilarity()
      .then(() => {
        setS({ ...s, state: "running" });
        setRound((n) => n + 1);
        onChange();
      })
      .catch((e: Error) => toast(e.message));
  return (
    <div className={`list-match__notice list-match__notice--${s.state === "running" ? "info" : "warning"}`} role="status">
      <strong>{s.state === "running" ? t("Computing similarity index") : s.state === "partial" ? t("Similarity index incomplete") : t("Similarity index missing")}</strong>
      <span>
        {s.state === "running" && s.progress
          ? t("{done} of {total} images", { done: formatCount(s.progress.done), total: formatCount(s.progress.total) })
          : t("{indexed} of {images} images have a PDQ hash. 0 hits without a complete index say nothing about the case.", { indexed: formatCount(s.indexed), images: formatCount(s.images) })}
      </span>
      {s.state !== "running" && s.canCompute ? (
        <button type="button" className="ui-button ui-button--tonal ui-button--sm" onClick={() => void start()}>
          {t("Compute similarity index")}
        </button>
      ) : null}
      {s.state !== "running" && !s.canCompute && !s.inCaseFile ? <span className="list-match__hint">{t("To compute it, open the viewer with --image or a media store; newly processed cases have the index in the case file.")}</span> : null}
    </div>
  );
}

/** Effect of a list as a pill: highlight warns, block is red, known stays neutral. */
const POLICY_PILL: Record<ListPolicy, string> = { alert: "st-pill st-pill--warn", block: "st-pill st-pill--del", known: "st-pill" };

/** State of the similarity index as a bar: how many images of the case have a PDQ hash. */
function IndexBar({ version }: { version: number }) {
  const [s, setS] = useState<SimilarityStatus | null>(null);
  useEffect(() => {
    let alive = true;
    let timer = 0;
    let running = false;
    const load = () =>
      api
        .similarity()
        .then((x) => {
          if (!alive) return;
          setS(x);
          running = x.state === "running";
          if (running) timer = window.setTimeout(load, pollDelay(1500));
        })
        // Keep polling after an error only while a run was seen.
        .catch(() => {
          if (alive && running) timer = window.setTimeout(load, pollDelay(3000));
        });
    void load();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [version]);
  if (!s) return null;
  const [done, total] = s.state === "running" && s.progress ? [s.progress.done, s.progress.total] : [s.indexed, s.images];
  if (!total) return null;
  const pct = Math.min(100, Math.round((done / total) * 100));
  return (
    <div className="lr-index" role="group" aria-label={t("Similarity index")}>
      <span className="lr-index__label">{t("Similarity index")}</span>
      <span className="lr-index__track" role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct} aria-label={t("Similarity index")}>
        <span className={s.state === "current" ? "lr-index__fill lr-index__fill--done" : "lr-index__fill"} style={{ width: `${pct}%` }} />
      </span>
      <span className="lr-index__count st-mono">
        {s.state === "running" ? t("{done} of {total} images", { done: formatCount(done), total: formatCount(total) }) : t("{done} of {total} images with PDQ hash", { done: formatCount(done), total: formatCount(total) })}
      </span>
    </div>
  );
}

const POLICY_HINT = (p: ListPolicy) => (p === "alert" ? t("Hits are marked and reported") : p === "known" ? t("Hits can be hidden") : t("Media with a hit are never shown"));
const POLICY_SHORT = (p: ListPolicy) => (p === "alert" ? t("Highlight") : p === "known" ? t("Known, benign") : t("Block"));

export function ListsView() {
  const { lists, reloadLists, toast, readOnly, setView, setNav, setListFilter, annotationVersion } = useApp();
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [name, setName] = useState("");
  const [kind, setKind] = useState<ListKind>("hash");
  const [policy, setPolicy] = useState<ListPolicy>("alert");
  const [raw, setRaw] = useState("");
  const [path, setPath] = useState("");
  const [format, setFormat] = useState("auto");
  const [busy, setBusy] = useState(false);
  const [rejected, setRejected] = useState<{ n: number; samples: string[] } | null>(null);
  const [matches, setMatches] = useState<{ matches: ListMatch[]; truncated: boolean } | null>(null);
  // Number of loaded values with hits; „Load more“ raises it up to the server's limit.
  const [matchLimit, setMatchLimit] = useState(MATCH_PAGE);
  const [record, setRecord] = useState<number | null>(null);
  const [rename, setRename] = useState<string | null>(null);
  const [confirm, setConfirm] = useState(false);
  const [replace, setReplace] = useState<{ raw: string; path: string; format: string } | null>(null);
  // Expanded values (locations found) in the hit table.
  const [open, setOpen] = useState<Set<string>>(new Set());
  const nameInput = useRef<HTMLInputElement>(null);
  const toggleOpen = (value: string) => {
    const next = new Set(open);
    if (next.has(value)) next.delete(value);
    else next.add(value);
    setOpen(next);
  };

  const selected = lists.find((l) => l.id === selectedId) ?? null;
  useEffect(() => {
    if (selectedId === null && lists.length) setSelectedId(lists[0].id);
  }, [lists, selectedId]);

  // Reset only when the list changes: tags/comments on the open record and the running
  // matching increase `annotationVersion` – that must neither close the viewer nor discard input.
  /** The hits could not be loaded: said in their place, with a retry. */
  const [matchError, setMatchError] = useState<string | null>(null);
  const [matchAttempt, setMatchAttempt] = useState(0);
  useEffect(() => {
    setMatches(null);
    setMatchError(null);
    setRecord(null);
    setRename(null);
    setConfirm(false);
    setReplace(null);
    setOpen(new Set());
    setMatchLimit(MATCH_PAGE);
  }, [selected?.id]);

  useEffect(() => {
    if (!selected || selected.status !== "ready") {
      setMatches(null);
      return;
    }
    let alive = true;
    setMatchError(null);
    api
      .listMatches(selected.id, matchLimit)
      .then((m) => alive && setMatches({ matches: m.matches, truncated: m.truncated }))
      .catch((e: Error) => alive && setMatchError(e.message));
    return () => {
      alive = false;
    };
  }, [selected?.id, selected?.status, selected?.matchedAt, annotationVersion, matchLimit, matchAttempt]);

  const create = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setRejected(null);
    try {
      const r = await api.createList({ name: name.trim(), kind, policy: kind === "keyword" ? "alert" : policy, format, raw: path.trim() ? undefined : raw, path: path.trim() || undefined });
      setRejected(r.rejected ? { n: r.rejected, samples: r.rejectedSamples } : null);
      setName("");
      setRaw("");
      setPath("");
      await reloadLists();
      setSelectedId(r.list.id);
    } catch (err) {
      toast(t("List could not be created: {error}", { error: (err as Error).message }));
    } finally {
      setBusy(false);
    }
  };

  const showHits = (l: ListInfo) => {
    setListFilter({ mode: "with", ids: [l.id] });
    setNav(ALL_NAV);
    setView("data");
  };

  const update = (change: { name: string; policy?: ListPolicy }) =>
    selected &&
    api
      .updateList(selected.id, change)
      .then(() => {
        setRename(null);
        return reloadLists();
      })
      .catch((e: Error) => toast(e.message));

  const pending = (l: ListInfo) => l.status !== "ready";
  const policyOptions = (
    <>
      <option value="alert">{t("Highlight (alert)")}</option>
      <option value="known">{t("Known, benign (can be hidden)")}</option>
      <option value="block">{t("Block (never show media)")}</option>
    </>
  );

  const main = (
    <section className="panel lr-view">
      <div className="lr-lists">
        <aside className="lr-lists__side" aria-labelledby="list-match-title">
          <header className="lr-head">
            <h3 className="lr-head__title" id="list-match-title">
              {t("Lists")}
            </h3>
            <span className="lr-head__meta">{t("{n} in the case", { n: formatCount(lists.length) })}</span>
            <span className="lr-head__spacer" />
            {readOnly ? null : (
              <button
                type="button"
                className="ui-button ui-button--primary ui-button--sm"
                onClick={() => {
                  nameInput.current?.scrollIntoView({ block: "center" });
                  nameInput.current?.focus();
                }}
              >
                {t("New list")}
              </button>
            )}
          </header>
          {lists.length === 0 ? (
            <p className="reports-hint lr-pad">{readOnly ? t("This export contains no lists.") : t("No lists yet — create one below.")}</p>
          ) : (
            <table className="lr-table lr-table--pick">
              <thead>
                <tr>
                  <th scope="col">{t("Name")}</th>
                  <th scope="col">{t("Effect")}</th>
                  <th scope="col" className="lr-num">
                    {t("Entries")}
                  </th>
                  <th scope="col" className="lr-num">
                    {t("Hits")}
                  </th>
                </tr>
              </thead>
              <tbody>
                {lists.map((l) => (
                  <tr key={l.id} className={l.id === selectedId ? "is-active" : undefined} onClick={() => setSelectedId(l.id)}>
                    <td>
                      <button type="button" className="lr-pick" aria-pressed={l.id === selectedId} onClick={() => setSelectedId(l.id)}>
                        {l.name}
                      </button>
                      <div className="lr-sub">
                        {KIND_LABEL(l.kind)}
                        {pending(l) ? ` · ${STATUS_LABEL(l)}` : ""}
                      </div>
                    </td>
                    <td>
                      <span className={POLICY_PILL[l.policy]}>{POLICY_LABEL(l.policy)}</span>
                    </td>
                    <td className="lr-num st-mono">{formatCount(l.entries)}</td>
                    <td className="lr-num lr-num--hits st-mono" title={STATUS_LABEL(l)}>
                      {pending(l) ? "–" : formatCount(l.hits)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {lists.length && !readOnly ? <IndexBar version={annotationVersion} /> : null}
          {readOnly ? null : (
            <form className="lr-card lr-new" onSubmit={(e) => void create(e)}>
              <h4 className="lr-card__title">{t("New list")}</h4>
              <label className="lr-field">
                <span className="lr-nstep">
                  <span className="lr-nstep__n">1</span>
                  {t("Name")}
                </span>
                <input ref={nameInput} type="text" className="list-match__input" aria-label={t("Name of the new list")} placeholder={t("Name of the new list")} maxLength={120} value={name} onChange={(e) => setName((e.target as HTMLInputElement).value)} />
              </label>
              <div className="lr-field">
                <span className="lr-nstep">
                  <span className="lr-nstep__n">2</span>
                  {t("Type")}
                </span>
                <div className="st-seg lr-new__kinds" role="group" aria-label={t("Type of the new list")}>
                  {(
                    [
                      ["hash", t("Hash list"), t("Hash list (MD5/SHA-1/SHA-256)")],
                      ["keyword", t("Keyword list"), t("Keyword list")],
                      ["pdq", t("Known images (PDQ)"), t("Known images (PDQ hashes)")]
                    ] as Array<[ListKind, string, string]>
                  ).map(([k, label, title]) => (
                    <button key={k} type="button" aria-pressed={kind === k} title={title} onClick={() => setKind(k)}>
                      {label}
                    </button>
                  ))}
                </div>
              </div>
              <fieldset className="lr-field lr-effects">
                <legend className="lr-nstep">
                  <span className="lr-nstep__n">3</span>
                  {t("Effect of hits")}
                </legend>
                {(["alert", "known", "block"] as ListPolicy[]).map((p) => {
                  // Keyword lists always highlight (as before: the choice did not exist for them).
                  const off = kind === "keyword" && p !== "alert";
                  const on = (kind === "keyword" ? "alert" : policy) === p;
                  return (
                    <label key={p} className={on ? "lr-effect lr-effect--on" : off ? "lr-effect lr-effect--off" : "lr-effect"}>
                      <input type="radio" name="lr-new-policy" value={p} checked={on} disabled={off} onChange={() => setPolicy(p)} />
                      <span className="lr-effect__text">
                        <strong>{POLICY_SHORT(p)}</strong>
                        <span>{POLICY_HINT(p)}</span>
                      </span>
                    </label>
                  );
                })}
                {kind === "keyword" ? <span className="list-match__hint">{t("Keyword lists always highlight.")}</span> : null}
              </fieldset>
              <span className="lr-nstep">
                <span className="lr-nstep__n">4</span>
                {t("Entries")}
              </span>
              <SourceFields kind={kind} raw={raw} setRaw={setRaw} path={path} setPath={setPath} format={format} setFormat={setFormat} />
              <p className="list-match__hint">{HINT[kind]()}</p>
              <div className="lr-card__foot">
                <button type="submit" className="ui-button ui-button--primary ui-button--sm" disabled={busy || !name.trim() || (!raw.trim() && !path.trim())}>
                  {busy ? <><Spinner />{t("Reading …")}</> : t("Create list and match")}
                </button>
              </div>
              {rejected ? (
                <details className="list-match__rejected">
                  <summary>{tn(rejected.n, "{n} line rejected", "{n} lines rejected", { n: formatCount(rejected.n) })}</summary>
                  <ul>
                    {rejected.samples.map((x, i) => (
                      <li key={i}>
                        <code>{x}</code>
                      </li>
                    ))}
                  </ul>
                </details>
              ) : null}
            </form>
          )}
        </aside>
        <div className="lr-lists__detail">
          {selected ? (
            <>
              <header className="lr-head lr-head--wrap">
                {rename === null ? (
                  <>
                    <h3 className="lr-head__title">{selected.name}</h3>
                    <span className="lr-head__meta">{KIND_LABEL(selected.kind)}</span>
                  </>
                ) : (
                  <form
                    className="list-match__rename"
                    onSubmit={(e) => {
                      e.preventDefault();
                      void update({ name: rename });
                    }}
                  >
                    <input type="text" className="list-match__input" aria-label={t("New name of the list")} value={rename} maxLength={120} autoFocus onChange={(e) => setRename((e.target as HTMLInputElement).value)} onKeyDown={(e) => e.key === "Escape" && setRename(null)} />
                    <button type="submit" className="ui-button ui-button--tonal ui-button--sm" disabled={!rename.trim()}>
                      {t("Save")}
                    </button>
                  </form>
                )}
                <span className="lr-head__spacer" />
                <div className="list-match__actions">
                  <button type="button" className="ui-button ui-button--primary ui-button--sm" disabled={selected.hits === 0} onClick={() => showHits(selected)}>
                    {t("Show {n} hits in data", { n: formatCount(selected.hits) })}
                  </button>
                  {readOnly ? null : (
                    <>
                      <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={selected.status === "matching"} onClick={() => void api.matchList(selected.id).then(reloadLists).catch((e: Error) => toast(e.message))}>
                        {t("Match again")}
                      </button>
                      {rename === null ? (
                        <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setRename(selected.name)}>
                          {t("Rename")}
                        </button>
                      ) : null}
                      {confirm ? (
                        <button
                          type="button"
                          className="ui-button ui-button--danger ui-button--sm"
                          onClick={() =>
                            void api
                              .deleteList(selected.id)
                              .then(() => {
                                setSelectedId(null);
                                return reloadLists();
                              })
                              .catch((e: Error) => toast(e.message))
                          }
                        >
                          {t("Really delete")}
                        </button>
                      ) : (
                        <button type="button" className="ui-button ui-button--danger ui-button--sm" onClick={() => setConfirm(true)}>
                          {t("Delete list")}
                        </button>
                      )}
                    </>
                  )}
                </div>
              </header>
              <div className="lr-stats">
                <div className="lr-stat">
                  <div className="lr-stat__label">{t("Effect")}</div>
                  {readOnly || selected.kind === "keyword" ? (
                    <div className="lr-stat__value">{POLICY_LABEL(selected.policy)}</div>
                  ) : (
                    <select className="list-match__input list-match__input--inline lr-stat__select" aria-label={t("Effect of hits")} value={selected.policy} onChange={(e) => void update({ name: selected.name, policy: (e.target as HTMLSelectElement).value as ListPolicy })}>
                      {policyOptions}
                    </select>
                  )}
                </div>
                <div className="lr-stat">
                  <div className="lr-stat__label">{t("Entries")}</div>
                  <div className="lr-stat__value">{formatCount(selected.entries)}</div>
                  {selected.rejected ? <div className="list-match__muted">{t("{n} rejected", { n: formatCount(selected.rejected) })}</div> : null}
                  {selected.format === "nsrl" ? <div className="list-match__muted">{t("NSRL is read during matching, not copied")}</div> : null}
                </div>
                <div className="lr-stat">
                  <div className="lr-stat__label">{t("Hits")}</div>
                  <div className="lr-stat__value">{STATUS_LABEL(selected)}</div>
                  {selected.error ? <div className="wb-error">{ts(selected.error)}</div> : null}
                </div>
                <div className="lr-stat">
                  <div className="lr-stat__label">{t("Last matching")}</div>
                  <div className="lr-stat__time">{selected.matchedAt ? formatTime(selected.matchedAt) : "–"}</div>
                </div>
              </div>
              {(selected.kind === "pdq" && !readOnly) || readOnly ? (
                <div className="lr-pad lr-stack">
                  {readOnly ? <p className="list-match__hint">{t("HTML export: matches as at export time, without the list entries; matching and changes only in the viewer.")}</p> : null}
                  {selected.kind === "pdq" && !readOnly ? <IndexNotice onChange={() => void reloadLists()} /> : null}
                </div>
              ) : null}
              <header className="lr-head lr-head--sub">
                <h3 className="lr-head__title">{t("Values with hits")}</h3>
                {matches && matches.matches.length ? (
                  <span className="lr-head__meta">
                    {formatCount(matches.matches.length)}
                    {matches.truncated ? ` ${t("(first {n} — there are more)", { n: formatCount(matches.matches.length) })}` : ""}
                  </span>
                ) : null}
                {matches?.truncated && matchLimit < MATCH_MAX ? (
                  <button type="button" className="reports-link-button" onClick={() => setMatchLimit(MATCH_MAX)}>
                    {t("Load more")}
                  </button>
                ) : null}
                <span className="lr-head__spacer" />
                {readOnly || replace !== null ? null : (
                  <button type="button" className="reports-link-button" onClick={() => setReplace({ raw: "", path: "", format: "auto" })}>
                    {t("Replace entries …")}
                  </button>
                )}
              </header>
              {!readOnly && replace !== null ? (
                <div className="lr-card lr-card--inline">
                  <SourceFields
                    kind={selected.kind}
                    raw={replace.raw}
                    setRaw={(v) => setReplace({ ...replace, raw: v })}
                    path={replace.path}
                    setPath={(v) => setReplace({ ...replace, path: v })}
                    format={replace.format}
                    setFormat={(v) => setReplace({ ...replace, format: v })}
                  />
                  <div className="list-match__actions lr-card__foot">
                    <button
                      type="button"
                      className="ui-button ui-button--primary ui-button--sm"
                      disabled={busy || (!replace.raw.trim() && !replace.path.trim())}
                      onClick={() => {
                        setBusy(true);
                        void api
                          .replaceListEntries(selected.id, { raw: replace.path.trim() ? undefined : replace.raw, path: replace.path.trim() || undefined, format: replace.format })
                          .then((r) => {
                            setRejected(r.rejected ? { n: r.rejected, samples: r.rejectedSamples } : null);
                            setReplace(null);
                            return reloadLists();
                          })
                          .catch((e: Error) => toast(e.message))
                          .finally(() => setBusy(false));
                      }}
                    >
                      {t("Replace and match")}
                    </button>
                    <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setReplace(null)}>
                      {t("Cancel")}
                    </button>
                  </div>
                </div>
              ) : null}
              {matchError !== null ? <LoadError variant="block" message={matchError} onRetry={() => setMatchAttempt((n) => n + 1)} /> : null}
              {matches && matchError === null ? (
                matches.matches.length === 0 ? (
                  <p className="reports-hint lr-pad">{t("No hits in the case.")}</p>
                ) : (
                  <div className="lr-scroll-x">
                    <table className="lr-table lr-table--values">
                      <thead>
                        <tr>
                          <th scope="col">{t("Value")}</th>
                          <th scope="col">{t("Label")}</th>
                          <th scope="col" className="lr-num">
                            {t("Records")}
                          </th>
                          <th scope="col" className="lr-num">
                            {t("Files")}
                          </th>
                        </tr>
                      </thead>
                      <tbody>
                        {matches.matches.map((m) => {
                          const isOpen = open.has(m.value);
                          const samples = m.samples ?? [];
                          return (
                            <Fragment key={m.value}>
                              <tr className={isOpen ? "is-open" : undefined}>
                                <td>
                                  <button type="button" className="lr-value" aria-expanded={isOpen} disabled={!samples.length} onClick={() => toggleOpen(m.value)}>
                                    <span className="lr-value__caret" aria-hidden="true">
                                      {samples.length ? (isOpen ? "▾" : "▸") : ""}
                                    </span>
                                    <code>{m.value}</code>
                                  </button>
                                </td>
                                <td>
                                  {m.label}
                                  {m.category ? <span className="wb-badge">{t("Category {c}", { c: m.category })}</span> : null}
                                </td>
                                <td className="lr-num" title={t("{n} records", { n: formatCount(m.records) })}>
                                  {formatCount(m.records)}
                                </td>
                                <td className="lr-num">{formatCount(m.files)}</td>
                              </tr>
                              {isOpen ? (
                                <tr className="lr-samples">
                                  <td colSpan={4}>
                                    <ul>
                                      {samples.map((x) => (
                                        <li key={x.id}>
                                          <button type="button" className="list-match__link" title={t("Open record")} onClick={() => setRecord(x.id)}>
                                            {x.title ?? x.descriptionId}
                                          </button>
                                          <span className="list-match__muted">
                                            {x.ts ? ` · ${formatTime(x.ts)}` : ""}
                                            {x.deleted ? ` · ${t("deleted")}` : ""}
                                            {m.minDistance !== null ? ` · ${t("PDQ distance {d}", { d: m.minDistance })}` : ""}
                                            {` · ${x.path}`}
                                          </span>
                                        </li>
                                      ))}
                                    </ul>
                                  </td>
                                </tr>
                              ) : null}
                            </Fragment>
                          );
                        })}
                      </tbody>
                    </table>
                  </div>
                )
              ) : null}
              <footer className="lr-foot">
                <span>
                  {t("Created")} {formatTime(selected.createdAt)} · {selected.author}
                </span>
                <span>
                  {t("Source")}: {selected.source ? <code title={selected.source}>{selected.source}</code> : readOnly ? "–" : t("pasted")}
                  {selected.sourceSha256 ? <span title={selected.sourceSha256}> · SHA-256 {shortHash(selected.sourceSha256)}</span> : null}
                </span>
                <span>{HINT[selected.kind]()}</span>
              </footer>
            </>
          ) : (
            <p className="reports-hint lr-pad">{t("Choose or create a list on the left.")}</p>
          )}
        </div>
      </div>
    </section>
  );

  const viewer = record !== null ? <RecordViewer id={record} onCollapse={() => setRecord(null)} /> : null;
  return <ViewerLayout main={main} viewer={viewer} collapsed={record === null} empty={record === null} onCollapsed={(c) => c && setRecord(null)} />;
}
