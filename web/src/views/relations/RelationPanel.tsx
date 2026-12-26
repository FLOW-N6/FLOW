// Viewer area of relations (ADR 0030): tabs "Details" (entity or connection, curation)
// and "Evidence" (the records behind a connection, paged). A piece of evidence opens in the
// application's specialised viewer; "Open in data" jumps to the data view.

import { Busy, LoadError } from "../../components/Busy";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { api, type Query, type RelChange, type RelCuration, type RelEdge, type RelEntity, type RelEvidence, type RelKind, type RelRequest } from "../../adapter";
import { KeyValues, RecordViewer, ViewerHeader } from "../../components/RecordViewer";
import { formatCount, formatTime } from "../../format";
import { t } from "../../i18n";
import { ALL_NAV } from "../../model";
import { useApp } from "../../state";
import { prefetchDetails } from "../../hooks";
import { summary } from "../../summary";
import { edgeSummary, Icon, iconOf, idLabel, KIND_ORDER, kindLabel, NEIGHBOR_MANY, NEIGHBOR_PAGE, typeLabel } from "./shared";

type Curate = (change: RelChange, undo?: RelChange, done?: string) => Promise<void>;
type Row = RelEvidence["rows"][number];

const PAGE = 50;
const span = (first: number | null, last: number | null) => (first === null ? "–" : first === last ? formatTime(first) : `${formatTime(first)} – ${formatTime(last)}`);
const mergeable = (e: RelEntity) => e.type === "person" || e.type === "identifier";

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="rel-section">
      <h4 className="rel-section__title">{title}</h4>
      {children}
    </section>
  );
}

/** Header of an entity: icon, label, type and markers. */
function EntityHead({ e, title, sub }: { e: RelEntity; title: string; sub: string | null }) {
  const focus = (f: string) => (f === "device" ? t("Device") : f === "user" ? t("Device user") : f === "pinned" ? t("pinned") : t("marked (tag or comment)"));
  return (
    <div className={`rel-entity rel-entity--${e.type}`}>
      <span className="rel-entity__icon">
        <Icon name={iconOf(e)} size={26} />
      </span>
      <div className="rel-entity__text">
        <strong>{title}</strong>
        <span>{[typeLabel(e), sub].filter(Boolean).join(" · ")}</span>
      </div>
      {e.enriched ? (
        <span className="rel-badge rel-badge--enriched" title={e.type === "place" ? t("Place: neighbouring grid cells (about 200 m) of the locations, computed.") : t("Person: formed from contact entries, identical identifiers and the device user.")}>
          {t("derived")}
        </span>
      ) : null}
      {e.focus.length ? (
        <span className="rel-entity__focus">
          {t("In focus:")}{" "}
          {e.focus.map((f) => (
            <span key={f} className="rel-badge">
              {focus(f)}
            </span>
          ))}
        </span>
      ) : null}
    </div>
  );
}

function EntityEditor({ e, onCurate }: { e: RelEntity; onCurate: Curate }) {
  const [label, setLabel] = useState(e.customLabel ?? "");
  const [note, setNote] = useState(e.note);
  useEffect(() => {
    setLabel(e.customLabel ?? "");
    setNote(e.note);
  }, [e.id, e.customLabel, e.note]);
  const dirty = label.trim() !== (e.customLabel ?? "") || note.trim() !== e.note;
  return (
    <Section title={t("Edit")}>
      <label className="rel-form">
        <span>{t("Own label")}</span>
        <input className="wb-input" value={label} maxLength={200} placeholder={e.label} onInput={(ev) => setLabel(ev.currentTarget.value)} />
      </label>
      <label className="rel-form">
        <span>{t("Note")}</span>
        <textarea className="wb-input rel-form__note" value={note} maxLength={4000} rows={3} onInput={(ev) => setNote(ev.currentTarget.value)} />
      </label>
      <div className="rel-buttons">
        <button
          type="button"
          className="ui-button ui-button--primary ui-button--sm"
          disabled={!dirty}
          onClick={() => void onCurate({ op: "entity", id: e.id, label: label.trim() || null, note: note.trim() }, { op: "entity", id: e.id, label: e.customLabel, note: e.note }, t("Label and note saved"))}
        >
          {t("Save")}
        </button>
      </div>
    </Section>
  );
}

/** Strongest connections of an entity (without pulling them into the diagram). */
function Strongest({ e, query, scope, refresh, titleOf, onSelectEdge }: { e: RelEntity; query: Query; scope: RelRequest; refresh: number; titleOf: (e: RelEntity) => string; onSelectEdge: (a: string, b: string) => void }) {
  const [list, setList] = useState<Array<{ other: RelEntity; edge: RelEdge }> | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    const ac = new AbortController();
    setList(null);
    setError(null);
    api
      .relations(query, { ...scope, mode: "neighbors", ids: [e.id], limit: 12 }, ac.signal)
      .then((g) => {
        if (ac.signal.aborted) return;
        const by = new Map(g.nodes.map((n) => [n.id, n]));
        setList(
          g.edges
            .filter((x) => x.a === e.id || x.b === e.id)
            .map((edge) => ({ edge, other: by.get(edge.a === e.id ? edge.b : edge.a) }))
            .filter((x): x is { other: RelEntity; edge: RelEdge } => !!x.other)
        );
      })
      .catch((err: Error) => !ac.signal.aborted && setError(err.message));
    return () => ac.abort();
  }, [e.id, query, scope, refresh, attempt]);
  if (error !== null)
    return (
      <Section title={t("Strongest connections (click: evidence)")}>
        <LoadError variant="block" message={error} onRetry={() => setAttempt((n) => n + 1)} />
      </Section>
    );
  if (!list?.length) return null;
  const max = Math.max(1, ...list.map((x) => x.edge.total));
  return (
    <Section title={t("Strongest connections (click: evidence)")}>
      <ul className="rel-strongs">
        {list.map(({ other, edge }) => (
          <li key={other.id}>
            <button type="button" className={`rel-strong rel-strong--${other.type}`} title={edgeSummary(edge)} onClick={() => onSelectEdge(e.id, other.id)}>
              <span className="rel-strong__name">
                <Icon name={iconOf(other)} />
                <span>{titleOf(other)}</span>
              </span>
              <span className="rel-strong__track" aria-hidden="true">
                <span className={edge.enriched ? "rel-strong__fill rel-strong__fill--derived" : "rel-strong__fill"} style={{ width: `${edge.total ? Math.max(3, Math.round((edge.total / max) * 100)) : 0}%` }} />
              </span>
              <span className="rel-strong__count st-mono">{formatCount(edge.total)}</span>
              {edge.enriched ? <span className="st-pill">{t("derived")}</span> : null}
            </button>
          </li>
        ))}
      </ul>
      <p className="rel-hint">{t("Count = distinct records. A click shows the evidence.")}</p>
    </Section>
  );
}

/** Text of a piece of evidence: for messages the content, otherwise the record's summary. */
function evidenceText(row: Row, meta: ReturnType<typeof useApp>["meta"]): { source: string; text: string } {
  const d = meta.descriptions.find((x) => x.id === row.descriptionId);
  const data = row.data ?? {};
  const body = d?.views?.chat ? data[d.views.chat.body] : undefined;
  return { source: d?.title ?? row.descriptionId, text: typeof body === "string" && body.trim() ? body.trim() : summary(d, data) };
}

export function RelationPanel({ query, scope, nodes, selected, edge, curation, readOnly, fixed, titleOf, subtitleOf, refresh, onCollapse, onExpand, onShow, onSelectEdge, onFix, onCurate }: {
  query: Query;
  scope: RelRequest;
  nodes: Map<string, RelEntity>;
  selected: RelEntity[];
  edge: RelEdge | null;
  curation: RelCuration | null;
  readOnly: boolean;
  fixed: Set<string>;
  titleOf: (e: RelEntity) => string;
  subtitleOf: (e: RelEntity) => string | null;
  /** Increments with every change of the curation. */
  refresh: number;
  onCollapse: () => void;
  onExpand: (id: string, wanted: number) => void;
  onShow: (id: string) => void;
  onSelectEdge: (a: string, b: string) => void;
  onFix: (id: string) => void;
  onCurate: Curate;
}) {
  const { meta, setNav, setView, setSearch, setPendingFilter, toast, annotationVersion } = useApp();
  /** Increments with every new first page of evidence. */
  const page = useRef(0);
  const [tab, setTab] = useState<"details" | "evidence">("details");
  const [kind, setKind] = useState<RelKind | null>(null);
  const [evidence, setEvidence] = useState<RelEvidence | null>(null);
  const [rows, setRows] = useState<Row[]>([]);
  const [loading, setLoading] = useState(false);
  /** The first page failed; bumping `attempt` asks again. */
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  /** Connection, kind and filters the shown evidence belongs to. */
  const shownFor = useRef<unknown[]>([]);
  const [open, setOpen] = useState<number | null>(null);

  const edgeId = edge ? `${edge.a}\u0000${edge.b}` : "";
  const hasEvidence = !!edge && edge.total > 0;
  useEffect(() => {
    setKind(null);
    setOpen(null);
    setTab(hasEvidence ? "evidence" : "details");
  }, [edgeId]);

  // Evidence of the selected connection: first page; more via "Load more".
  useEffect(() => {
    if (!edge || !hasEvidence) {
      setEvidence(null);
      setRows([]);
      return;
    }
    const ac = new AbortController();
    page.current += 1;
    // Never the evidence of another connection, kind or filter under this heading; a change of the
    // curation keeps the rows until the answer is there.
    const wanted = [edgeId, kind, query, scope];
    if (wanted.some((x, i) => x !== shownFor.current[i])) {
      if (shownFor.current[0] !== edgeId || shownFor.current[2] !== query || shownFor.current[3] !== scope) setEvidence(null);
      setRows([]);
    }
    shownFor.current = wanted;
    setError(null);
    setLoading(true);
    api
      .relationEvidence(query, { ...scope, ids: [edge.a, edge.b], kind, limit: PAGE, offset: 0 }, ac.signal)
      .then((r) => {
        if (ac.signal.aborted) return;
        setEvidence(r);
        setRows(r.rows);
        setLoading(false);
      })
      .catch((e: Error) => {
        if (ac.signal.aborted) return;
        setLoading(false);
        setRows([]);
        setError(e.message);
      });
    return () => ac.abort();
  }, [edgeId, kind, query, scope, refresh, edge?.total, attempt]);

  const loadMore = () => {
    if (!edge || loading) return;
    // If connection, kind or filter changed meanwhile, the page no longer belongs in the list.
    const at = page.current;
    setLoading(true);
    api
      .relationEvidence(query, { ...scope, ids: [edge.a, edge.b], kind, limit: PAGE, offset: rows.length })
      .then((r) => {
        if (at !== page.current) return;
        setRows((old) => {
          const have = new Set(old.map((x) => x.id));
          return [...old, ...r.rows.filter((x) => !have.has(x.id))];
        });
        // If the server delivers nothing more, loading more ends (otherwise the button would stay forever).
        if (!r.rows.length) setEvidence((ev) => (ev ? { ...ev, total: rows.length } : ev));
        setLoading(false);
      })
      .catch((e: Error) => {
        if (at !== page.current) return;
        setLoading(false);
        toast(e.message);
      });
  };

  const openInData = (row: Row) => {
    const d = meta.descriptions.find((x) => x.id === row.descriptionId);
    setSearch("");
    setNav(d ? { group: d.group, category: d.category, description: d.id } : ALL_NAV);
    if (row.ts !== null) setPendingFilter({ key: "ts", value: `@${row.ts}..${row.ts + 1}` });
    setView("data");
  };

  const name = (id: string) => {
    const e = nodes.get(id);
    return e ? titleOf(e) : idLabel(id);
  };

  // ── One piece of evidence in the specialised viewer ──
  if (open !== null && edge) {
    const at = rows.findIndex((r) => r.id === open);
    const row = rows[at];
    // The neighbouring evidence records load in the background: ‹ › then show them at once.
    prefetchDetails([rows[at + 1]?.id, at > 0 ? rows[at - 1]?.id : undefined], annotationVersion);
    return (
      <div className="rel-record">
        <div className="rel-record__bar">
          <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setOpen(null)}>
            ← {t("Evidence")}
          </button>
          <span className="rel-record__where">{`${name(edge.a)} — ${name(edge.b)}`}</span>
          {row ? (
            <button type="button" className="ui-button ui-button--tonal ui-button--sm" onClick={() => openInData(row)}>
              {t("Open in data")}
            </button>
          ) : null}
        </div>
        <div className="rel-record__viewer">
          <RecordViewer id={open} onPrev={at > 0 ? () => setOpen(rows[at - 1]!.id) : undefined} onNext={at >= 0 && at < rows.length - 1 ? () => setOpen(rows[at + 1]!.id) : undefined} onCollapse={onCollapse} />
        </div>
      </div>
    );
  }

  const one = selected.length === 1 ? selected[0]! : null;
  const headTitle = edge ? `${name(edge.a)} — ${name(edge.b)}` : one ? titleOf(one) : selected.length > 1 ? t("{n} entities selected", { n: selected.length }) : t("Relations");
  const headSub = edge ? edgeSummary(edge) : one ? [typeLabel(one), subtitleOf(one)].filter(Boolean).join(" · ") : selected.length > 1 ? undefined : t("Click an entity or a connection");

  let body: ReactNode;
  if (edge && hasEvidence && tab === "evidence") {
    body = (
      <>
        {evidence && Object.keys(evidence.kinds).length > 1 ? (
          <div className="rel-chips" role="group" aria-label={t("Kind of evidence")}>
            <button type="button" className={kind === null ? "rel-chip rel-chip--on" : "rel-chip"} aria-pressed={kind === null} onClick={() => setKind(null)}>
              {t("all")}
            </button>
            {KIND_ORDER.filter((k) => evidence.kinds[k]).map((k) => (
              <button key={k} type="button" className={kind === k ? "rel-chip rel-chip--on" : "rel-chip"} aria-pressed={kind === k} onClick={() => setKind(k)}>
                {kindLabel(k)} ({formatCount(evidence.kinds[k]!)})
              </button>
            ))}
          </div>
        ) : null}
        <div className="rel-ev-head">
          <h4 className="rel-section__title">{evidence && (rows.length || !loading) ? t("Evidence ({n})", { n: formatCount(evidence.total) }) : t("Evidence")}</h4>
          <span className="st-mut" title={`→ ${name(edge.a)} → ${name(edge.b)} · ← ${name(edge.b)} → ${name(edge.a)}`}>
            {name(edge.a)} ↔ {name(edge.b)}
            {edge.forward || edge.backward ? ` · ${formatCount(edge.forward)} → / ${formatCount(edge.backward)} ←` : ""}
          </span>
        </div>
        <p className="rel-hint">{t("Count = distinct records. A click shows the record in the viewer.")}</p>
        <ul className="rel-evidence">
          {rows.map((row) => {
            const { source, text } = evidenceText(row, meta);
            return (
              <li key={row.id}>
                <button type="button" className="rel-evidence__item rel-ev" onClick={() => setOpen(row.id)}>
                  <span className="rel-ev__time st-mono">{row.ts === null ? t("no time") : formatTime(row.ts)}</span>
                  <span className="rel-ev__dir" title={row.dir === 2 ? `${name(edge.b)} → ${name(edge.a)}` : `${name(edge.a)} ${row.dir === 1 ? "→" : "—"} ${name(edge.b)}`} aria-label={row.dir === 2 ? `${name(edge.b)} → ${name(edge.a)}` : `${name(edge.a)} ${row.dir === 1 ? "→" : "—"} ${name(edge.b)}`}>
                    {row.dir === 2 ? "←" : row.dir === 1 ? "→" : "—"}
                  </span>
                  <span className="rel-ev__text">
                    {text ? <span>{text}</span> : null}
                    <span className="rel-ev__meta">
                      {source} · {kindLabel(row.kind)}
                    </span>
                  </span>
                </button>
                <button type="button" className="rel-evidence__jump list-match__link" onClick={() => openInData(row)}>
                  {t("Open in data")}
                </button>
              </li>
            );
          })}
        </ul>
        {loading ? <p className="rel-hint"><Busy variant="inline" label={t("loading …")} delay={0} /></p> : null}
        {error !== null ? <LoadError variant="block" message={error} onRetry={() => setAttempt((n) => n + 1)} /> : null}
        {evidence && rows.length < evidence.total && !loading && error === null ? (
          <button type="button" className="ui-button ui-button--tonal ui-button--sm" onClick={loadMore}>
            {t("Load more ({shown} of {total})", { shown: formatCount(rows.length), total: formatCount(evidence.total) })}
          </button>
        ) : null}
      </>
    );
  } else if (edge) {
    const [a, b] = [name(edge.a), name(edge.b)];
    const undirected = edge.total - edge.forward - edge.backward;
    const direction =
      edge.forward && edge.backward
        ? t("both directions ({forward} → / {backward} ←)", { forward: formatCount(edge.forward), backward: formatCount(edge.backward) })
        : edge.forward
          ? `${a} → ${b} (${formatCount(edge.forward)})`
          : edge.backward
            ? `${b} → ${a} (${formatCount(edge.backward)})`
            : t("undirected");
    body = (
      <>
        {edge.enriched ? (
          <p className="rel-hint">
            <span className="rel-badge rel-badge--enriched">{t("derived")}</span> {t("The device user is not stated in the source: it is the counterpart of this device's records (outgoing, “me”).")}
          </p>
        ) : null}
        <KeyValues
          rows={[
            [t("Connection"), edgeSummary(edge)],
            ...(edge.total ? ([[t("Direction"), undirected && (edge.forward || edge.backward) ? `${direction} · ${t("{n} without direction", { n: formatCount(undirected) })}` : direction]] as Array<[string, ReactNode]>) : []),
            ...(edge.first !== null ? ([[t("Period"), span(edge.first, edge.last)]] as Array<[string, ReactNode]>) : []),
            ...(edge.threads ? ([[t("Conversations"), formatCount(edge.threads)]] as Array<[string, ReactNode]>) : [])
          ]}
        />
        {evidence?.threads.length ? (
          <Section title={t("Conversations")}>
            <ul className="rel-plain">
              {evidence.threads.map((th) => (
                <li key={th.thread}>
                  <span>{th.thread.slice(th.thread.indexOf("|") + 1) || t("(untitled)")}</span>
                  <span className="rel-list__meta">{t("{n} supporting records", { n: formatCount(th.count) })}</span>
                </li>
              ))}
            </ul>
          </Section>
        ) : null}
        <div className="rel-buttons">
          {hasEvidence ? (
            <button type="button" className="ui-button ui-button--tonal ui-button--sm" onClick={() => setTab("evidence")}>
              {t("Show evidence")}
            </button>
          ) : null}
          {!readOnly ? (
            <button
              type="button"
              className="ui-button ui-button--ghost ui-button--sm"
              title={t("The connection no longer appears in any view; the records stay unchanged")}
              onClick={() => void onCurate({ op: "hide", a: edge.a, b: edge.b }, { op: "unhide", a: edge.a, b: edge.b }, t("Connection hidden"))}
            >
              {t("Hide connection")}
            </button>
          ) : null}
        </div>
      </>
    );
  } else if (one) {
    const e = one;
    body = (
      <>
        <EntityHead e={e} title={titleOf(e)} sub={subtitleOf(e)} />
        <div className="rel-entity-actions" role="group" aria-label={t("Actions")}>
          <div className="st-seg">
            <button type="button" onClick={() => onExpand(e.id, NEIGHBOR_PAGE)}>
              {t("Show more connections")}
            </button>
            {e.degree > NEIGHBOR_PAGE ? (
              <button type="button" onClick={() => onExpand(e.id, NEIGHBOR_MANY)}>
                {t("show up to {n}", { n: NEIGHBOR_MANY })}
              </button>
            ) : null}
            <button type="button" aria-pressed={fixed.has(e.id)} onClick={() => onFix(e.id)}>
              {fixed.has(e.id) ? t("Release position") : t("Fix position")}
            </button>
          </div>
          {!readOnly ? (
            <div className="st-seg">
              <button
                type="button"
                aria-pressed={e.pinned}
                title={t("Pinned entities belong to the focus of the view")}
                onClick={() => void onCurate({ op: "entity", id: e.id, focus: e.pinned ? null : "pin" }, { op: "entity", id: e.id, focus: e.pinned ? "pin" : null }, e.pinned ? t("No longer pinned") : t("Pinned"))}
              >
                {e.pinned ? t("Unpin") : t("Pin")}
              </button>
              <button
                type="button"
                title={t("Remove from all views and the export; the records stay unchanged")}
                onClick={() => void onCurate({ op: "entity", id: e.id, focus: "exclude" }, { op: "entity", id: e.id, focus: e.pinned ? "pin" : null }, t("Entity excluded"))}
              >
                {t("Exclude")}
              </button>
            </div>
          ) : null}
          {e.type === "identifier" ? (
            <button
              type="button"
              className="st-btn"
              onClick={() => {
                setNav(ALL_NAV);
                setSearch(e.variants[0] ?? e.label);
                setView("data");
              }}
            >
              {t("Search records with this identifier")}
            </button>
          ) : null}
        </div>
        <KeyValues
          rows={[
            [t("Volume"), t("{n} supporting records", { n: formatCount(e.weight) })],
            [t("Connections"), formatCount(e.degree)],
            ...(e.first !== null ? ([[t("Period"), span(e.first, e.last)]] as Array<[string, ReactNode]>) : []),
            ...(e.type === "identifier" ? ([[t("Identifier"), <code>{e.id}</code>]] as Array<[string, ReactNode]>) : []),
            ...(e.variants.length ? ([[t("Spellings in the sources"), e.variants.join(" · ")]] as Array<[string, ReactNode]>) : []),
            ...(e.names.length ? ([[t("Names in the sources"), e.names.join(" · ")]] as Array<[string, ReactNode]>) : []),
            ...(e.contacts ? ([[t("Contact entries"), formatCount(e.contacts)]] as Array<[string, ReactNode]>) : []),
            ...(e.apps.length ? ([[t("Apps"), e.apps.join(", ")]] as Array<[string, ReactNode]>) : []),
            ...(e.lat !== null && e.lon !== null ? ([[t("Coordinates"), `${e.lat.toFixed(5)}, ${e.lon.toFixed(5)}`]] as Array<[string, ReactNode]>) : []),
            ...(readOnly && e.note ? ([[t("Note"), e.note]] as Array<[string, ReactNode]>) : [])
          ]}
        />
        <Strongest e={e} query={query} scope={scope} refresh={refresh} titleOf={titleOf} onSelectEdge={onSelectEdge} />
        {e.members.length ? (
          <Section title={t("Identifiers of this person")}>
            <ul className="rel-plain">
              {e.members.map((m) => (
                <li key={m.id}>
                  <span title={m.id}>{m.label || m.id}</span>
                  {!readOnly ? (
                    <button
                      type="button"
                      className="ui-button ui-button--ghost ui-button--sm"
                      title={t("The identifier does not belong to this person: keep it as a separate entity")}
                      onClick={() => void onCurate({ op: "detach", member: m.id }, { op: "unmerge", member: m.id }, t("Identifier detached"))}
                    >
                      {t("detach")}
                    </button>
                  ) : null}
                </li>
              ))}
            </ul>
          </Section>
        ) : null}
        {!readOnly ? <EntityEditor e={e} onCurate={onCurate} /> : null}
        {!readOnly && mergeable(e) ? <p className="rel-hint">{t("Merge: add a second entity (person or identifier) with Shift+click.")}</p> : null}
      </>
    );
  } else if (selected.length > 1) {
    const [x, y] = selected;
    body = (
      <>
        <ul className="rel-list">
          {selected.map((e) => (
            <li key={e.id}>
              <span className={`rel-list__item rel-list__item--${e.type}`}>
                <Icon name={iconOf(e)} />
                <span className="rel-list__title">{titleOf(e)}</span>
                <span className="rel-list__meta">{typeLabel(e)}</span>
              </span>
            </li>
          ))}
        </ul>
        <p className="rel-hint">{t("“Find path” shows the shortest path between two entities, “Common” the entities connected to all selected ones.")}</p>
        {!readOnly && selected.length === 2 && mergeable(x!) && mergeable(y!) ? (
          <Section title={t("Merge")}>
            <p className="rel-hint">{t("Both then count as one person. The records stay unchanged; the merge can be undone.")}</p>
            <div className="rel-buttons">
              {[
                [x!, y!],
                [y!, x!]
              ].map(([member, target]) => (
                <button
                  key={member!.id}
                  type="button"
                  className="ui-button ui-button--tonal ui-button--sm"
                  onClick={() => void onCurate({ op: "merge", member: member!.id, target: target!.id }, { op: "unmerge", member: member!.id }, t("Merged"))}
                >
                  {t("Merge {a} into {b}", { a: titleOf(member!), b: titleOf(target!) })}
                </button>
              ))}
            </div>
          </Section>
        ) : null}
      </>
    );
  } else {
    const c = curation;
    const any = !!c && (c.entities.length > 0 || c.merges.length > 0 || c.hidden.length > 0);
    const excluded = c?.entities.filter((e) => e.focus === "exclude") ?? [];
    const kept = c?.entities.filter((e) => e.focus !== "exclude") ?? [];
    const undo = (change: RelChange) =>
      readOnly ? null : (
        <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => void onCurate(change)}>
          {t("undo")}
        </button>
      );
    body = (
      <>
        <p className="rel-lead">{t("Click an entity or a connection.")}</p>
        <ul className="rel-help">
          <li>{t("Double-click shows more connections.")}</li>
          <li>{t("Shift+click selects several – then “Find path”, “Common” or merge.")}</li>
          <li>{t("Clicking a connection shows the evidence (records).")}</li>
          <li>{t("Dragging moves a node or the view, the mouse wheel zooms.")}</li>
        </ul>
        {any ? (
          <Section title={readOnly ? t("Curation (read-only)") : t("Curation")}>
            {excluded.length ? <h5 className="rel-sub">{t("Excluded")}</h5> : null}
            <ul className="rel-plain">
              {excluded.map((e) => (
                <li key={e.id}>
                  <span title={e.id}>{e.label || e.id}</span>
                  {undo({ op: "entity", id: e.id, focus: null })}
                </li>
              ))}
            </ul>
            {c!.hidden.length ? <h5 className="rel-sub">{t("Hidden connections")}</h5> : null}
            <ul className="rel-plain">
              {c!.hidden.map((h) => (
                <li key={`${h.a}|${h.b}`}>
                  <span>{`${name(h.a)} — ${name(h.b)}`}</span>
                  {undo({ op: "unhide", a: h.a, b: h.b })}
                </li>
              ))}
            </ul>
            {c!.merges.length ? <h5 className="rel-sub">{t("Merged and detached")}</h5> : null}
            <ul className="rel-plain">
              {c!.merges.map((m) => (
                <li key={m.member}>
                  <span>{m.target === null ? t("{a} detached", { a: name(m.member) }) : `${name(m.member)} → ${name(m.target)}`}</span>
                  {undo({ op: "unmerge", member: m.member })}
                </li>
              ))}
            </ul>
            {kept.length ? <h5 className="rel-sub">{t("Labels, notes, pinned")}</h5> : null}
            <ul className="rel-plain">
              {kept.map((e) => (
                <li key={e.id}>
                  <button type="button" className="list-match__link" onClick={() => onShow(e.id)}>
                    {e.label || name(e.id)}
                  </button>
                  <span className="rel-list__meta">{[e.focus === "pin" ? t("pinned") : null, e.note || null].filter(Boolean).join(" · ")}</span>
                </li>
              ))}
            </ul>
          </Section>
        ) : null}
      </>
    );
  }

  return (
    <div className="viewer-frame">
      <ViewerHeader title={headTitle} subtitle={headSub} onCollapse={onCollapse} navLabel={t("Previous/next record")} />
      <div className="viewer-tab-bar" role="tablist" aria-label={t("Viewer tabs")}>
        {hasEvidence ? (
          <button type="button" role="tab" aria-selected={tab === "evidence"} className={tab === "evidence" ? "viewer-tab viewer-tab--active" : "viewer-tab"} onClick={() => setTab("evidence")}>
            {t("Evidence")}
          </button>
        ) : null}
        <button type="button" role="tab" aria-selected={tab === "details" || !hasEvidence} className={tab === "details" || !hasEvidence ? "viewer-tab viewer-tab--active" : "viewer-tab"} onClick={() => setTab("details")}>
          {t("Details")}
        </button>
      </div>
      <div className="viewer-frame__body rel-panel" role="tabpanel">
        {body}
      </div>
    </div>
  );
}
