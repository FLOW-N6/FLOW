import { VerifyChecks } from "./VerifyChecks";
import { filterPinned, setFilterPinned } from "../filterLayout";
import { tagLabel } from "./Annotations";
import { folderDescription, FolderFilterControl, folderSummary } from "./FolderFilter";
import { Fragment, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { api, type CaseMeta, type DescriptionInfo } from "../adapter";
import { formatCount } from "../format";
import { isAbort } from "../hooks";
import { ChevronRight, Icon } from "../icons";
import { ALL_NAV, appLabel, isOwnImporter, appOf, categoryLabel, DOCUMENT_KINDS, isMetadataOnly, isPictures, mediaFilterQuery, navQuery as navQueryOf, NO_MEDIA_FILTER, type MediaFilter, PLATFORM_LABELS, SYSTEM_APP, groupLabel, kindCategory, kindLabel, MEDIA_KINDS, type Nav } from "../model";
import { imageKindLabel, useApp, type CarvedMode, type CommentMode, type DeletedMode, type EnrichedMode, type KnownMode, type TagMode } from "../state";
import { useEnrichStatus } from "../ai/api";
import { t, tn } from "../i18n";
import { useSeedMark } from "../designs";

/** Width of the share bar under a count (CSS variable `--share`); nothing for 0. */
const share = (n: number, of: number) => ({ "--share": n > 0 && of > 0 ? `${Math.max(2, Math.round((n / of) * 100))}%` : "0%" }) as CSSProperties;

/** Folder a picture or video comes from, in words. */
const originLabel = (v: string) => (v === "camera" ? t("Own recordings") : v === "screenshot" ? t("Screenshots") : v === "received" ? t("Received (chats)") : v === "download" ? t("Downloads") : v === "" ? t("Other folders") : v);

/** The chosen filters of pictures and videos in words (empty: not set). */
export function mediaFilterTexts(f: MediaFilter): { origin: string; place: string } {
  return { origin: f.origin.map(originLabel).join(", "), place: f.place === "with" ? t("With position") : f.place === "without" ? t("Without position") : "" };
}

/**
 * Filters of pictures and videos that are no table column and must also hold in the tile view:
 * where the file comes from (read from its folder) and whether it carries a position. Everything
 * else about a picture (camera, software, capture time) is a column of the table view.
 */
function PictureFilters() {
  const { nav, meta, baseQuery, mediaFilter, setMediaFilter, countVersion } = useApp();
  const [origins, setOrigins] = useState<Array<{ value: string; count: number }> | null>(null);
  const [places, setPlaces] = useState<{ with: number; without: number } | null>(null);
  const scope = JSON.stringify({ ...baseQuery, ...navQueryOf(nav, meta) });
  useEffect(() => {
    let alive = true;
    // A newer selection aborts the counts of the previous one (the server stops them too).
    const ac = new AbortController();
    const base = JSON.parse(scope) as Record<string, string>;
    const q = (f: MediaFilter) => ({ ...base, ...mediaFilterQuery(nav, f) });
    // Each choice shows what the other filter leaves.
    api.values({ ...q({ ...mediaFilter, origin: [] }), column: "c.origin" }, ac.signal).then((r) => alive && setOrigins(r.values)).catch(() => alive && setOrigins(null));
    Promise.all([api.artifacts({ ...q({ ...mediaFilter, place: "with" }), limit: 1 }, ac.signal), api.artifacts({ ...q({ ...mediaFilter, place: "without" }), limit: 1 }, ac.signal)])
      .then(([a, b]) => alive && setPlaces({ with: a.total, without: b.total }))
      .catch(() => alive && setPlaces(null));
    return () => {
      alive = false;
      ac.abort();
    };
  }, [scope, JSON.stringify(mediaFilter), countVersion]);
  const active = mediaFilter.origin.length > 0 || mediaFilter.place !== "all";
  // Processed before capture data was read: nothing to choose from.
  const none = origins !== null && origins.every((o) => o.value === "") && places?.with === 0;
  const toggle = (v: string) => setMediaFilter({ ...mediaFilter, origin: mediaFilter.origin.includes(v) ? mediaFilter.origin.filter((x) => x !== v) : [...mediaFilter.origin, v] });
  return (
    <section className="kind-filters" aria-label={t("Filters for pictures and videos")}>
      <header>
        <strong>{t("Filters for pictures and videos")}</strong>
        {active ? (
          <button type="button" className="filter-section-reset" onClick={() => setMediaFilter(NO_MEDIA_FILTER)}>
            {t("Reset")}
          </button>
        ) : null}
      </header>
      {none ? (
        <p className="filter-control-hint">{t("This case holds no origin or capture data for its pictures: it was processed before they were read. Process the image again to filter by them.")}</p>
      ) : (
        <>
          <h4>{t("Origin")}</h4>
          {(origins ?? mediaFilter.origin.map((value) => ({ value, count: 0 }))).map((o) => (
            <label key={o.value} className={mediaFilter.origin.includes(o.value) ? "kind-filters__row kind-filters__row--on" : "kind-filters__row"}>
              <input type="checkbox" checked={mediaFilter.origin.includes(o.value)} onChange={() => toggle(o.value)} />
              <span>{originLabel(o.value)}</span>
              <em>{o.count ? formatCount(o.count) : ""}</em>
            </label>
          ))}
          <h4>{t("Position")}</h4>
          {(["all", "with", "without"] as const).map((p) => (
            <label key={p} className={mediaFilter.place === p && p !== "all" ? "kind-filters__row kind-filters__row--on" : "kind-filters__row"}>
              <input type="radio" name="media-place" checked={mediaFilter.place === p} onChange={() => setMediaFilter({ ...mediaFilter, place: p })} />
              <span>{p === "all" ? t("all") : p === "with" ? t("With position") : t("Without position")}</span>
              <em>{p === "all" || !places ? "" : formatCount(places[p])}</em>
            </label>
          ))}
        </>
      )}
    </section>
  );
}

function Section(props: { id: string; title: string; summary: string; active?: boolean; count?: number; open: boolean; onToggle: () => void; onReset?: () => void; children?: ReactNode }) {
  const { id, title, summary, active, count, open, onToggle, onReset, children } = props;
  return (
    <section className={["filter-section", active ? "filter-section--active" : "", open ? "filter-section--open" : ""].filter(Boolean).join(" ")} data-filter-id={id}>
      <button type="button" className="filter-section-header" onClick={onToggle} aria-expanded={open}>
        <span className="filter-section-chevron" aria-hidden="true">
          <ChevronRight />
        </span>
        <span className="filter-section-title">{title}</span>
        <span className="filter-section-summary">{summary}</span>
        {/* Number of active filters of the section; nothing when none is set. */}
        {active ? (
          <span className="filter-section-count" title={tn(count ?? 1, "{n} active filter", "{n} active filters")}>
            {count ?? 1}
          </span>
        ) : null}
      </button>
      {open ? (
        <div className="filter-section-body">
          {onReset ? (
            <button type="button" className="filter-section-reset" onClick={onReset}>
              {t("Reset")}
            </button>
          ) : null}
          {children}
        </div>
      ) : null}
    </section>
  );
}

type DescNode = { id: string; title: string; count: number; dups: number; alerts: number; seed: boolean; local: boolean; status: string; platform: string | null; metaOnly: boolean };
/** Collections of one app within a category (see `appOf`); the system-trace node collects several. */
type AppNode = { key: string; label: string; count: number; dups: number; alerts: number; descs: DescNode[]; system: boolean };
type CatNode = {
  key: string;
  label: string;
  count: number;
  /** Merged duplicates not counted (ADR 0072), for the tooltip. */
  dups: number;
  alerts: number;
  descs: DescNode[];
  apps: AppNode[];
  /** Collections from more than one platform: rows show the platform. */
  multiPlatform: boolean;
  /** File type: a leaf without collections. */
  leaf?: boolean;
};
type Tree = Array<{ key: string; label: string; count: number; dups: number; alerts: number; categories: CatNode[] }>;
type TreeItem = { descriptionId: string; count: number; alerts?: number; duplicates?: number };

type KindCounts = { kinds: Record<string, number>; groups: Record<string, number> };

function buildTree(meta: CaseMeta, items: TreeItem[], kc: KindCounts): Tree {
  const by = new Map(items.map((i) => [i.descriptionId, i]));
  const kindNodes = (kinds: readonly string[]): CatNode[] =>
    kinds.map((k) => ({ key: kindCategory(k), label: kindLabel(k), count: kc.kinds[k] ?? 0, dups: 0, alerts: 0, descs: [], apps: [], multiPlatform: false, leaf: true })).filter((c) => c.count > 0);
  // Descriptions per group and category, in one pass (not one pass over all ~900 per category).
  const inCategory = new Map<string, DescriptionInfo[]>();
  for (const d of meta.descriptions) {
    if (d.hidden) continue;
    const k = `${d.group}\u0000${d.category}`;
    const list = inCategory.get(k);
    if (list) list.push(d);
    else inCategory.set(k, [d]);
  }
  return meta.groups.map((g) => {
    const byCategory = g.categories
      .map((c) => {
        const apps = new Map<string, AppNode>();
        const descs: DescNode[] = [];
        for (const d of inCategory.get(`${g.key}\u0000${c.key}`) ?? []) {
          const count = by.get(d.id)?.count ?? 0;
          if (count <= 0) continue;
          const node: DescNode = { id: d.id, title: d.title, count, dups: by.get(d.id)?.duplicates ?? 0, alerts: by.get(d.id)?.alerts ?? 0, seed: d.seed, local: !!d.local, status: d.status, platform: d.platform, metaOnly: isMetadataOnly(d) };
          descs.push(node);
          const a = appOf(d);
          const app = apps.get(a.key) ?? { key: a.key, label: a.label, count: 0, dups: 0, alerts: 0, descs: [], system: a.key === SYSTEM_APP };
          app.count += node.count;
          app.dups += node.dups;
          app.alerts += node.alerts;
          app.descs.push(node);
          apps.set(a.key, app);
        }
        // Within an app: collections with content first, then those with metadata only; each by size.
        const byCount = (a: DescNode, b: DescNode) => Number(a.metaOnly) - Number(b.metaOnly) || b.count - a.count || a.title.localeCompare(b.title);
        descs.sort(byCount);
        const appList = [...apps.values()];
        for (const a of appList) a.descs.sort(byCount);
        // Apps by size; apps with metadata only and the system traces at the end.
        const rank = (a: AppNode) => (a.system ? 2 : a.descs.every((d) => d.metaOnly) ? 1 : 0);
        appList.sort((a, b) => rank(a) - rank(b) || b.count - a.count || a.label.localeCompare(b.label));
        const multiPlatform = new Set(descs.map((d) => d.platform)).size > 1;
        return { key: c.key, label: c.label, count: descs.reduce((s, d) => s + d.count, 0), dups: descs.reduce((s, d) => s + d.dups, 0), alerts: descs.reduce((s, d) => s + d.alerts, 0), descs, apps: appList, multiPlatform };
      })
      .filter((c) => c.count > 0);
    const alerts = byCategory.reduce((s, c) => s + c.alerts, 0);
    // "Media" and "Documents" are organized by file type instead of collection: that way chat
    // attachments also appear under images, videos, audio or the matching document type. A record with
    // two file types counts in both; the group's count therefore comes separately from the adapter.
    if (g.key === "media") return { key: g.key, label: g.label, count: kc.groups.media ?? 0, dups: 0, alerts, categories: kindNodes(MEDIA_KINDS) };
    if (g.key === "documents")
      return { key: g.key, label: g.label, count: kc.groups.documents ?? 0, dups: 0, alerts, categories: [...kindNodes(DOCUMENT_KINDS), ...byCategory.filter((c) => c.key !== "documents")] };
    return { key: g.key, label: g.label, count: byCategory.reduce((s, c) => s + c.count, 0), dups: byCategory.reduce((s, c) => s + c.dups, 0), alerts, categories: byCategory };
  });
}

// Deleted records are not shown separately in the tree; the filter "Deleted" leads to them.
const countTitle = (n: number, dups = 0) =>
  tn(n, "{count} record (with active filters)", "{count} records (with active filters)", { count: formatCount(n) }) +
  (dups > 0 ? ` · ${tn(dups, "+{count} duplicate merged", "+{count} duplicates merged", { count: formatCount(dups) })}` : "");


/** Hits of "Highlight" lists (list matching) next to the counter. */
function AlertMark({ n }: { n: number }) {
  if (n <= 0) return null;
  const label = tn(n, "{count} list hits", "{count} list hits", { count: formatCount(n) });
  return (
    <span className="wb-list-hit wb-list-hit--alert wb-alert-count" aria-label={label} title={label}>
      {formatCount(n)}
    </span>
  );
}

/** Label of a collection row: title, platform (when the category mixes platforms) and marks. */
function DescLabel({ d, platform }: { d: DescNode; platform: boolean }) {
  return (
    <span className="rail__desc-label">
      <span className="rail__desc-title">{d.title}</span>
      {platform && d.platform ? <small className="rail__platform">{PLATFORM_LABELS[d.platform] ?? d.platform}</small> : null}
      {d.metaOnly ? <MetaOnlyMark /> : null}
      {d.local ? <em className="wb-seed-mark wb-seed-mark--local">{isOwnImporter(d.id) ? t("own") : t("local")}</em> : d.seed ? <SeedDot /> : null}
    </span>
  );
}

/** Quiet mark of a collection whose description is not yet verified against real data; off via the settings. */
function SeedDot() {
  if (!useSeedMark()) return null;
  const label = t("Seed – not verified against real data");
  return <i className="wb-seed-dot" role="img" aria-label={label} title={label} />;
}

function MetaOnlyMark() {
  return (
    <em className="wb-seed-mark wb-seed-mark--meta" title={t("No message content, only metadata (who, when, with whom)")}>
      {t("metadata only")}
    </em>
  );
}

const descTitle = (d: DescNode, seedMark: boolean) => (d.seed && !d.local && seedMark ? t("{id} — Seed: not verified against real data", { id: d.id }) : d.id);

function CategoryTree() {
  const seedMark = useSeedMark();
  const { nav, setNav, baseQuery, countVersion, meta, view, setView } = useApp();
  const [items, setItems] = useState<TreeItem[]>([]);
  const [kindCounts, setKindCounts] = useState<KindCounts>({ kinds: {}, groups: {} });
  const [openGroups, setOpenGroups] = useState<Set<string>>(new Set([nav.group]));
  const [openCats, setOpenCats] = useState<Set<string>>(new Set());
  const [openApps, setOpenApps] = useState<Set<string>>(new Set());
  /** The counts of the current selection failed to load: shown as "–", not as the old (or zero) numbers. */
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);

  // Layout effect: the counts are requested right after the commit, not after the first paint.
  useLayoutEffect(() => {
    let alive = true;
    const ac = new AbortController();
    api
      .tree(baseQuery, ac.signal)
      .then((r) => {
        if (!alive) return;
        setFailed(false);
        setItems(r.items);
        setKindCounts({ kinds: r.kinds ?? {}, groups: r.groups ?? {} });
      })
      .catch((e: Error) => {
        if (alive && !isAbort(e)) setFailed(true);
      });
    return () => {
      alive = false;
      ac.abort();
    };
  }, [baseQuery, countVersion, attempt]);
  const fc = (n: number) => (failed ? "–" : formatCount(n));
  const sh = (n: number, of: number) => share(failed ? 0 : n, of);

  const tree = useMemo(() => buildTree(meta, items, kindCounts), [items, meta, kindCounts]);
  // Records, not the group sum: media and documents count by file type, where one record can count
  // twice (two file types, or a chat attachment that also sits in its chat collection).
  const total = items.reduce((s, i) => s + i.count, 0);
  const go = (n: Nav) => {
    setNav(n);
    if (view !== "data") setView("data");
  };
  const toggle = (set: Set<string>, key: string, on?: boolean) => {
    const next = new Set(set);
    if (on ?? !next.has(key)) next.add(key);
    else next.delete(key);
    return next;
  };
  // A selection from outside (relations, agent, command palette) opens its path once; afterwards every
  // level can be collapsed again – the selection does not hold it open.
  useEffect(() => {
    if (nav.group === "all") return;
    setOpenGroups((s) => (s.has(nav.group) ? s : new Set([nav.group])));
    if (!nav.category) return;
    const catKey = `${nav.group}/${nav.category}`;
    setOpenCats((s) => (s.has(catKey) ? s : new Set([catKey])));
    const d = nav.description ? meta.descriptions.find((x) => x.id === nav.description) : undefined;
    const app = nav.app ?? (d ? appOf(d).key : null);
    if (app) setOpenApps((s) => (s.has(`${catKey}/${app}`) ? s : toggle(s, `${catKey}/${app}`, true)));
  }, [nav, meta]);
  /** The caret only folds; the row itself selects (and folds when it is the selection already). */
  const caret = (open: boolean, className: string, onToggle: () => void) => (
    <span
      className={open ? `${className} ${className}--open rail__caret-hit` : `${className} rail__caret-hit`}
      aria-hidden="true"
      onClick={(e) => {
        e.stopPropagation();
        onToggle();
      }}
    >
      <Icon name="caretDown" />
    </span>
  );

  return (
    <div className="rail__artifact-nav">
      {failed ? (
        <p className="rail__count-error" role="alert">
          {t("Counts could not be loaded.")}{" "}
          <button type="button" className="st-link" onClick={() => setAttempt((n) => n + 1)}>
            {t("Try again")}
          </button>
        </p>
      ) : null}
      <div className="rail__artifact-group">
        <div className="rail__artifact-header">
          <button
            type="button"
            className={nav.group === "all" ? "rail__artifact-button rail__artifact-button--active" : "rail__artifact-button"}
            aria-label={t("All ({count})", { count: fc(total) })}
            title={t("All records in the case")}
            onClick={() => go(ALL_NAV)}
          >
            <span className="rail__artifact-glyph">
              <span className="st-dot" data-group="all" />
            </span>
            <span className="rail__artifact-copy">
              <strong>{t("All")}</strong>
            </span>
            <span className="rail__artifact-count" title={countTitle(total)} style={sh(total, total)}>
              {fc(total)}
            </span>
          </button>
        </div>
      </div>
      {tree.map((grp) => {
        const open = openGroups.has(grp.key);
        const active = nav.group === grp.key;
        return (
          <div key={grp.key} className={grp.count ? "rail__artifact-group" : "rail__artifact-group rail__artifact-group--empty"}>
            <div className="rail__artifact-header">
              <button
                type="button"
                className={active ? "rail__artifact-button rail__artifact-button--active" : "rail__artifact-button"}
                data-group={grp.key}
                aria-expanded={open}
                aria-label={`${grp.label} (${fc(grp.count)})`}
                title={open ? t("Hide subgroups") : t("Show subgroups")}
                onClick={() => {
                  if (!active || nav.category) {
                    go({ group: grp.key, category: null, description: null });
                    // Only the chosen branch stays open: the list does not grow with every click.
                    setOpenGroups(new Set([grp.key]));
                    setOpenCats(new Set());
                  } else {
                    setOpenGroups(toggle(openGroups, grp.key));
                  }
                }}
              >
                <span className="rail__artifact-glyph">
                  <span className="st-dot" data-group={grp.key} />
                </span>
                <span className="rail__artifact-copy">
                  <strong title={grp.label}>{grp.label}</strong>
                </span>
                <span className="rail__artifact-count" title={countTitle(grp.count, grp.dups)} style={sh(grp.count, total)}>
                  {fc(grp.count)}
                  <AlertMark n={grp.alerts} />
                </span>
                {caret(open, "rail__artifact-caret", () => setOpenGroups(toggle(openGroups, grp.key)))}
              </button>
            </div>
            {open && grp.categories.length > 0 ? (
              <div className="rail__artifact-items">
                {grp.categories.map((cat) => {
                  const catKey = `${grp.key}/${cat.key}`;
                  const catOpen = openCats.has(catKey);
                  const catActive = active && nav.category === cat.key && nav.description === null && !nav.app;
                  // A subgroup with exactly one collection of the same name ("Calls › Calls") appears only once.
                  const only = cat.descs.length === 1 && cat.descs[0].title === cat.label ? cat.descs[0] : null;
                  if (cat.leaf)
                    return (
                      <div key={cat.key} className="rail__artifact-subgroup">
                        <button
                          type="button"
                          className={catActive ? "rail__artifact-subgroup-title rail__artifact-subgroup-title--active" : "rail__artifact-subgroup-title"}
                          title={t("All records with a file of this kind, including message attachments")}
                          onClick={() => go({ group: grp.key, category: cat.key, description: null })}
                        >
                          <span>{cat.label}</span>
                          <strong className="rail__artifact-subgroup-count" title={countTitle(cat.count, cat.dups)} style={sh(cat.count, grp.count)}>
                            {fc(cat.count)}
                          </strong>
                          <span className="rail__artifact-subgroup-caret" aria-hidden="true" />
                        </button>
                      </div>
                    );
                  if (only)
                    return (
                      <div key={cat.key} className="rail__artifact-subgroup">
                        <button
                          type="button"
                          className={active && nav.category === cat.key ? "rail__artifact-subgroup-title rail__artifact-subgroup-title--active" : "rail__artifact-subgroup-title"}
                          title={descTitle(only, seedMark)}
                          onClick={() => go({ group: grp.key, category: cat.key, description: only.id })}
                        >
                          <span>
                            {cat.label}
                            {only.local ? <em className="wb-seed-mark wb-seed-mark--local">{isOwnImporter(only.id) ? t("own") : t("local")}</em> : only.seed ? <SeedDot /> : null}
                          </span>
                          <AlertMark n={cat.alerts} />
                          <strong className="rail__artifact-subgroup-count" title={countTitle(cat.count, cat.dups)} style={sh(cat.count, grp.count)}>
                            {fc(cat.count)}
                          </strong>
                          <span className="rail__artifact-subgroup-caret" aria-hidden="true" />
                        </button>
                      </div>
                    );
                  return (
                    <div key={cat.key} className="rail__artifact-subgroup">
                      <button
                        type="button"
                        aria-expanded={catOpen}
                        title={catOpen ? t("Hide collections") : t("Show collections")}
                        className={catActive ? "rail__artifact-subgroup-title rail__artifact-subgroup-title--active" : "rail__artifact-subgroup-title"}
                        onClick={() => {
                          if (!catActive) {
                            go({ group: grp.key, category: cat.key, description: null });
                            setOpenCats(new Set([catKey]));
                          } else {
                            setOpenCats(toggle(openCats, catKey));
                          }
                        }}
                      >
                        <span>
                          {cat.label}
                          {cat.descs.some((d) => d.local) ? <em className="wb-seed-mark wb-seed-mark--local">{t("local")}</em> : null}
                        </span>
                        <AlertMark n={cat.alerts} />
                        <strong className="rail__artifact-subgroup-count" title={countTitle(cat.count, cat.dups)} style={sh(cat.count, grp.count)}>
                          {fc(cat.count)}
                        </strong>
                        {caret(catOpen, "rail__artifact-subgroup-caret", () => setOpenCats(toggle(openCats, catKey)))}
                      </button>
                      {catOpen
                        ? cat.apps.map((app) => {
                            const descRow = (d: DescNode, nested: boolean) => (
                              <button
                                key={d.id}
                                type="button"
                                className={["rail__artifact-item", nested ? "rail__artifact-item--nested" : "", nav.description === d.id ? "rail__artifact-item--active" : ""].filter(Boolean).join(" ")}
                                title={descTitle(d, seedMark)}
                                onClick={() => go({ group: grp.key, category: cat.key, description: d.id, app: nested ? app.key : null })}
                              >
                                <DescLabel d={d} platform={cat.multiPlatform} />
                                <AlertMark n={d.alerts} />
                                <strong title={countTitle(d.count, d.dups)}>{fc(d.count)}</strong>
                              </button>
                            );
                            // An app with a single collection stays one row, as before; so do all rows when the
                            // category holds only one app (the app level would add nothing).
                            if (cat.apps.length === 1) return <Fragment key={app.key}>{app.descs.map((d) => descRow(d, false))}</Fragment>;
                            if (app.descs.length === 1 && !app.system) return descRow(app.descs[0], false);
                            const appKey = `${catKey}/${app.key}`;
                            const appActive = active && nav.category === cat.key && nav.app === app.key && !nav.description;
                            const appOpen = openApps.has(appKey);
                            return (
                              <Fragment key={app.key}>
                                <button
                                  type="button"
                                  aria-expanded={appOpen}
                                  className={["rail__artifact-item", "rail__artifact-item--app", appActive ? "rail__artifact-item--active" : ""].filter(Boolean).join(" ")}
                                  title={app.system ? t("Traces of other apps recorded by the operating system") : appOpen ? t("Hide collections") : t("Show collections")}
                                  onClick={() => {
                                    if (!appActive) {
                                      go({ group: grp.key, category: cat.key, description: null, app: app.key });
                                      setOpenApps(toggle(openApps, appKey, true));
                                    } else {
                                      setOpenApps(toggle(openApps, appKey));
                                    }
                                  }}
                                >
                                  <span className="rail__desc-label">
                                    <span className="rail__desc-title">{app.label}</span>
                                    {app.descs.every((d) => d.metaOnly) ? <MetaOnlyMark /> : null}
                                  </span>
                                  <AlertMark n={app.alerts} />
                                  <strong title={countTitle(app.count, app.dups)}>{fc(app.count)}</strong>
                                  {caret(appOpen, "rail__artifact-subgroup-caret", () => setOpenApps(toggle(openApps, appKey)))}
                                </button>
                                {appOpen ? app.descs.map((d) => descRow(d, true)) : null}
                              </Fragment>
                            );
                          })
                        : null}
                    </div>
                  );
                })}
              </div>
            ) : null}
          </div>
        );
      })}
    </div>
  );
}

/** Details on the case (case file, hashes, counters); appears at the case name in the header. */
export function CaseInfo() {
  const { meta } = useApp();
  const m = meta.meta;
  const skipped = meta.skippedDescriptions ?? [];
  const rows: Array<[string, string, string?]> = [
    ["Case-File", meta.name],
    ["SHA-256", meta.caseSha256 ?? (meta.caseSha256Pending ? t("being computed …") : (meta.caseSha256Error ?? "–"))],
    // Integrity: the case file against the SHA-256 its run report recorded when it was written.
    ...(meta.caseSha256Expected
      ? [
          [
            t("Run report"),
            meta.caseSha256Verified === true ? t("SHA-256 matches run.json") : meta.caseSha256Verified === false ? t("SHA-256 differs from run.json ({sha})", { sha: meta.caseSha256Expected }) : t("being computed …")
          ] as [string, string]
        ]
      : []),
    [t("Image"), m.image_kind ? imageKindLabel(m.image_kind) : "–"],
    [t("Image hash"), m.image_hash || "–"],
    ["Engine", m.engine_version ?? "–"],
    [t("Catalog"), m.catalog_commit ?? "–"],
    // ADR 0078: descriptions this FLOW could not read; their artifact types are missing from the case.
    ...(skipped.length
      ? [[t("Skipped descriptions"), `${formatCount(skipped.length)} · ${t("need a newer FLOW")}`, skipped.map((d) => d.id).join("\n")] as [string, string, string]]
      : []),
    [t("Created"), m.created_at ?? "–"],
    [t("Records"), formatCount(meta.totals.artifacts)],
    [t("Source files"), formatCount(meta.totals.sourceFiles)],
    [t("Media"), formatCount(meta.totals.media)],
    [t("Conversion errors"), formatCount(meta.totals.errors)],
    ["Sidecar", meta.notes.path ?? "–"],
    [t("Image for raw data"), meta.image.path ?? t("not specified")]
  ];
  return (
    <>
      <div className="key-value-list wb-case-info">
        {rows.map(([k, v, title]) => (
          <div key={k} className="key-value-list__row">
            <span>{k}</span>
            <strong title={title ?? v}>{v}</strong>
          </div>
        ))}
      </div>
      {meta.mode === "server" ? <VerifyChecks /> : null}
    </>
  );
}

const tagModes = (): Array<[TagMode, string]> => [
  ["all", t("All (no filter)")],
  ["any", t("Has any tag")],
  ["none", t("Has no tag")],
  ["with", t("Has selected tags …")],
  ["without", t("Without selected tags …")]
];

export function TagFilterControl({ onDone }: { onDone?: () => void }) {
  const { tags, tagFilter, setTagFilter } = useApp();
  const [mode, setMode] = useState<TagMode>(tagFilter.mode);
  const [ids, setIds] = useState<number[]>(tagFilter.ids);
  // The control exists twice at once (filter panel and popover at the table header): with the same
  // `name` both would be one radio group, and choosing in one would clear the display in the other.
  const group = useId();
  // Adopt the shared filter when it is changed elsewhere (second instance, reset …).
  useEffect(() => {
    setMode(tagFilter.mode);
    setIds(tagFilter.ids);
  }, [tagFilter.mode, tagFilter.ids.join()]);
  const changed = mode !== tagFilter.mode || ids.join() !== tagFilter.ids.join();
  return (
    <div className="annotation-filter annotation-filter--embedded">
      <section className="annotation-filter__section">
        <h4>{t("Tags")}</h4>
        <div className="annotation-filter__radio-group">
          {tagModes().map(([m, label]) => (
            <label key={m} className="annotation-filter__radio">
              <input type="radio" name={`tag-mode-${group}`} checked={mode === m} onChange={() => setMode(m)} />
              <span>{label}</span>
            </label>
          ))}
        </div>
        {mode === "with" || mode === "without" ? (
          <div className="annotation-filter__include">
            {tags.length === 0 ? (
              <div className="annotation-filter__empty">{t("No tags in the library.")}</div>
            ) : (
              <ul className="annotation-filter__tag-list">
                {tags.map((tag) => {
                  const selected = ids.includes(tag.id);
                  return (
                    <li key={tag.id}>
                      <button
                        type="button"
                        className={`annotation-filter__tag-row ${selected ? "is-selected" : ""}`}
                        onClick={() => setIds(selected ? ids.filter((i) => i !== tag.id) : [...ids, tag.id])}
                      >
                        <span className="annotation-filter__tag-dot" style={{ backgroundColor: tag.color }} />
                        <span className="annotation-filter__tag-label">{tagLabel(tag.name)}</span>
                        {selected ? <span className="annotation-filter__tag-check">✓</span> : null}
                      </button>
                    </li>
                  );
                })}
              </ul>
            )}
          </div>
        ) : null}
      </section>
      <div className="annotation-filter__footer">
        <button
          type="button"
          className="annotation-filter__clear"
          disabled={tagFilter.mode === "all" && mode === "all"}
          onClick={() => {
            setMode("all");
            setIds([]);
            setTagFilter({ mode: "all", ids: [] });
            onDone?.();
          }}
        >
          {t("Reset")}
        </button>
        <button
          type="button"
          className="annotation-filter__apply"
          disabled={!changed || ((mode === "with" || mode === "without") && ids.length === 0)}
          onClick={() => {
            setTagFilter({ mode, ids: mode === "with" || mode === "without" ? ids : [] });
            onDone?.();
          }}
        >
          {t("Apply")}
        </button>
      </div>
    </div>
  );
}

const commentModes = (): Array<[CommentMode, string]> => [
  ["all", t("All (no filter)")],
  ["any", t("Has a comment")],
  ["none", t("Has no comment")]
];

const deletedModes = (): Array<[DeletedMode, string]> => [
  ["all", t("Include")],
  ["only", t("Deleted only")],
  ["exclude", t("Hide")]
];

const carvedModes = (): Array<[CarvedMode, string]> => [
  ["all", t("Include")],
  ["only", t("Carved only")],
  ["exclude", t("Hide carved")],
  ["nofragments", t("Hide fragments")]
];

const enrichedModes = (): Array<[EnrichedMode, string]> => [
  ["all", t("All records")],
  ["transcript", t("Only with transcript")],
  ["translation", t("Only with translation")]
];

/** AI enrichment (ADR 0071): records whose voice message has a transcript or whose text has a
 *  translation. Only shown when the sidecar has enrichment. */
export function EnrichedFilterControl() {
  const { enrichedMode, setEnrichedMode } = useApp();
  return (
    <div className="annotation-filter annotation-filter--embedded">
      <section className="annotation-filter__section">
        <p className="filter-control-hint">{t("Transcripts and translations are enriched values from a model (✦); the search also finds words in them.")}</p>
        <div className="annotation-filter__radio-group" role="radiogroup" aria-label={t("AI enrichment")}>
          {enrichedModes().map(([m, label]) => (
            <label key={m} className="annotation-filter__radio">
              <input type="radio" name="enriched-mode" checked={enrichedMode === m} onChange={() => setEnrichedMode(m)} />
              <span>{label}</span>
            </label>
          ))}
        </div>
      </section>
    </div>
  );
}

/** Deleted records (recovered from earlier states): show as well, only these, hide.
 *  Below, independently, the selection for carved files (ADR 0028). */
export function DeletedFilterControl() {
  const { deletedMode, setDeletedMode, carvedMode, setCarvedMode } = useApp();
  return (
    <div className="annotation-filter annotation-filter--embedded">
      <section className="annotation-filter__section">
        <p className="filter-control-hint">{t("Records that only exist in an earlier state of the source (e.g. in the SQLite WAL).")}</p>
        <div className="annotation-filter__radio-group">
          {deletedModes().map(([m, label]) => (
            <label key={m} className="annotation-filter__radio">
              <input type="radio" name="deleted-mode" checked={deletedMode === m} onChange={() => setDeletedMode(m)} />
              <span>{label}</span>
            </label>
          ))}
        </div>
      </section>
      <section className="annotation-filter__section">
        <h4>{t("Carving")}</h4>
        <p className="filter-control-hint">{t("Files found in the unallocated space of the disk (without name and times); fragments are incomplete.")}</p>
        <div className="annotation-filter__radio-group" role="radiogroup" aria-label={t("Carving")}>
          {carvedModes().map(([m, label]) => (
            <label key={m} className="annotation-filter__radio">
              <input type="radio" name="carved-mode" checked={carvedMode === m} onChange={() => setCarvedMode(m)} />
              <span>{label}</span>
            </label>
          ))}
        </div>
      </section>
    </div>
  );
}

const knownModes = (): Array<[KnownMode, string]> => [
  ["all", t("Include")],
  ["exclude", t("Hide")],
  ["only", t("Known only")]
];

/** List matching (ADR 0019): hits of individual lists, all alert hits, known files. */
export function ListFilterControl() {
  const { lists, listFilter, setListFilter, alertsOnly, setAlertsOnly, knownMode, setKnownMode, setView } = useApp();
  const hasKnown = lists.some((l) => l.policy === "known");
  const toggle = (id: number) => {
    const ids = listFilter.ids.includes(id) ? listFilter.ids.filter((x) => x !== id) : [...listFilter.ids, id];
    setListFilter({ ...listFilter, ids });
  };
  if (lists.length === 0)
    return (
      <span className="filter-control-empty">
        {t("No lists.")}{" "}
        <button type="button" className="reports-link-button" onClick={() => setView("lists")}>
          {t("Open list matching")}
        </button>
      </span>
    );
  return (
    <div className="annotation-filter annotation-filter--embedded">
      <section className="annotation-filter__section">
        <label className="annotation-filter__radio">
          <input type="checkbox" checked={alertsOnly} onChange={(e) => setAlertsOnly(e.currentTarget.checked)} />
          <span>{t("Only hits of “Highlight” lists")}</span>
        </label>
      </section>
      <section className="annotation-filter__section">
        <h4>{t("Lists")}</h4>
        <div className="annotation-filter__radio-group">
          <label className="annotation-filter__radio">
            <input type="radio" name="list-mode" checked={listFilter.mode === "with"} onChange={() => setListFilter({ ...listFilter, mode: "with" })} />
            <span>{t("With hit in")}</span>
          </label>
          <label className="annotation-filter__radio">
            <input type="radio" name="list-mode" checked={listFilter.mode === "without"} onChange={() => setListFilter({ ...listFilter, mode: "without" })} />
            <span>{t("Without hit in")}</span>
          </label>
        </div>
        {lists.map((l) => (
          <label key={l.id} className="annotation-filter__radio">
            <input type="checkbox" checked={listFilter.ids.includes(l.id)} onChange={() => toggle(l.id)} />
            <span>
              {l.name} <span className="list-match__muted">({formatCount(l.hits)})</span>
            </span>
          </label>
        ))}
      </section>
      {hasKnown ? (
        <section className="annotation-filter__section">
          <h4>{t("Known files")}</h4>
          <div className="annotation-filter__radio-group">
            {knownModes().map(([m, label]) => (
              <label key={m} className="annotation-filter__radio">
                <input type="radio" name="known-mode" checked={knownMode === m} onChange={() => setKnownMode(m)} />
                <span>{label}</span>
              </label>
            ))}
          </div>
        </section>
      ) : null}
    </div>
  );
}

export function CommentFilterControl({ onDone }: { onDone?: () => void }) {
  const { commentFilter, setCommentFilter } = useApp();
  const [mode, setMode] = useState<CommentMode>(commentFilter);
  const group = useId();
  useEffect(() => setMode(commentFilter), [commentFilter]);
  return (
    <div className="annotation-filter annotation-filter--embedded">
      <section className="annotation-filter__section">
        <h4>{t("Comments")}</h4>
        <div className="annotation-filter__radio-group">
          {commentModes().map(([m, label]) => (
            <label key={m} className="annotation-filter__radio">
              <input type="radio" name={`comment-mode-${group}`} checked={mode === m} onChange={() => setMode(m)} />
              <span>{label}</span>
            </label>
          ))}
        </div>
      </section>
      <div className="annotation-filter__footer">
        <button
          type="button"
          className="annotation-filter__clear"
          disabled={commentFilter === "all" && mode === "all"}
          onClick={() => {
            setMode("all");
            setCommentFilter("all");
            onDone?.();
          }}
        >
          {t("Reset")}
        </button>
        <button
          type="button"
          className="annotation-filter__apply"
          disabled={mode === commentFilter}
          onClick={() => {
            setCommentFilter(mode);
            onDone?.();
          }}
        >
          {t("Apply")}
        </button>
      </div>
    </div>
  );
}

// Filter panel: "pinned" and width, remembered per browser (like the other display settings).
const WIDTH_KEY = "flown6.filterWidth";
const WIDTH_DEFAULT = 300;
/** Like `min-width` in the CSS. */
const WIDTH_MIN = 280;
const WIDTH_STEP = 16;
/** At most half the window, so the workspace stays usable. */
const widthMax = () => Math.max(WIDTH_MIN, Math.min(720, Math.floor(window.innerWidth / 2)));
const clampWidth = (w: number) => Math.round(Math.min(widthMax(), Math.max(WIDTH_MIN, w)));

/** Pinned filter panel (`filterLayout.ts`). */
export { filterPinned };
function readWidth(): number {
  try {
    const w = Number(localStorage.getItem(WIDTH_KEY));
    return Number.isFinite(w) && w > 0 ? clampWidth(w) : WIDTH_DEFAULT;
  } catch {
    return WIDTH_DEFAULT;
  }
}
function remember(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    // without storage it applies only to this session
  }
}

/**
 * The filters that act on the shown records, each with its text and a way to remove it, and the
 * short texts of the sections. One list for the filter panel and for a view without a hit (`NoHits`).
 */
export function useActiveFilters() {
  const app = useApp();
  const { meta, tagFilter, setTagFilter, commentFilter, setCommentFilter, tags, search, setSearch, errorsOnly, setErrorsOnly, bookmarkedOnly, setBookmarkedOnly, deletedMode, setDeletedMode, carvedMode, setCarvedMode, lists, listFilter, setListFilter, alertsOnly, setAlertsOnly, knownMode, setKnownMode } = app;
  const picturesShown = isPictures(app.nav) && app.view === "data";
  const tagSummary =
    tagFilter.mode === "all"
      ? "—"
      : tagFilter.mode === "any"
        ? t("with tag")
        : tagFilter.mode === "none"
          ? t("without tag")
          : tagFilter.ids.map((id) => tags.find((tag) => tag.id === id)?.name ?? "?").join(", ");
  const commentSummary = commentFilter === "all" ? "—" : commentFilter === "any" ? t("with comment") : t("without comment");
  const active: Array<{ key: string; label: string; value: string; remove: () => void }> = [];
  // A search without a searchable word is not applied (decision R4): no filter, the search field says so.
  if (search && !app.searchIgnored) active.push({ key: "q", label: t("Search"), value: search, remove: () => setSearch("") });
  if (tagFilter.mode !== "all") active.push({ key: "tags", label: t("Tags"), value: tagSummary, remove: () => setTagFilter({ mode: "all", ids: [] }) });
  if (commentFilter !== "all") active.push({ key: "kom", label: t("Comments"), value: commentSummary, remove: () => setCommentFilter("all") });
  if (errorsOnly) active.push({ key: "err", label: t("Show"), value: t("Only with conversion error"), remove: () => setErrorsOnly(false) });
  if (bookmarkedOnly) active.push({ key: "bm", label: t("Show"), value: t("Bookmarks only"), remove: () => setBookmarkedOnly(false) });
  const deletedSummary = deletedModes().find(([m]) => m === deletedMode)?.[1] ?? "—";
  if (deletedMode !== "all") active.push({ key: "del", label: t("Deleted"), value: deletedSummary, remove: () => setDeletedMode("all") });
  const carvedSummary = carvedModes().find(([m]) => m === carvedMode)?.[1] ?? "—";
  if (carvedMode !== "all") active.push({ key: "carved", label: t("Carving"), value: carvedSummary, remove: () => setCarvedMode("all") });
  const deletedSection = [deletedMode !== "all" ? deletedSummary : null, carvedMode !== "all" ? carvedSummary : null].filter(Boolean).join(", ");
  const enrichedSummary = app.enrichedMode !== "all" ? (enrichedModes().find(([m]) => m === app.enrichedMode)?.[1] ?? "") : "";
  if (app.enrichedMode !== "all") active.push({ key: "ai", label: t("AI enrichment"), value: enrichedSummary, remove: () => app.setEnrichedMode("all") });
  const sourcesTitle = meta.fall ? t("Exhibits") : t("Sources");
  if (app.sourceFilter.length) active.push({ key: "sources", label: sourcesTitle, value: app.sourceFilter.join(", "), remove: () => app.setSourceFilter([]) });
  // They act only while pictures or videos are selected.
  if (picturesShown) {
    const media = mediaFilterTexts(app.mediaFilter);
    if (media.origin) active.push({ key: "media:origin", label: t("Origin"), value: media.origin, remove: () => app.setMediaFilter({ ...app.mediaFilter, origin: [] }) });
    if (media.place) active.push({ key: "media:place", label: t("Position"), value: media.place, remove: () => app.setMediaFilter({ ...app.mediaFilter, place: "all" }) });
  }
  // Folder filter (ADR 0069): each folder its own entry, removable on its own.
  const folders = app.folderFilter;
  for (const path of folders.paths)
    active.push({
      key: `folder:${path}`,
      label: folders.mode === "exclude" ? t("Folder (excluded)") : t("Folder"),
      value: folderDescription({ ...folders, paths: [path] }),
      remove: () => app.setFolderFilter({ ...folders, paths: folders.paths.filter((p) => p !== path) })
    });
  const listNames = listFilter.ids.map((id) => lists.find((l) => l.id === id)?.name ?? "?").join(", ");
  if (listFilter.ids.length)
    active.push({ key: "lists", label: t("List matching"), value: (listFilter.mode === "without" ? t("without hits in {lists}", { lists: listNames }) : t("hits in {lists}", { lists: listNames })), remove: () => setListFilter({ mode: "with", ids: [] }) });
  if (alertsOnly) active.push({ key: "alerts", label: t("List matching"), value: t("Only hits of “Highlight” lists"), remove: () => setAlertsOnly(false) });
  const knownSummary = knownModes().find(([m]) => m === knownMode)?.[1] ?? "—";
  if (knownMode !== "all") active.push({ key: "known", label: t("Known files"), value: knownSummary, remove: () => setKnownMode("all") });
  const listActive = listFilter.ids.length > 0 || alertsOnly || knownMode !== "all";
  /** All at once: an entry for a folder (origin, position) removes only itself from the filter as
   *  it is now, so one after the other would bring the earlier ones back; those are cleared together. */
  const removeAll = () => {
    for (const f of active) if (!f.key.startsWith("folder:") && !f.key.startsWith("media:")) f.remove();
    if (folders.paths.length) app.setFolderFilter({ ...folders, paths: [] });
    if (picturesShown) app.setMediaFilter(NO_MEDIA_FILTER);
  };
  const listSummary = listActive ? [listFilter.ids.length ? listNames : "", alertsOnly ? t("hits only") : "", knownMode !== "all" ? knownSummary : ""].filter(Boolean).join(" · ") : "";
  return { active, removeAll, tagSummary, commentSummary, deletedSection, enrichedSummary, sourcesTitle, folders, listActive, listSummary };
}

export function FilterPanel() {
  const app = useApp();
  const { meta, nav, setFilterPanel, tagFilter, commentFilter, lists, readOnly } = app;
  const enrichStatus = useEnrichStatus(api.mode === "server");
  // A folder filter set from outside (file system view) opens its section, so it is visible.
  const [open, setOpen] = useState<Set<string>>(() => new Set(app.folderFilter.paths.length ? ["categories", "folders"] : ["categories"]));
  // Pictures and videos have filters of their own, shown right below the categories. The tree
  // stays as it is: folding it on every click would be disorienting.
  const pictures = isPictures(app.nav);
  const { active, removeAll, tagSummary, commentSummary, deletedSection, enrichedSummary, sourcesTitle, folders, listActive, listSummary } = useActiveFilters();
  const sources = meta.sources ?? [];
  const [sourceQuery, setSourceQuery] = useState("");
  const folderCount = app.folderFilter.paths.length;
  const hadFolders = useRef(folderCount > 0);
  useEffect(() => {
    if (folderCount > 0 && !hadFolders.current) setOpen((o) => (o.has("folders") ? o : new Set([...o, "folders"])));
    hadFolders.current = folderCount > 0;
  }, [folderCount]);
  const [pinned, setPinned] = useState(filterPinned);
  const togglePinned = () => {
    setFilterPinned(!pinned);
    setPinned(!pinned);
  };
  const [width, setWidth] = useState(readWidth);
  const panel = useRef<HTMLElement>(null);
  const commitWidth = (w: number) => {
    const next = clampWidth(w);
    setWidth(next);
    remember(WIDTH_KEY, String(next));
  };
  // Dragging the right edge: while dragging only set the width on the element (no redraw of the
  // category tree per mouse move); on release, apply and remember it.
  const startResize = (e: PointerEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const x0 = e.clientX;
    const w0 = panel.current?.getBoundingClientRect().width ?? width;
    let w = w0;
    const move = (ev: PointerEvent) => {
      w = clampWidth(w0 + ev.clientX - x0);
      if (panel.current) panel.current.style.width = `${w}px`;
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      commitWidth(w);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
  };
  const resizeKey = (e: KeyboardEvent) => {
    const next = e.key === "ArrowLeft" ? width - WIDTH_STEP : e.key === "ArrowRight" ? width + WIDTH_STEP : e.key === "Home" ? WIDTH_MIN : e.key === "End" ? widthMax() : null;
    if (next === null || e.ctrlKey || e.metaKey || e.altKey) return;
    e.preventDefault();
    commitWidth(next);
  };
  const toggle = (id: string) => {
    const next = new Set(open);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    setOpen(next);
  };

  const navSummary = nav.description
    ? (meta.descriptions.find((d) => d.id === nav.description)?.title ?? nav.description)
    : nav.category && nav.app
      ? appLabel(meta, nav.category, nav.app)
      : nav.category
      ? categoryLabel(meta, nav.category)
      : groupLabel(meta, nav.group);


  return (
    <aside ref={panel} className="search-filter-panel" aria-labelledby="search-filter-panel-title" style={{ width }}>
      <div
        className="search-filter-panel__resizer"
        role="separator"
        aria-orientation="vertical"
        aria-label={t("Resize {label}", { label: t("Filters") })}
        aria-valuemin={WIDTH_MIN}
        aria-valuemax={widthMax()}
        aria-valuenow={width}
        tabIndex={0}
        onPointerDown={(e) => startResize(e as unknown as PointerEvent)}
        onKeyDown={(e) => resizeKey(e as unknown as KeyboardEvent)}
      />
      <header className="search-filter-panel-header">
        <div className="search-filter-panel-title">
          <span className="search-filter-panel-icon" aria-hidden="true">
            <Icon name="filter" />
          </span>
          <span id="search-filter-panel-title" role="heading" aria-level={2}>
            {t("Filters")}
          </span>
        </div>
        <div className="search-filter-panel-actions">
          <button type="button" className="search-filter-panel-pin" aria-label={t("Pin filter")} aria-pressed={pinned} title={t("Pin filter")} onClick={togglePinned}>
            <Icon name="pin" size={14} />
          </button>
          <button type="button" className="search-filter-panel-close" aria-label={t("Close filter panel")} title={t("Close filter panel")} onClick={() => setFilterPanel(false)}>
            ✕
          </button>
        </div>
      </header>
      <div className="search-filter-panel-body">
        <Section id="categories" title={t("Categories")} summary={navSummary} open={open.has("categories")} onToggle={() => toggle("categories")}>
          <CategoryTree />
        </Section>
        {pictures ? <PictureFilters /> : null}
        {sources.length > 1 ? (
          <Section id="sources" title={sourcesTitle} summary={app.sourceFilter.length ? app.sourceFilter.join(", ") : t("all")} active={app.sourceFilter.length > 0} count={app.sourceFilter.length} open={open.has("sources")} onToggle={() => toggle("sources")}>
            <div className="annotation-filter annotation-filter--embedded">
              <section className="annotation-filter__section">
                <p className="filter-control-hint">{meta.fall ? t("Case with several exhibits: one case file per exhibit.") : t("Merged case: one image per source.")}</p>
                {/* Many exhibits: find one by number or name instead of scrolling the list. */}
                {sources.length > 8 ? <input type="search" className="source-search" placeholder={t("Number or name …")} aria-label={t("Number or name …")} value={sourceQuery} onInput={(e) => setSourceQuery((e.target as HTMLInputElement).value)} /> : null}
                {sources
                  .filter((s) => !sourceQuery.trim() || app.sourceFilter.includes(s.prefix) || `${s.prefix} ${s.name}`.toLowerCase().includes(sourceQuery.trim().toLowerCase()))
                  .map((s) => (
                  <label key={s.prefix} className="annotation-filter__radio" title={`SHA-256 ${s.caseSha256}`}>
                    <input
                      type="checkbox"
                      checked={app.sourceFilter.includes(s.prefix)}
                      onChange={(e) => app.setSourceFilter(e.currentTarget.checked ? [...app.sourceFilter, s.prefix] : app.sourceFilter.filter((x) => x !== s.prefix))}
                    />
                    <span>
                      {meta.fall ? <strong>{s.prefix} </strong> : null}
                      {s.name}
                      {s.imageKind ? <span className="list-match__muted"> · {imageKindLabel(s.imageKind)}</span> : null}
                    </span>
                  </label>
                ))}
              </section>
            </div>
          </Section>
        ) : null}
        <Section
          id="folders"
          title={t("Folder")}
          summary={folders.paths.length ? folderSummary(folders) : ""}
          active={folders.paths.length > 0}
          count={folders.paths.length}
          open={open.has("folders")}
          onToggle={() => toggle("folders")}
          onReset={folders.paths.length ? () => app.setFolderFilter({ ...folders, paths: [] }) : undefined}
        >
          <FolderFilterControl />
        </Section>
        {/* Tags and comments are one (ADR 0046): one section, as in the table header. */}
        <Section
          id="tags"
          title={t("Tags and comments")}
          summary={[tagFilter.mode !== "all" ? tagSummary : "", commentFilter !== "all" ? commentSummary : ""].filter(Boolean).join(" · ")}
          active={tagFilter.mode !== "all" || commentFilter !== "all"}
          count={(tagFilter.mode !== "all" ? 1 : 0) + (commentFilter !== "all" ? 1 : 0)}
          open={open.has("tags")}
          onToggle={() => toggle("tags")}
        >
          <TagFilterControl />
          <hr className="annotation-filter__divider" />
          <CommentFilterControl />
        </Section>
        <Section id="deleted" title={t("Deleted")} summary={deletedSection} active={deletedSection !== ""} open={open.has("deleted")} onToggle={() => toggle("deleted")}>
          <DeletedFilterControl />
        </Section>
        {enrichStatus?.counts.present || app.enrichedMode !== "all" ? (
          <Section id="enriched" title={t("AI enrichment")} summary={enrichedSummary} active={enrichedSummary !== ""} open={open.has("enriched")} onToggle={() => toggle("enriched")}>
            <EnrichedFilterControl />
          </Section>
        ) : null}
        {readOnly && !lists.length ? null : (
          <Section id="lists" title={t("List matching")} summary={listSummary} active={listActive} open={open.has("lists")} onToggle={() => toggle("lists")}>
            <ListFilterControl />
          </Section>
        )}
        <Section id="active" title={t("Active filters")} summary="" active={active.length > 0} count={active.length} open={open.has("active")} onToggle={() => toggle("active")}>
          {active.length === 0 ? (
            <span className="filter-control-empty">{t("No active filters.")}</span>
          ) : (
            <>
              <button type="button" className="filter-section-reset" onClick={removeAll}>
                {t("Remove all filters")}
              </button>
              <ul className="topbar__active-filters-list topbar__active-filters-list--compact">
                {active.map((f) => (
                  <li key={f.key} className="topbar__active-filters-item">
                    <div className="topbar__active-filters-text" title={`${f.label}: ${f.value}`}>
                      <span className="topbar__active-filters-label">{f.label}</span>
                      <span className="topbar__active-filters-value">{f.value}</span>
                    </div>
                    <button type="button" className="topbar__active-filters-remove" onClick={f.remove} aria-label={t("Remove {label}", { label: f.label })} title={t("Remove")}>
                      ✕
                    </button>
                  </li>
                ))}
              </ul>
            </>
          )}
        </Section>
      </div>
    </aside>
  );
}
