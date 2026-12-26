import { openVerify, useVerifyAvailable, useVerifyRequest } from "./VerifyChecks";
import { useEffect, useLayoutEffect, useRef, useState, type FormEvent, type ReactNode } from "react";
import { Icon } from "../icons";
import { categoryLabel, groupLabel } from "../model";
import { scopeLabel, useApp, useUi, type View } from "../state";
import { CaseInfo, FilterPanel, filterPinned } from "./FilterPanel";
import { FolderChip } from "./FolderFilter";
import { DirTreePanel } from "./DirTree";
import { AnnotationLayer, Popover } from "./Annotations";
import { ContextMenu, ShortcutsHelp } from "./ContextMenu";
import { CommandPalette } from "./CommandPalette";
import { shortHash } from "../format";
import { launcher } from "../launcher/api";
import { BASE } from "../base";
import { serverUser, serverViewOnly, signOut } from "../launcher/Server";
import { LinkedRecord } from "./LinkedRecord";
import { SemanticSearch, openSemanticSearch, useEmbedStatus } from "./SemanticSearch";
import { saveSetting } from "../launcher/settings";
import { LOGO, SaveDefaultsItem, SeedMarkItem, StyleItem, ThemeModeItem } from "../launcher/Frame";
import { AboutItem } from "../launcher/About";
import { DENSITIES, DESIGNS, applyDesign, densityLabel, designLabel, initialDensity, initialDesign, type Density, type Design } from "../designs";
import { LANGS, setLang, t, tn, useLang, type Lang } from "../i18n";
import { HelpButton } from "../help/HelpLayer";
import { setHelpContext } from "../help";
import { onVerificationChange, verify, type Overview } from "../verify/api";
import { openAgentSettings, setConversationSearch, useAgentConfig, useConversationSearch } from "../agent/api";
import { AgentSettingsDialog } from "../agent/AgentSettings";
import { warmRelations } from "../views/relationsWarm";
import { AiSettingsDialog } from "../ai/AiSettings";
import { openAiSettings, useAiSettingsOpen } from "../ai/open";
import { EnrichDialogHost } from "../ai/Enriched";
import { openEnrichDialog } from "../ai/api";
import { ContribPrompt } from "./ContribPrompt";
import { QueryTagProgress } from "./QueryTag";
import { ts } from "../i18n/server";
import { ZoneItem } from "./ZonePicker";


/**
 * Verification at the device (ADR 0024): prominent while a source of the case is not verified;
 * afterwards a status ("Verified 11/12" or "not possible").
 */
function VerifyButton() {
  const { view, setView, meta, readOnly } = useApp();
  const [ov, setOv] = useState<Overview | null>(null);
  useEffect(() => {
    if (meta.mode !== "server" || readOnly) return;
    let alive = true;
    const load = () =>
      void verify
        .overview()
        .then((o) => alive && setOv(o))
        .catch(() => alive && setOv(null));
    load();
    const off = onVerificationChange(load);
    return () => {
      alive = false;
      off();
    };
  }, [meta.mode, readOnly]);
  if (!ov || !ov.available) return null;
  const pending = ov.sources.filter((s) => s.status === "none" || s.status === "open");
  const done = ov.sources.filter((s) => s.status === "done");
  const active = view === "verify";
  // Narrow rail: one short word, below it the progress of the spot checks (answered/planned).
  const sessions = ov.sources.flatMap((s) => (s.session ? [s.session] : []));
  const answered = sessions.reduce((n, s) => n + s.summary.answered, 0);
  const checks = sessions.reduce((n, s) => n + s.summary.checks, 0);
  if (pending.length) {
    const open = pending.some((s) => s.status === "open");
    const title = open ? t("Continue verification: spot-check the results against the original device") : t("Spot-check the results against the original device");
    return (
      <button
        type="button"
        className={`rail__verify rail__verify--todo${active ? " rail__verify--active" : ""}`}
        title={`${open ? t("Continue verification") : t("Verify results")}\n${title}`}
        aria-label={open ? t("Continue verification") : t("Verify results")}
        onClick={() => setView("verify")}
      >
        <Icon name="verify" />
        <span>{t("Verify")}</span>
        {open && checks ? <span className="rail__verify-progress">{`${answered}/${checks}`}</span> : null}
      </button>
    );
  }
  const ok = done.reduce((n, s) => n + (s.session?.summary.ok ?? 0), 0);
  const doneAnswered = done.reduce((n, s) => n + (s.session?.summary.answered ?? 0), 0);
  const label = done.length ? t("Verified {ok}/{n}", { ok, n: doneAnswered }) : t("Verification not possible");
  return (
    <button type="button" className={`rail__verify rail__verify--status${active ? " rail__verify--active" : ""}`} title={label} aria-label={label} onClick={() => setView("verify")}>
      <Icon name="verify" />
      <span>{t("Verify")}</span>
      <span className="rail__verify-progress">{done.length ? `${ok}/${doneAnswered}` : "–"}</span>
    </button>
  );
}

function Rail() {
  const { view, setView, meta, readOnly, zone, setDisplayZone, toast, baseQuery } = useApp();
  const lang = useLang();
  const [menu, setMenu] = useState(false);
  const verifyAvailable = useVerifyAvailable();
  const agent = useAgentConfig();
  useEffect(() => setHelpContext(`viewer.${view}`), [view]);
  const [design, setDesign] = useState<Design>(initialDesign);
  const [density, setDensity] = useState<Density>(initialDensity);
  const button = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!menu) return;
    const close = (e: MouseEvent) => {
      if (!menuRef.current?.contains(e.target as Node) && !button.current?.contains(e.target as Node)) setMenu(false);
    };
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      setMenu(false);
      button.current?.focus();
    };
    window.addEventListener("mousedown", close);
    window.addEventListener("keydown", key);
    // A dialog of settings (selects and buttons): the keyboard starts at its first control.
    menuRef.current?.querySelector<HTMLElement>("select, button, input")?.focus();
    return () => {
      window.removeEventListener("mousedown", close);
      window.removeEventListener("keydown", key);
    };
  }, [menu]);
  // The rail is narrow: a name that does not fit gets a short word; the full name stays tooltip and accessible name.
  const brief = (full: string, short: string) => (full.length <= 10 ? full : short);
  const rail: Array<{ view: View; label: string; short: string; icon: string }> = [
    { view: "data", label: t("Data"), short: t("Data"), icon: "data" },
    { view: "timeline", label: t("Timeline"), short: t("Timeline"), icon: "timeline" },
    { view: "files", label: t("File system"), short: brief(t("File system"), t("Files")), icon: "files" },
    { view: "relations", label: t("Relations"), short: brief(t("Relations"), t("Links")), icon: "relations" },
    { view: "lists", label: t("List matching"), short: brief(t("List matching"), t("Lists")), icon: "lists" },
    ...(readOnly ? [] : [{ view: "reports" as View, label: t("Reports"), short: t("Reports"), icon: "reports" }]),
    // Agent search (ADR 0045, 0077): always there; the first opening asks for the language model.
    ...(agent && meta.mode === "server" ? [{ view: "agent" as View, label: t("Agent search"), short: brief(t("Agent search"), t("Agent")), icon: "agent" }] : [])
  ];
  // A label still too wide for the 64 px rail (e.g. "Chronologie", "Временная шкала") gets a
  // smaller font and may wrap to two lines instead of being cut with an ellipsis. Measured, as
  // the width depends on language, font and script; again once the web fonts are in.
  const navRef = useRef<HTMLElement>(null);
  const railLabels = rail.map((r) => r.short).join("\u0000");
  useLayoutEffect(() => {
    const fit = () => {
      for (const el of navRef.current?.querySelectorAll<HTMLElement>(".rail__nav-label") ?? []) {
        el.classList.remove("rail__nav-label--tight");
        if (el.scrollWidth > el.clientWidth + 0.5) el.classList.add("rail__nav-label--tight");
      }
    };
    fit();
    let alive = true;
    void document.fonts?.ready.then(() => alive && fit());
    return () => {
      alive = false;
    };
  }, [railLabels]);
  return (
    <div className="rail-shell" style={{ width: 64 }}>
      <aside className="rail" aria-label={t("Main navigation")}>
        <div className="rail__top">
          <span className="app-logo rail__logo" role="img" aria-label="FLOW" title="FLOW" style={{ ["--app-logo" as string]: LOGO }} />
          <nav ref={navRef} className="rail__nav" aria-label={t("Views")}>
            {rail.map((r) => (
              <button
                key={r.view}
                type="button"
                className={view === r.view ? "rail__nav-item rail__nav-item--active" : "rail__nav-item"}
                aria-label={r.label}
                title={r.label}
                onClick={() => setView(r.view)}
                // Relations: build its facts while the pointer is on the way (G11).
                onMouseEnter={r.view === "relations" && view !== "relations" ? () => warmRelations(baseQuery) : undefined}
                onFocus={r.view === "relations" && view !== "relations" ? () => warmRelations(baseQuery) : undefined}
              >
                <span className="rail__nav-icon" aria-hidden="true">
                  <Icon name={r.icon} />
                </span>
                <span className="rail__nav-label" aria-hidden="true">
                  {r.short}
                </span>
              </button>
            ))}
          </nav>
        </div>
        <div className="rail__footer">
          <VerifyButton />
          {/* Help and settings side by side: one row of small tools under the verification. */}
          <div className="rail__tools">
          <HelpButton className="rail__artifact-button help-button--rail" />
          <button
            ref={button}
            type="button"
            className={menu ? "rail__artifact-button rail__user rail__artifact-button--active" : "rail__artifact-button rail__user"}
            aria-label={t("Settings")}
            aria-haspopup="dialog"
            aria-expanded={menu}
            title={t("Settings")}
            onClick={() => setMenu(!menu)}
          >
            <span className="rail__artifact-glyph">
              <Icon name="settings" />
            </span>
          </button>
          </div>
          {menu ? (
            <div ref={menuRef} className="rail__user-menu" role="dialog" aria-label={t("Settings")} style={{ left: 68, bottom: 12 }}>
              <div className="rail__user-header">
                <strong>{t("Settings")}</strong>
                <span>{meta.name}</span>
                <span title={meta.caseSha256 ?? undefined}>{meta.caseSha256 ? `SHA-256 ${shortHash(meta.caseSha256)}` : t("SHA-256 being computed …")}</span>
              </div>
              <ThemeModeItem />
              <StyleItem />
              <SeedMarkItem />
              <label className="rail__user-item rail__user-item--select">
                <Icon name="theme" />
                <span>{t("Design")}</span>
                <select
                  value={design}
                  aria-label={t("Design")}
                  onChange={(e) => {
                    const d = (e.target as HTMLSelectElement).value as Design;
                    setDesign(d);
                    applyDesign(d, density);
                    saveSetting({ design: d });
                  }}
                >
                  {DESIGNS.map((d) => (
                    <option key={d} value={d}>
                      {designLabel(d)}
                    </option>
                  ))}
                </select>
              </label>
              <label className="rail__user-item rail__user-item--select">
                <Icon name="columns" />
                <span>{t("Density")}</span>
                <select
                  value={density}
                  aria-label={t("Density")}
                  onChange={(e) => {
                    const d = (e.target as HTMLSelectElement).value as Density;
                    setDensity(d);
                    applyDesign(design, d);
                    saveSetting({ density: d });
                  }}
                >
                  {DENSITIES.map((d) => (
                    <option key={d} value={d}>
                      {densityLabel(d)}
                    </option>
                  ))}
                </select>
              </label>
              <label className="rail__user-item rail__user-item--select">
                <Icon name="language" />
                <span>{t("Language")}</span>
                <select value={lang} aria-label={t("Language")} onChange={(e) => setLang((e.target as HTMLSelectElement).value as Lang)}>
                  {LANGS.map((l) => (
                    <option key={l.code} value={l.code}>
                      {l.label}
                    </option>
                  ))}
                </select>
              </label>
              <ZoneItem zone={zone} onZone={setDisplayZone} />
              {agent ? (
                <button
                  type="button"
                 
                  className="rail__user-item"
                  onClick={() => {
                    setMenu(false);
                    openAgentSettings();
                  }}
                >
                  <Icon name="agent" />
                  <span>{t("Agent search …")}</span>
                </button>
              ) : null}
              {meta.mode === "server" ? (
                <button
                  type="button"
                 
                  className="rail__user-item"
                  onClick={() => {
                    setMenu(false);
                    openEnrichDialog(true);
                  }}
                >
                  <Icon name="agent" />
                  <span>{t("AI enrichment …")}</span>
                </button>
              ) : null}
              {verifyAvailable?.package ? (
                <button
                  type="button"
                 
                  className="rail__user-item"
                  title={t("Re-hashes every file of the portable package and compares it with SHA256SUMS.txt.")}
                  onClick={() => {
                    setMenu(false);
                    openVerify("package");
                  }}
                >
                  <Icon name="info" />
                  <span>{t("Verify package …")}</span>
                </button>
              ) : null}
              <ShowProblemsItem />
              <SaveDefaultsItem />
              <AboutItem onOpen={() => setMenu(false)} />
              {meta.mode === "server" ? (
                <button
                  type="button"
                 
                  className="rail__user-item"
                  title={t("Back to case selection: open another case")}
                  onClick={() => {
                    // A case-scoped page (`/c/<handle>/`) leaves its case by leaving the address;
                    // the case stays open for everyone else.
                    if (BASE) window.location.assign("/");
                    else
                      void launcher
                        .close()
                        .then(() => window.location.reload())
                        .catch((e: Error) => toast(e.message));
                  }}
                >
                  <Icon name="case" />
                  <span>{t("Close case")}</span>
                </button>
              ) : null}
              {serverUser() ? (
                <button type="button" className="rail__user-item" title={t("Signed in as {name}.", { name: serverUser()?.name || serverUser()?.login || "" })} onClick={signOut}>
                  <Icon name="info" />
                  <span>{t("Sign out")}</span>
                </button>
              ) : null}
            </div>
          ) : null}
        </div>
      </aside>
    </div>
  );
}

function Topbar() {
  const app = useApp();
  const { filterPanel, setFilterPanel, meta, view, setView, nav } = app;
  // In the agent search the field searches the conversations, not the data.
  const convSearch = useConversationSearch();
  const search = view === "agent" ? convSearch : app.search;
  const setSearch = view === "agent" ? setConversationSearch : app.setSearch;
  const [draft, setDraft] = useState(search);
  const embeddings = useEmbedStatus();
  const [caseInfo, setCaseInfo] = useState<DOMRect | null>(null);
  const caseButton = useRef<HTMLButtonElement>(null);
  // "Verify package …" in the settings menu: the check shows in the case details.
  useVerifyRequest(() => {
    const r = caseButton.current?.getBoundingClientRect();
    if (r && !caseInfo) setCaseInfo(r);
  });
  // Before the next input, not some time after painting: what is typed right after a search must not
  // be replaced by the term just searched.
  useLayoutEffect(() => setDraft(search), [search]);
  const scope =
    view === "timeline" ? t("Timeline") : view === "reports" ? t("Reports") : view === "lists" ? t("List matching") : view === "relations" ? t("Relations") : view === "files" ? t("File system") : view === "verify" ? t("Verify results") : view === "agent" ? t("Agent search") : nav.category ? categoryLabel(meta, nav.category) : groupLabel(meta, nav.group);
  const submit = (e: FormEvent) => {
    e.preventDefault();
    // What stands in the field: Enter right after typing can come before `draft` is rendered.
    const term = ((e.currentTarget as HTMLFormElement).querySelector<HTMLInputElement>(".topbar__search")?.value ?? draft).trim();
    setSearch(term);
    // Reports are built from tags, not from the search: the hits are shown in the data view.
    if (view === "reports" && term) setView("data");
  };
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      const el = e.target as HTMLElement | null;
      if (el && (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.tagName === "SELECT" || el.isContentEditable)) return;
      if (e.key === "/" && !e.ctrlKey && !e.metaKey && !e.altKey) {
        e.preventDefault();
        document.querySelector<HTMLInputElement>(".topbar__search")?.focus();
      }
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, []);
  return (
    <header className="topbar">
      {/* Structure heading of the page for screen readers: the current view. */}
      <h1 className="sr-only">{scope}</h1>
      <div className="topbar__group topbar__group--search">
        <div className="topbar__search-stack">
          <form className="topbar__search-row" role="search" onSubmit={submit}>
            <input
              className="topbar__search"
              placeholder={view === "agent" ? t("Search conversations …") : view === "reports" ? t("Search the whole case (full text) …") : t("Search “{scope}” (full text) …", { scope })}
              aria-label={t("Search term")}
              title={t("Full-text search (FTS5) — key “/”")}
              value={draft}
              onChange={(e) => setDraft((e.target as HTMLInputElement).value)}
              onKeyDown={(e) => {
                if (e.key === "Escape") {
                  setDraft("");
                  setSearch("");
                }
              }}
            />
            <button type="submit" className="topbar__search-submit" aria-label={t("Run search")} title={t("Run search (Enter)")}>
              <Icon name="search" />
            </button>
            {embeddings?.configured && view !== "agent" ? (
              <button type="button" className="topbar__semantic" title={t("Search by meaning: finds records that say something similar, also in other words or languages, and images that show it.")} onClick={() => openSemanticSearch({ q: draft })}>
                {t("By meaning")}
              </button>
            ) : embeddings && view !== "agent" ? (
              // No embedding service (G14): visible but off; the panel says why and links to the AI settings.
              <button type="button" className="topbar__semantic topbar__semantic--off" aria-disabled="true" title={t("Search by meaning needs an embedding service: set one up in the AI settings.")} onClick={() => openSemanticSearch({ q: draft })}>
                {t("By meaning")}
              </button>
            ) : null}
          </form>
          {view !== "agent" && app.searchIgnored ? (
            <p className="topbar__search-note" role="status">
              {t("Nothing searchable in “{q}”: the full text indexes letters and digits; use the Content column filter for symbols.", { q: app.search })}
            </p>
          ) : null}
        </div>
        <div className="topbar__tools">
          {!filterPanel && view !== "files" && view !== "reports" ? (
            <button type="button" className="topbar__active-filters-button" aria-label={t("Filters")} title={t("Filters")} aria-expanded={false} onClick={() => setFilterPanel(true)}>
              <Icon name="filter" />
            </button>
          ) : null}
        </div>
        <div className="topbar__active-filters">
          <FolderChip />
        </div>
      </div>
      <button
        ref={caseButton}
        type="button"
        className="topbar__group topbar__group--context topbar__case"
        aria-haspopup="dialog"
        aria-expanded={caseInfo !== null}
        title={`${meta.path}\n${t("Click for case details")}`}
        onClick={(e) => setCaseInfo(caseInfo ? null : e.currentTarget.getBoundingClientRect())}
      >
        <span className="topbar__case-state" data-state={meta.caseHealth?.degraded || meta.caseHealth?.salvaged || meta.caseSha256Verified === false ? "limited" : "ok"} aria-hidden="true" />
        <strong className="topbar__case-name">{meta.name}</strong>
        <span className="topbar__case-scope">{meta.fall && meta.sources?.length ? tn(meta.sources.length, "{n} exhibit", "{n} exhibits") : scopeLabel(meta)}</span>
        {/* Case shared for viewing only (ADR 0079): marked at the case, not over the search field. */}
        {serverViewOnly() ? (
          <span className="wb-viewonly" role="status" title={t("This case is shared with you for viewing only. Tags, comments and reports cannot be changed.")}>
            {t("View only")}
          </span>
        ) : null}
        <span className="topbar__case-caret" aria-hidden="true">
          ▾
        </span>
      </button>
      {caseInfo ? (
        <Popover anchor={caseInfo} className="workspace-toolbar__popover toolbar-panel topbar__case-info" width={380} label={t("Case details")} role="dialog" trigger={caseButton} onClose={() => setCaseInfo(null)}>
          <CaseInfo />
        </Popover>
      ) : null}
    </header>
  );
}

/** Display of processing errors (ADR 0065): off by default, remembered per browser. */
const PROBLEMS_KEY = "flown6.showProblems";
function readShowProblems(): boolean {
  try {
    return localStorage.getItem(PROBLEMS_KEY) === "1";
  } catch {
    return false;
  }
}
function useShowProblems(): [boolean, (v: boolean) => void] {
  const [v, setV] = useState(readShowProblems);
  useEffect(() => {
    const on = () => setV(readShowProblems());
    window.addEventListener("flown6-problems", on);
    return () => window.removeEventListener("flown6-problems", on);
  }, []);
  const set = (nv: boolean) => {
    try {
      localStorage.setItem(PROBLEMS_KEY, nv ? "1" : "0");
    } catch {
      // without storage it applies only to this session
    }
    setV(nv);
    window.dispatchEvent(new Event("flown6-problems"));
  };
  return [v, set];
}

function ShowProblemsItem() {
  const [show, setShow] = useShowProblems();
  return (
    <button type="button" aria-pressed={show} className="rail__user-item" onClick={() => setShow(!show)}>
      <Icon name="timeline" />
      <span>{show ? t("Hide processing errors") : t("Show processing errors")}</span>
    </button>
  );
}

/** Notice on the state of the case file: like `CaseHealth::message` in the server, but translated sentence by sentence. */
function healthMessage(h: { degraded: boolean; salvaged: boolean; problems: string[]; notes: string[]; message: string | null }): string {
  if (!Array.isArray(h.problems) || !Array.isArray(h.notes)) return ts(h.message ?? "");
  const head = h.salvaged ? ts("Case-File beschädigt: geöffnet ist eine gerettete Kopie (nur lesend, unvollständig).") : h.degraded ? ts("Case-File nur eingeschränkt lesbar.") : null;
  return [head, ...h.problems.slice(0, 6).map((p) => ts(p)), ...h.notes.slice(0, 6).map((n) => ts(n))].filter(Boolean).join(" ");
}

function Banner() {
  const { meta } = useApp();
  const [showProblems] = useShowProblems();
  const notices: string[] = [];
  const pr = meta.problems;
  // The image was not read completely (unreadable ranges, incomplete segment series, partitions or
  // file systems left out): always shown – records may be missing without any other sign.
  if (pr && typeof pr.imageWarnings === "number" && pr.imageWarnings > 0) {
    const samples = Array.isArray(pr.imageWarningSamples) ? pr.imageWarningSamples.slice(0, 3).map((x) => ts(String(x).slice(0, 200))) : [];
    notices.push(tn(pr.imageWarnings, "The image was not read completely: 1 notice while reading (errors.jsonl).", "The image was not read completely: {n} notices while reading (errors.jsonl).") + (samples.length ? ` ${samples.join(" · ")}` : ""));
  }
  if (showProblems && pr && typeof pr.total === "number" && pr.total > 0) {
    const top = Array.isArray(pr.import_error_samples) ? pr.import_error_samples.slice(0, 3) : [];
    const detail = top.map((g) => `${g.count}× ${g.stage}/${g.kind}${g.source ? ` (${g.source})` : ""}: ${ts(String(g.example ?? "")).slice(0, 120)}`).join(" · ");
    notices.push(t("Processing: {n} errors and notices, {k} of them with data loss (errors.jsonl).", { n: pr.total, k: pr.import_skipped_count ?? 0 }) + (detail ? ` ${detail}` : ""));
  }
  if (meta.mode === "export") notices.push(t("HTML export: read-only. Tags and comments come from the sidecar at the time of export."));
  if (meta.notes?.warning) notices.push(ts(meta.notes.warning));
  // Damaged case file: restricted mode, text from the server.
  if (typeof meta.caseHealth?.message === "string" && meta.caseHealth.message) notices.push(healthMessage(meta.caseHealth));
  // Quick preview (ADR 0061): directly from the running system, not acquired.
  if (meta.meta.image_kind?.startsWith("vorschau+")) notices.push(t("Preview: read directly from the running system, not acquired and not reproducible. Acquire first for analysis."));
  if (meta.hashset.count > 0) notices.push(t("Hash set active: {n} hashes – matches are shown only as hash and path.", { n: meta.hashset.count }));
  if (!notices.length) return null;
  return (
    <div className="wb-banner" role="status">
      {notices.map((n) => (
        <span key={n}>{n}</span>
      ))}
    </div>
  );
}

/** Messages; a separate component so that a message redraws only it and not the whole shell. */
function Toasts() {
  const { toasts } = useUi();
  return (
    <div className="ui-toasts" aria-live="polite">
      <QueryTagProgress />
      {toasts.map((x) => (
        <div key={x.id} className="ui-toast ui-toast--info" role="status">
          <span className="ui-toast__text">{x.msg}</span>
          {x.action ? (
            <button type="button" className="ui-toast__action" onClick={x.action.run}>
              {x.action.label}
            </button>
          ) : null}
        </div>
      ))}
    </div>
  );
}

export function Shell({ children }: { children: ReactNode }) {
  const { filterPanel, view, setFilterPanel } = useApp();
  const aiSettingsOpen = useAiSettingsOpen();

  // Timeline and reports open without the filter panel; "Filter" in the header shows it.
  const lastView = useRef(view);
  useEffect(() => {
    if (lastView.current !== view) {
      // Pinned (pin in the filter panel): it stays when switching.
      if (view === "data" || !filterPinned()) setFilterPanel(view === "data", true);
      lastView.current = view;
    }
  }, [view, setFilterPanel]);
  // Reports use neither search nor filters: a pinned filter panel stays hidden there.
  const showFilter = filterPanel && view !== "reports";
  return (
    <div className={showFilter || view === "files" ? "reader-shell reader-shell--with-filter" : "reader-shell"}>
      {/* The address holds the state of the page (`urlState.ts`): following the link would reset
          view, selection and search, so only the focus moves. */}
      <a
        className="skip-link"
        href="#workspace-main"
        onClick={(e) => {
          e.preventDefault();
          document.getElementById("workspace-main")?.focus();
        }}
      >
        {t("Skip to content")}
      </a>
      <Rail />
      {view === "files" ? <DirTreePanel /> : showFilter ? <FilterPanel /> : null}
      <main className="workspace" id="workspace-main" tabIndex={-1} aria-label={t("Workspace")}>
        <Topbar />
        <Banner />
        <div className="workspace__content">{children}</div>
      </main>
      <AnnotationLayer />
      <SemanticSearch />
      <LinkedRecord />
      <ContextMenu />
      <ShortcutsHelp />
      <CommandPalette />
      <AgentSettingsDialog />
      {aiSettingsOpen ? <AiSettingsDialog onClose={() => openAiSettings(false)} /> : null}
      <EnrichDialogHost />
      <ContribPrompt />
      <Toasts />
    </div>
  );
}
