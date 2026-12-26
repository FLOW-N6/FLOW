import { AboutHost } from "./launcher/About";
import { Component, Suspense, lazy, useEffect, useMemo, useState, type ReactNode } from "react";
import { render } from "preact";
import "./styles/fonts.css";
import "./styles/app.css";
import "./styles/density-tokens.css";
import "./styles/palettes.css";
import "./styles/flown6.css";
import "./styles/tools.css";
import "./styles/viewers.css";
import "./styles/a1.css";
import "./styles/precision.css";
import "./styles/graphit.css";
import "./styles/density.css";
import "./styles/sqlite.css";
import "./styles/verify.css";
import "./styles/relations.css";
import "./styles/layout.css";
import "./styles/lists-reports.css";
import "./styles/agent.css";
import "./styles/ai.css";
import "./styles/busy.css";
import "./styles/polish.css";
import "./styles/studio.css";
import "./styles/studio-timeline.css";
import "./styles/studio-files.css";
import "./styles/studio-panels.css";
import "./styles/nice.css";
import { RELOAD_META } from "./components/VerifyChecks";
import { Busy } from "./components/Busy";
import { installDiag, reportOf, send as sendDiag } from "./diag";
import { setAdapter, type CaseMeta, api } from "./adapter";
import { httpAdapter } from "./adapter/http";
import { exportData, loadCaseBytes, sqljsAdapter, type ExportData } from "./adapter/sqljs";
import { AppProvider, initialTheme, useApp } from "./state";
import { isThemeMode, setThemeMode } from "./theme";
import { Shell } from "./components/Shell";
import { RecordsView } from "./views/RecordsView";
import { ChatsView } from "./views/ChatsView";
import { TimelineView } from "./views/TimelineView";
import { ReportsView } from "./views/ReportsView";
import { ListsView } from "./views/ListsView";
import { RelationsView } from "./views/RelationsView";
import { FilesView } from "./views/FilesView";
import { VerifyView } from "./views/VerifyView";
import { AgentView } from "./views/AgentView";
import { isChatSelection, localizeMeta } from "./model";
import { isLang, ready, setLang, t, useLang } from "./i18n";
import { canonicalZone, getZone, setZone } from "./format";
import { pollDelay } from "./poll";
import { HelpLayer } from "./help/HelpLayer";
import { FontNotice } from "./components/FontNotice";
import { setHelpContext } from "./help";
import "./styles/help.css";
import { ViewerStart } from "./launcher/ViewerStart";
import { launcher, LauncherError, type AppName, type IndexBuild, type LauncherBootStatus } from "./launcher/api";
import { Login, ServerStart, setServerUser, setServerViewOnly } from "./launcher/Server";
import { CaseChangedBanner, IndexBuildBanner, IndexBuildScreen } from "./launcher/IndexBuild";
import { enableSharedSettings } from "./launcher/settings";
import { DENSITIES, DESIGNS, applyDesign, applySeedMark, applyStyle, initialDensity, initialDesign, initialSeedMark, initialStyle, isSeedMark, isStyle, type Density, type Design } from "./designs";
import { setGermanFolding } from "./fold";

// The other programs (FLOW, Processing, Imager, Identify) are separate pages: their code loads only
// when one of them is started, so FLOW Explore does not parse it on every page load (and vice versa
// the large parts of the viewer that only those pages never need stay out of their way).
const AnalyseApp = lazy(() => import("./launcher/AnalyseApp").then((m) => ({ default: m.AnalyseApp })));
const FlowApp = lazy(() => import("./launcher/Flow").then((m) => ({ default: m.FlowApp })));
const ProcessingApp = lazy(() => import("./launcher/Processing").then((m) => ({ default: m.ProcessingApp })));
const ImagerApp = lazy(() => import("./launcher/Imager").then((m) => ({ default: m.ImagerApp })));

/** One of the other programs, loaded on demand. */
function Program({ children }: { children: ReactNode }) {
  return <Suspense fallback={<Busy variant="page" />}>{children}</Suspense>;
}

// Set theme and time zone before the first render so nothing flashes.
document.documentElement.dataset.theme = initialTheme();
document.documentElement.dataset.style = initialStyle();
document.documentElement.dataset.seedMark = initialSeedMark();
applyDesign(initialDesign(), initialDensity());
try {
  // Any IANA zone (ADR 0062 addendum); an unknown name keeps UTC.
  const z = localStorage.getItem("flown6-zone");
  if (z) setZone(z);
} catch {
  // without storage: UTC
}

/** Hardening: if a view throws while rendering (unexpected data from a corrupt case file),
 *  the UI stays usable; the view shows the message and can be reloaded. */
class ViewBoundary extends Component<{ children: ReactNode; /** Another selection in the same view: an error of the previous one is dropped, without building the view anew. */ selection: string }, { error: string | null }> {
  state = { error: null as string | null };
  static getDerivedStateFromError(e: unknown) {
    return { error: e instanceof Error ? e.message : String(e) };
  }
  componentDidUpdate(before: { selection: string }) {
    if (this.state.error !== null && before.selection !== this.props.selection) this.setState({ error: null });
  }
  componentDidCatch(e: unknown) {
    console.error(e);
    // Class and location only (ADR 0090); the message stays on screen.
    if (!exportData()) sendDiag(reportOf("boundary", e));
  }
  render() {
    if (this.state.error === null) return this.props.children;
    return (
      <div className="loading-shell" role="alert">
        <p>{t("This view could not be displayed: {error}", { error: this.state.error })}</p>
        <button type="button" onClick={() => this.setState({ error: null })}>
          {t("Try again")}
        </button>
      </div>
    );
  }
}

function SafeContent() {
  const { view, nav } = useApp();
  // New key per view and selection: an error does not stick to the next view.
  return (
    <ViewBoundary key={`${view}|${nav.category ?? ""}|${nav.app ?? ""}|${nav.description ?? ""}`} selection={nav.group}>
      <Content />
    </ViewBoundary>
  );
}

function Content() {
  const { view, nav, meta } = useApp();
  if (view === "timeline") return <TimelineView />;
  if (view === "reports") return <ReportsView />;
  if (view === "lists") return <ListsView />;
  if (view === "relations") return <RelationsView />;
  if (view === "files") return <FilesView />;
  if (view === "verify") return <VerifyView />;
  if (view === "agent") return <AgentView />;
  if (isChatSelection(nav, meta)) return <ChatsView key={`${nav.category}/${nav.app ?? ""}/${nav.description}`} />;
  return <RecordsView />;
}

function App() {
  const lang = useLang();
  const [raw, setMeta] = useState<CaseMeta | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Language change: retranslate category names and rebuild the UI (shell); view,
  // tree selection and filters live in the AppProvider and are preserved.
  // Highlighting of hits folds like the case's full-text index (before anything renders).
  setGermanFolding(!!raw?.ftsFold);
  const meta = useMemo(() => (raw ? localizeMeta(raw) : null), [raw, lang]);
  useEffect(() => {
    api.meta().then(setMeta).catch((e: Error) => setError(e.message));
    // A check in the viewer found something new about the case (e.g. "Verify exhibits").
    const reload = () => void api.meta().then(setMeta).catch(() => {});
    window.addEventListener(RELOAD_META, reload);
    return () => window.removeEventListener(RELOAD_META, reload);
  }, []);
  // The server computes the case file's SHA-256 in the background after opening; until it is known,
  // poll regularly (unchanged: 304 via the ETag).
  useEffect(() => {
    if (!raw?.caseSha256Pending) return;
    // While the hash is pending, `meta` stays the same object: a new one per response would redraw the
    // whole UI every 1.5 s (for minutes with large case files). After an error keep
    // polling, otherwise "computing …" would stay forever.
    let alive = true;
    let timer = 0;
    const tick = () => {
      timer = window.setTimeout(
        () =>
          void api
            .meta()
            .then((m) => {
              if (!alive) return;
              if (m.caseSha256Pending) tick();
              else setMeta(m);
            })
            .catch(() => alive && tick()),
        pollDelay(1500)
      );
    };
    tick();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [raw]);
  useEffect(() => {
    if (meta) document.title = `${meta.name} – FLOW Explore`;
  }, [meta]);
  if (error) return <div className="loading-shell">{t("Could not load case file: {error}", { error })}</div>;
  if (!meta) return <Busy variant="page" label={t("Opening case …")} />;
  return (
    <AppProvider meta={meta}>
      <Shell key={lang}>
        <SafeContent />
      </Shell>
    </AppProvider>
  );
}

/** Fallback for `file://`, where browsers block `fetch("case.db")`: drag or choose the file. */
function Loader({ exp, reason, onLoaded }: { exp: ExportData; reason: string; onLoaded: () => void }) {
  useLang();
  const [over, setOver] = useState(false);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const take = async (file: File | undefined) => {
    if (!file) return;
    setBusy(true);
    try {
      setAdapter(await sqljsAdapter(exp, new Uint8Array(await file.arrayBuffer())));
      onLoaded();
    } catch (e) {
      setErr((e as Error).message);
      setBusy(false);
    }
  };
  return (
    <div
      className={over ? "wb-loader wb-loader--over" : "wb-loader"}
      onDragOver={(e) => {
        e.preventDefault();
        setOver(true);
      }}
      onDragLeave={() => setOver(false)}
      onDrop={(e) => {
        e.preventDefault();
        setOver(false);
        void take(e.dataTransfer?.files[0]);
      }}
    >
      <div className="wb-loader__card">
        <h1>{t("FLOW – HTML export")}</h1>
        <p>{t("The file {file} could not be loaded automatically ({reason}). Browsers such as Chrome and Edge do not allow loading files over file://.", { file: exp.caseFile, reason })}</p>
        <p>
          <strong>{t("Drag {file} from this folder here", { file: exp.caseFile })}</strong> {t("or select it:")}
        </p>
        <input type="file" accept=".db,application/vnd.sqlite3" disabled={busy} onChange={(e) => void take((e.target as HTMLInputElement).files?.[0])} />
        <p className="wb-loader__hint">
          {t("Alternatively, serve the folder through a local web server. Expected SHA-256:")} <code>{exp.caseSha256}</code>
        </p>
        {busy ? <Busy variant="inline" delay={0} /> : null}
        {err ? <p className="wb-error">{err}</p> : null}
      </div>
    </div>
  );
}

/** Language and theme chosen by another program apply here too. */
function applySharedSettings(settings: LauncherBootStatus["settings"] | undefined) {
  if (isLang(settings?.lang)) void setLang(settings.lang);
  const design = (DESIGNS as readonly string[]).includes(settings?.design ?? "") ? (settings!.design as Design) : initialDesign();
  const density = (DENSITIES as readonly string[]).includes(settings?.density ?? "") ? (settings!.density as Density) : initialDensity();
  applyDesign(design, density);
  if (isStyle(settings?.style)) applyStyle(settings.style);
  if (isSeedMark(settings?.seeds)) applySeedMark(settings.seeds);
  if (isThemeMode(settings?.theme)) setThemeMode(settings.theme, false);
  // Display zone chosen in another program (FLOW's case list, FLOW Explore): before the first render.
  if (settings?.zone && canonicalZone(settings.zone)) {
    setZone(settings.zone);
    try {
      localStorage.setItem("flown6-zone", getZone());
    } catch {
      // without storage it applies to this page only
    }
  }
  enableSharedSettings();
}

/** The program determines the entry page; without an open case the viewer shows the case selection. */
function ServerBoot() {
  const [state, setState] = useState<"loading" | "case" | "building" | "login" | AppName>("loading");
  const [build, setBuild] = useState<IndexBuild | null>(null);
  const [srv, setSrv] = useState<LauncherBootStatus["server"]>(null);
  // Light status: the start pages load catalog, recent cases and drives themselves when needed.
  const boot = () =>
    launcher
      .bootStatus()
      .then((s) => {
        setSrv(s.server ?? null);
        setServerUser(s.server?.user ?? null);
        setServerViewOnly(!!s.server?.readOnly);
        applySharedSettings(s.settings);
        setBuild(s.indexBuild ?? null);
        // Case index built in the background without a previous one to show: progress page.
        setState(s.open ? "case" : s.indexBuild && s.indexBuild.state !== "ready" ? "building" : s.app);
      })
      // A case server asks to sign in first (ADR 0079). Otherwise an older server without entry
      // page: load the case directly.
      .catch((e: unknown) => setState(e instanceof LauncherError && e.code === "login" ? "login" : "case"));
  useEffect(() => {
    void boot();
  }, []);
  useEffect(() => {
    // Article per start page; the case view sets its own (per view). The index build page belongs to FLOW Explore.
    const topic: Partial<Record<typeof state, string>> = { viewer: "viewer", building: "viewer", processing: "processing", analyse: "analyse", flow: "flow", imager: "imager" };
    const article = topic[state];
    if (article) setHelpContext(article);
  }, [state]);
  if (state === "loading") return <Busy variant="page" />;
  if (state === "login") return <Login onDone={() => void boot()} />;
  if (state === "server") return srv ? <ServerStart user={srv.user} name={srv.name} /> : <Busy variant="page" />;
  if (state === "building" && build)
    return (
      <IndexBuildScreen
        initial={build}
        onOpen={() => void boot()}
        onBack={() => {
          setBuild(null);
          setState("viewer");
        }}
      />
    );
  if (state === "viewer") return <ViewerStart onOpened={() => void boot()} />;
  if (state === "processing")
    return (
      <Program>
        <ProcessingApp />
      </Program>
    );
  if (state === "analyse")
    return (
      <Program>
        <AnalyseApp />
      </Program>
    );
  if (state === "flow")
    return (
      <Program>
        <FlowApp />
      </Program>
    );
  if (state === "imager")
    return (
      <Program>
        <ImagerApp />
      </Program>
    );
  return (
    <>
      <App />
      <IndexBuildBanner initial={build} />
      <CaseChangedBanner />
    </>
  );
}

function Boot() {
  const exp = exportData();
  const [state, setState] = useState<"loading" | "ready" | { reason: string }>(exp ? "loading" : "ready");
  useEffect(() => {
    if (!exp) return;
    loadCaseBytes(exp.caseFile)
      .then((bytes) => sqljsAdapter(exp, bytes))
      .then((a) => {
        setAdapter(a);
        setState("ready");
      })
      .catch((e: Error) => setState({ reason: e.message }));
  }, []);
  if (state === "loading") return <Busy variant="page" label={t("Loading case file …")} />;
  if (state !== "ready" && exp) return <Loader exp={exp} reason={state.reason} onLoaded={() => setState("ready")} />;
  return exp ? <App /> : <ServerBoot />;
}

if (!exportData()) {
  setAdapter(httpAdapter());
  // Served by FLOW: errors of the interface go to the local diagnostic log (ADR 0090).
  installDiag();
}
// For check scripts (web/scripts/compare.mjs): the same adapter the views use.
(window as unknown as { flown6: unknown }).flown6 = { api };
const root = document.getElementById("root");
// The stored language is loaded before the first render, so nothing flashes in English.
if (root)
  void ready().then(() =>
    render(
      <>
        <Boot />
        <HelpLayer />
        <AboutHost />
        <FontNotice />
      </>,
      root
    )
  );
