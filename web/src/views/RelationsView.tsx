// Relations (ADR 0030): who was in contact with whom, via which identifier, on which device and at which
// place. An analysis of the records – every connection leads to its evidence; what is not stated
// as such in the source (persons, places, device users) is marked dashed as "derived".
// The excerpt (focus, most important, neighbours, path) comes from the server or the export; the
// view only holds what it shows.

import { Busy, LoadError } from "../components/Busy";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, type RelChange, type RelCuration, type RelEdge, type RelEntity, type RelGraph, type RelRequest } from "../adapter";
import { ViewerLayout } from "../components/ViewerLayout";
import { formatCount, isoTime } from "../format";
import { download } from "../geo";
import { t } from "../i18n";
import { useApp } from "../state";
import { GraphCanvas, type LayoutMode, type SizeMode } from "./relations/GraphCanvas";
import { RelationPanel } from "./relations/RelationPanel";
/**
 * Day in the format of the app (DD.MM.YYYY), as in the column filters; the value handed on stays
 * the ISO day. The browser's own date field shows the format of the browser language instead.
 */
function DayInput({ value, onChange }: { value: string; onChange: (iso: string) => void }) {
  const shown = (iso: string) => (/^\d{4}-\d{2}-\d{2}$/.test(iso) ? iso.split("-").reverse().join(".") : "");
  const [text, setText] = useState(() => shown(value));
  useEffect(() => {
    if (!value) setText((cur) => (parse(cur) ? "" : cur));
  }, [value]);
  const parse = (s: string): string | null => {
    const m = /^(\d{1,2})\.(\d{1,2})\.(\d{4})$/.exec(s.trim());
    if (!m) return null;
    const [d, mo, y] = [Number(m[1]), Number(m[2]), Number(m[3])];
    const ok = mo >= 1 && mo <= 12 && d >= 1 && d <= new Date(Date.UTC(y, mo, 0)).getUTCDate();
    return ok ? `${m[3]}-${String(mo).padStart(2, "0")}-${String(d).padStart(2, "0")}` : null;
  };
  return (
    <input
      className="wb-input"
      type="text"
      inputMode="numeric"
      placeholder={t("DD.MM.YYYY")}
      value={text}
      aria-invalid={text.trim() !== "" && !parse(text)}
      onChange={(e) => {
        const v = e.currentTarget.value;
        setText(v);
        const iso = parse(v);
        if (iso) onChange(iso);
        else if (!v.trim()) onChange("");
      }}
    />
  );
}

import { edgeKey, edgeSummary, Icon, type IconKey, iconOf, MAX_VISIBLE, NEIGHBOR_PAGE, neighborWindow, subtitleOf, titleOf, typeLabel } from "./relations/shared";

type Mode = "focus" | "top";
type Level = "person" | "identifier";
type EntityType = RelEntity["type"];

const TYPES: Array<[EntityType, IconKey]> = [
  ["person", "person"],
  ["identifier", "tel"],
  ["device", "device"],
  ["place", "place"]
];

/** `YYYY-MM-DD` as start or end of day in UTC. */
function dayMs(value: string, end: boolean): number | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
  if (!m) return null;
  const ms = Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3]));
  return Number.isFinite(ms) ? (end ? ms + 86_400_000 - 1 : ms) : null;
}

export function RelationsView() {
  const { baseQuery, annotationVersion, toast, meta, readOnly } = useApp();
  const [mode, setMode] = useState<Mode>("focus");
  const [level, setLevel] = useState<Level>("person");
  const [fromText, setFromText] = useState("");
  const [toText, setToText] = useState("");
  const [layoutMode, setLayoutMode] = useState<LayoutMode>("organic");
  const [sizeMode, setSizeMode] = useState<SizeMode>("weight");
  const [types, setTypes] = useState<Set<EntityType>>(new Set(["person", "identifier", "device", "place"]));
  const [nodes, setNodes] = useState<Map<string, RelEntity>>(new Map());
  const [edges, setEdges] = useState<Map<string, RelEdge>>(new Map());
  const [stats, setStats] = useState<{ entities: number; connections: number; messages: number } | null>(null);
  const [selected, setSelected] = useState<string[]>([]);
  const [selectedEdge, setSelectedEdge] = useState<{ a: string; b: string } | null>(null);
  const [fixed, setFixed] = useState<Set<string>>(new Set());
  const [collapsed, setCollapsed] = useState(false);
  const [fitSignal, setFitSignal] = useState(0);
  const [resetSignal, setResetSignal] = useState(0);
  const [reloadSignal, setReloadSignal] = useState(0);
  const [curation, setCuration] = useState<RelCuration | null>(null);
  const [curationVersion, setCurationVersion] = useState(0);
  const [busy, setBusy] = useState(false);
  /** The excerpt failed to load: shown over the diagram (which still holds the previous excerpt). */
  const [loadError, setLoadError] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [hits, setHits] = useState<RelEntity[] | null>(null);
  /** The search failed: "No entity found" would be wrong. */
  const [hitsError, setHitsError] = useState<string | null>(null);
  const [hitTotal, setHitTotal] = useState(0);

  const from = dayMs(fromText, false);
  const to = dayMs(toText, true);
  const scope = useMemo<RelRequest>(() => ({ level, from, to }), [level, from, to]);
  const state = useRef({ nodes, edges });
  state.current = { nodes, edges };
  /** Increases with every new excerpt (filter, level, time range, view, reset). */
  const epoch = useRef(0);
  const caseName = meta.sources?.length ? "" : meta.name;
  const title = useCallback((e: RelEntity) => titleOf(e, caseName), [caseName]);
  const subtitle = useCallback((e: RelEntity) => subtitleOf(e, caseName), [caseName]);

  /** Take a response into the diagram; `replace` replaces, otherwise appends (up to the limit). */
  const merge = useCallback(
    (g: RelGraph, replace: boolean, priority: string[] = []) => {
      const have = replace ? new Map<string, RelEntity>() : new Map(state.current.nodes);
      const fresh = g.nodes.filter((e) => !have.has(e.id));
      const room = Math.max(0, MAX_VISIBLE - have.size);
      const ordered = fresh.length > room ? [...fresh.filter((e) => priority.includes(e.id)), ...fresh.filter((e) => !priority.includes(e.id))].slice(0, room) : fresh;
      for (const e of g.nodes) if (have.has(e.id)) have.set(e.id, e);
      for (const e of ordered) have.set(e.id, e);
      const links = replace ? new Map<string, RelEdge>() : new Map(state.current.edges);
      for (const e of g.edges) if (have.has(e.a) && have.has(e.b)) links.set(edgeKey(e.a, e.b), e);
      state.current = { nodes: have, edges: links };
      setNodes(have);
      setEdges(links);
      setStats({ entities: g.entities, connections: g.connections, messages: g.messages });
      if (fresh.length > room)
        toast(t("Limit of {limit} visible entities reached – {n} more are not shown. Free up space with “Hide” or reset.", { limit: formatCount(MAX_VISIBLE), n: formatCount(fresh.length - room) }));
    },
    [toast]
  );

  // New excerpt: filter, level, time range or view changed.
  useEffect(() => {
    const ac = new AbortController();
    // Responses for the previous excerpt (expand, path, refresh) no longer apply.
    epoch.current += 1;
    setBusy(true);
    setLoadError(null);
    api
      .relations(baseQuery, { ...scope, mode }, ac.signal)
      .then((g) => {
        if (ac.signal.aborted) return;
        // Whatever was still requested for the old diagram during loading expires as well.
        epoch.current += 1;
        merge(g, true);
        setSelected([]);
        setSelectedEdge(null);
        setFixed(new Set());
        setResetSignal((n) => n + 1);
        setBusy(false);
      })
      .catch((e: Error) => {
        if (ac.signal.aborted) return;
        setBusy(false);
        setLoadError(e.message);
      });
    return () => ac.abort();
  }, [baseQuery, scope, mode, reloadSignal]);

  // Curation or tags changed: fetch the same entities again, the diagram stays.
  const first = useRef(true);
  useEffect(() => {
    if (first.current) {
      first.current = false;
      return;
    }
    const ids = [...state.current.nodes.keys()];
    if (!ids.length) return;
    const ac = new AbortController();
    const at = epoch.current;
    api
      .relations(baseQuery, { ...scope, mode: "nodes", ids }, ac.signal)
      .then((g) => {
        if (ac.signal.aborted || at !== epoch.current) return;
        merge(g, true);
        const alive = new Set(g.nodes.map((e) => e.id));
        setSelected((s) => s.filter((id) => alive.has(id)));
        setSelectedEdge((e) => (e && g.edges.some((x) => edgeKey(x.a, x.b) === edgeKey(e.a, e.b)) ? e : null));
      })
      .catch((e: Error) => !ac.signal.aborted && toast(e.message));
    return () => ac.abort();
  }, [curationVersion, annotationVersion]);

  useEffect(() => {
    let alive = true;
    api
      .relationCuration()
      .then((c) => alive && setCuration(c))
      // Hidden and merged entities would silently miss from the panel.
      .catch((e: Error) => alive && toast(e.message, { label: t("Try again"), run: () => setCurationVersion((n) => n + 1) }));
    return () => {
      alive = false;
    };
  }, [curationVersion]);

  const request = useCallback(
    async (r: RelRequest, priority: string[] = []): Promise<RelGraph | null> => {
      const at = epoch.current;
      try {
        const g = await api.relations(baseQuery, { ...scope, ...r, have: [...state.current.nodes.keys()] });
        if (at !== epoch.current) return null;
        merge(g, false, priority);
        return g;
      } catch (e) {
        toast((e as Error).message);
        return null;
      }
    },
    [baseQuery, scope, merge, toast]
  );

  /** Show more connections of an entity: the next section of its neighbours, ordered by volume. */
  const expand = useCallback(
    async (id: string, wanted = NEIGHBOR_PAGE) => {
      const { nodes: n, edges: e } = state.current;
      if (n.size >= MAX_VISIBLE) {
        toast(t("The diagram is full ({limit} entities) – hide entities first.", { limit: formatCount(MAX_VISIBLE) }));
        return;
      }
      let visible = 0;
      for (const x of e.values()) if ((x.a === id && n.has(x.b)) || (x.b === id && n.has(x.a))) visible += 1;
      const g = await request({ mode: "neighbors", ids: [id], ...neighborWindow(visible, wanted) }, [id]);
      if (g && g.more !== null && g.more <= visible) toast(t("All connections of this entity are visible."));
    },
    [request, toast]
  );

  const select = useCallback((id: string, additive: boolean) => {
    setSelectedEdge(null);
    setSelected((s) => (additive ? (s.includes(id) ? s.filter((x) => x !== id) : [...s, id]) : [id]));
    setCollapsed(false);
  }, []);

  const selectEdge = useCallback((a: string, b: string) => {
    setSelected([]);
    setSelectedEdge({ a, b });
    setCollapsed(false);
  }, []);

  const findPath = async () => {
    if (selected.length !== 2) return;
    const g = await request({ mode: "path", ids: selected }, selected);
    if (g && !g.found) toast(t("No path (up to depth 6) between the two entities."));
  };
  const findCommon = async () => {
    if (selected.length < 2) return;
    const g = await request({ mode: "common", ids: selected }, selected);
    if (g && !g.found) toast(t("No common connections."));
  };
  const hide = () => {
    if (!selected.length) return;
    const gone = new Set(selected);
    const n = new Map([...nodes].filter(([id]) => !gone.has(id)));
    const e = new Map([...edges].filter(([, x]) => !gone.has(x.a) && !gone.has(x.b)));
    state.current = { nodes: n, edges: e };
    setNodes(n);
    setEdges(e);
    setSelected([]);
  };

  // Search: hits as a list; a click brings the entity with its strongest connections into the diagram.
  useEffect(() => {
    const q = search.trim();
    if (q.length < 2) {
      setHits(null);
      return;
    }
    const ac = new AbortController();
    const timer = window.setTimeout(() => {
      api
        .relations(baseQuery, { ...scope, mode: "search", q }, ac.signal)
        .then((g) => {
          if (ac.signal.aborted) return;
          setHits(g.nodes);
          setHitsError(null);
          setHitTotal(g.more ?? g.nodes.length);
        })
        .catch((e: Error) => {
          if (ac.signal.aborted) return;
          // Hits of the previous text must not stand below the new one.
          setHits([]);
          setHitTotal(0);
          setHitsError(e.message);
        });
    }, 220);
    return () => {
      window.clearTimeout(timer);
      ac.abort();
    };
  }, [search, baseQuery, scope]);

  const show = async (id: string, additive = false) => {
    setHits(null);
    await request({ mode: "neighbors", ids: [id], limit: NEIGHBOR_PAGE }, [id]);
    if (!state.current.nodes.has(id)) return;
    const type = state.current.nodes.get(id)!.type;
    setTypes((s) => (s.has(type) ? s : new Set([...s, type])));
    select(id, additive);
  };

  const curate = useCallback(
    async (change: RelChange, undo?: RelChange, done?: string) => {
      try {
        setCuration(await api.curateRelation(change));
        setCurationVersion((n) => n + 1);
        if (done)
          toast(
            done,
            undo
              ? {
                  label: t("Undo"),
                  run: () => {
                    void api
                      .curateRelation(undo)
                      .then((c) => {
                        setCuration(c);
                        setCurationVersion((n) => n + 1);
                      })
                      .catch((e: Error) => toast(e.message));
                  }
                }
              : undefined
          );
      } catch (e) {
        toast((e as Error).message);
      }
    },
    [toast]
  );

  const visibleNodes = useMemo(() => [...nodes.values()].filter((e) => types.has(e.type)), [nodes, types]);
  const visibleEdges = useMemo(() => {
    const ok = new Set(visibleNodes.map((e) => e.id));
    return [...edges.values()].filter((e) => ok.has(e.a) && ok.has(e.b));
  }, [edges, visibleNodes]);

  const csv = () => {
    const esc = (s: string) => (/^[=+\-@\t\r]/.test(s) ? `'${s}` : s).replace(/"/g, '""');
    const iso = (ms: number | null) => isoTime(ms);
    const cols = (e: RelEntity | undefined, id: string) => [e ? title(e) : id, id, e ? typeLabel(e) : "", e?.enriched ? t("derived") : ""];
    const lines = [
      [`# ${t("Relations")} · ${meta.name} · ${level === "person" ? t("Level: persons") : t("Level: identifiers")}${fromText || toText ? ` · ${fromText || "…"} – ${toText || "…"} (UTC)` : ""}`],
      ["Entity 1", "Entity 1 ID", "Entity 1 type", "Entity 1 provenance", "Entity 2", "Entity 2 ID", "Entity 2 type", "Entity 2 provenance", "Connection", "Count", "1 → 2", "2 → 1", "Conversations", "First (UTC)", "Last (UTC)", "Connection provenance"]
    ];
    for (const e of visibleEdges)
      lines.push([...cols(nodes.get(e.a), e.a), ...cols(nodes.get(e.b), e.b), edgeSummary(e), String(e.total), String(e.forward), String(e.backward), String(e.threads), iso(e.first), iso(e.last), e.enriched ? t("derived") : ""]);
    download("relations.csv", "﻿" + lines.map((l) => (l.length === 1 ? l[0]! : l.map((x) => `"${esc(x)}"`).join(";"))).join("\r\n") + "\r\n", "text/csv;charset=utf-8");
  };

  const typeName = (ty: EntityType) => (ty === "person" ? t("Person") : ty === "identifier" ? t("Identifier") : ty === "device" ? t("Device") : t("Place"));
  const selectedNodes = selected.map((id) => nodes.get(id)).filter((e): e is RelEntity => !!e);
  const edge = selectedEdge ? (edges.get(edgeKey(selectedEdge.a, selectedEdge.b)) ?? null) : null;

  const main = (
    <div className="rel">
      <header className="rel-head">
        <h3 className="rel-head__title">{t("Relations")}</h3>
        <span className="rel-head__stats">
          {loadError
            ? t("{entities} entities · {edges} connections · {messages} messages in the selection", { entities: "–", edges: "–", messages: "–" })
            : stats
            ? t("{entities} entities · {edges} connections · {messages} messages in the selection", { entities: formatCount(stats.entities), edges: formatCount(stats.connections), messages: formatCount(stats.messages) })
            : t("being computed …")}
        </span>
        <span className="rel-head__note" title={t("Persons, places and the device user are derived from the records; every connection leads to its evidence. The global filters (search, time, tags, lists, sources) apply to this view.")}>
          <span className="rel-enriched-mark" aria-hidden="true" /> {t("dashed = derived, not stated like this in the source")}
        </span>
      </header>
      <div className="rel-bar">
        <label className="rel-field">
          <span>{t("View")}</span>
          <select className="wb-input wb-input--select" value={mode} onChange={(e) => setMode(e.currentTarget.value as Mode)}>
            <option value="focus">{t("Case-relevant (focus)")}</option>
            <option value="top">{t("Most important (by volume)")}</option>
          </select>
        </label>
        <label className="rel-field">
          <span>{t("Level")}</span>
          <select className="wb-input wb-input--select" value={level} onChange={(e) => setLevel(e.currentTarget.value as Level)}>
            <option value="person">{t("Persons")}</option>
            <option value="identifier">{t("Identifiers separately")}</option>
          </select>
        </label>
        <label className="rel-field">
          <span>{t("From (UTC)")}</span>
          <DayInput value={fromText} onChange={setFromText} />
        </label>
        <label className="rel-field">
          <span>{t("To (UTC)")}</span>
          <DayInput value={toText} onChange={setToText} />
        </label>
        <label className="rel-field">
          <span>{t("Layout")}</span>
          <select className="wb-input wb-input--select" value={layoutMode} onChange={(e) => setLayoutMode(e.currentTarget.value as LayoutMode)}>
            <option value="organic">{t("organic")}</option>
            <option value="circle">{t("Circle")}</option>
            <option value="grid">{t("Grid")}</option>
          </select>
        </label>
        <label className="rel-field">
          <span>{t("Size")}</span>
          <select className="wb-input wb-input--select" value={sizeMode} onChange={(e) => setSizeMode(e.currentTarget.value as SizeMode)}>
            <option value="weight">{t("Volume")}</option>
            <option value="degree">{t("Number of connections")}</option>
            <option value="uniform">{t("uniform")}</option>
          </select>
        </label>
        <div className="rel-field rel-field--search">
          <span>{t("Search")}</span>
          <input
            className="wb-input"
            type="search"
            value={search}
            placeholder={t("Person, number, e-mail …")}
            aria-label={t("Search entity")}
            onInput={(e) => setSearch(e.currentTarget.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && hits?.[0]) void show(hits[0].id);
              if (e.key === "Escape") setHits(null);
            }}
          />
          {hits ? (
            <ul className="rel-hits" role="listbox" aria-label={t("Search hits")}>
              {hitsError !== null ? (
                <li className="rel-hits__empty" role="alert">
                  {t("Could not load the data.")} {hitsError}
                </li>
              ) : hits.length === 0 ? (
                <li className="rel-hits__empty">{t("No entity found.")}</li>
              ) : null}
              {hits.map((e) => (
                <li key={e.id}>
                  <button type="button" className="rel-hits__item" role="option" aria-selected="false" onClick={(ev) => void show(e.id, ev.shiftKey)}>
                    <Icon name={iconOf(e)} />
                    <span className="rel-hits__title">{title(e)}</span>
                    <span className="rel-hits__sub">{[typeLabel(e), subtitle(e)].filter(Boolean).join(" · ")}</span>
                  </button>
                </li>
              ))}
              {hitTotal > hits.length ? <li className="rel-hits__empty">{t("{n} more hits – refine the search", { n: formatCount(hitTotal - hits.length) })}</li> : null}
            </ul>
          ) : null}
        </div>
        <div className="rel-actions" role="group" aria-label={t("Actions")}>
          <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={selected.length !== 2} title={t("Show the shortest path between two selected entities")} onClick={() => void findPath()}>
            {t("Find path")}
          </button>
          <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={selected.length < 2} title={t("Show entities connected to all selected ones")} onClick={() => void findCommon()}>
            {t("Common")}
          </button>
          <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={!selected.length} title={t("Remove the selected entities from the diagram (the data stays)")} onClick={hide}>
            {t("Hide")}
          </button>
          <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={!visibleNodes.length} onClick={() => setFitSignal((n) => n + 1)}>
            {t("Fit")}
          </button>
          <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setReloadSignal((n) => n + 1)}>
            {t("Reset")}
          </button>
          <button type="button" className="ui-button ui-button--tonal ui-button--sm" disabled={!visibleEdges.length} title={t("Connections of the diagram as CSV")} onClick={csv}>
            {t("Export")}
          </button>
        </div>
      </div>
      <div className="rel-types" role="group" aria-label={t("Types")}>
        <span className="rel-types__label">{t("Types")}</span>
        {TYPES.map(([ty, icon]) => (
          <label key={ty} className={`rel-type rel-type--${ty}`}>
            <input
              type="checkbox"
              checked={types.has(ty)}
              onChange={(e) => {
                const next = new Set(types);
                if (e.currentTarget.checked) next.add(ty);
                else next.delete(ty);
                setTypes(next);
              }}
            />
            <Icon name={icon} />
            {typeName(ty)}
          </label>
        ))}
      </div>
      <div className="rel-stage">
        {loadError && !busy ? <LoadError message={loadError} onRetry={() => setReloadSignal((n) => n + 1)} /> : null}
        {stats && !nodes.size && !busy && !loadError ? <p className="rel-empty">{t("No connections in the selection. Change the filters or the period.")}</p> : null}
        <GraphCanvas
          nodes={visibleNodes}
          edges={visibleEdges}
          selected={selected}
          selectedEdge={selectedEdge ? edgeKey(selectedEdge.a, selectedEdge.b) : null}
          fixed={fixed}
          layoutMode={layoutMode}
          sizeMode={sizeMode}
          fitSignal={fitSignal}
          resetSignal={resetSignal}
          titleOf={title}
          subtitleOf={subtitle}
          onSelect={select}
          onSelectEdge={selectEdge}
          onExpand={(id) => void expand(id)}
          onClear={() => {
            setSelected([]);
            setSelectedEdge(null);
          }}
        />
        <div className="rel-legend" aria-label={t("Legend")}>
          {(
            [
              ["user", t("Device user")],
              ["person", t("Person")],
              ["tel", t("Phone number")],
              ["mail", t("Email")],
              ["name", t("Name/account")],
              ["device", t("Device")],
              ["place", t("Place")]
            ] as Array<[IconKey, string]>
          ).map(([icon, label]) => (
            <span key={icon} className={`rel-legend__item rel-legend__item--${icon}`}>
              <Icon name={icon} size={14} />
              {label}
            </span>
          ))}
          <span className="rel-legend__item">
            <span className="rel-enriched-mark" aria-hidden="true" />
            {t("dashed = derived")}
          </span>
        </div>
        <div className="rel-status">
          {busy ? <Busy variant="inline" label={t("being computed …")} delay={0} /> : loadError ? null : t("Double-click: more connections · Shift+click: multiple selection · {nodes} entities, {edges} connections", { nodes: formatCount(visibleNodes.length), edges: formatCount(visibleEdges.length) })}
        </div>
      </div>
    </div>
  );

  return (
    <ViewerLayout
      layoutClassName="analysis-layout--relations"
      mainClassName="rel-main"
      width={440}
      collapsed={collapsed}
      onCollapsed={setCollapsed}
      main={main}
      viewer={
        <RelationPanel
          query={baseQuery}
          scope={scope}
          nodes={nodes}
          selected={selectedNodes}
          edge={edge}
          curation={curation}
          readOnly={readOnly}
          fixed={fixed}
          titleOf={title}
          subtitleOf={subtitle}
          refresh={curationVersion}
          onCollapse={() => setCollapsed(true)}
          onExpand={(id, n) => void expand(id, n)}
          onShow={(id) => void show(id)}
          onSelectEdge={async (a, b) => {
            if (!state.current.nodes.has(a) || !state.current.nodes.has(b)) await request({ mode: "nodes", ids: [a, b] }, [a, b]);
            selectEdge(a, b);
          }}
          onFix={(id) =>
            setFixed((s) => {
              const next = new Set(s);
              if (!next.delete(id)) next.add(id);
              return next;
            })
          }
          onCurate={curate}
        />
      }
    />
  );
}
