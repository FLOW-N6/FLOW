import { useEffect, useMemo, useRef, useState } from "react";
import type { ComponentChildren } from "preact";
import { formatCount, formatWhen } from "../format";
import { useDisplayZone } from "../components/ZonePicker";
import { t, tn, useLang } from "../i18n";
import { AnalyseView, readAnalysePreset } from "./Analyse";
import { FilePicker } from "./FilePicker";
import { Busy } from "../components/Busy";
import { LOGO, ParallelRunsItem, SettingsMenu, useA1Skin } from "./Frame";
import { FallJobStatus } from "./IndexBuild";
import { PortableDialog } from "./Portable";
import { ProcessingPane } from "./Processing";
import { ImagerPane } from "./Imager";
import { phaseLine } from "./phase";
import { saveSetting } from "./settings";
import { CaseNodeDialog, Dashboard, NetworkDialog, NodePicker, netOverview, useTargetLauncher } from "./Network";
import { AreaContext } from "./area";
import { openViewerConfirmed } from "./openViewer";
import { usePoll } from "./usePoll";
import { AiSettingsDialog } from "../ai/AiSettings";
import { FfmpegDialog, FfmpegPrompt } from "./Ffmpeg";
import { launcher, makeLauncher, net, LauncherContext, useLauncher, type CaseEntry, type FallJob, type FlowView, type LauncherStatus, type NetConfig, type NodeRole, type Overview, type ProgramsInfo, type RunInfo } from "./api";
import { ts } from "../i18n/server";
import { HelpButton } from "../help/HelpLayer";
import { setHelpContext } from "../help";
import { useDialog } from "./useDialog";

// FLOW (ADR 0014, 0020): three areas over the full window height – New case (FLOW Process),
// Open case (FLOW Explore), Find new artifacts (FLOW Identify). A click expands an area, the
// others become narrow strips. FLOW Process, FLOW Acquire and FLOW Identify run here; only FLOW Explore starts
// its own window for each case. Case files and sidecars are only read.

type Area = "image" | "new" | "open" | "agent";

/** Help article of each area (F1 and "?" open the one in front). */
const AREA_HELP: Record<Area, string> = { image: "imager", new: "processing", open: "flow", agent: "analyse" };

/** Role of a node an area can run on (ADR 0034); "Open case" always runs here. */
const AREA_ROLE: Record<Area, NodeRole | null> = { image: "imager", new: "processor", open: null, agent: "agent" };

/** Area on the selected machine: the same requests, forwarded via the orchestrator. */
function TargetPane({ node, children }: { node: string | null; children: ComponentChildren }) {
  const l = useTargetLauncher(node);
  return <LauncherContext.Provider value={l}>{children}</LauncherContext.Provider>;
}

/** Status of the machine the area runs on (for FLOW Identify on a node). */
function WithStatus({ children }: { children: (st: LauncherStatus) => ComponentChildren }) {
  const l = useLauncher();
  const [st, setSt] = useState<LauncherStatus | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    l.status()
      .then(setSt)
      .catch((e: Error) => setErr(e.message));
  }, [l]);
  if (st) return <>{children(st)}</>;
  return err ? <p className="wb-error">{err}</p> : <Busy variant="block" />;
}

function baseName(p: string | null | undefined): string {
  if (!p) return "–";
  const parts = p.split(/[\\/]+/).filter(Boolean);
  return parts[parts.length - 1] ?? p;
}

/** Case name from the path: `…/<case>/case.db` → `<case>`. */
function caseLabel(p: string | null | undefined): string {
  if (!p) return "–";
  const parts = p.split(/[\\/]+/).filter(Boolean);
  const file = parts[parts.length - 1] ?? p;
  return file === "case.db" && parts.length > 1 ? parts[parts.length - 2] : file;
}

/** "today 14:05 UTC", "yesterday", otherwise the date in the UI language; in the display zone. */
const when = (ms: number) => formatWhen(ms);

function stateLabel(s: string): string {
  const m: Record<string, string> = { running: t("running"), done: t("completed"), failed: t("failed"), cancelled: t("cancelled"), interrupted: t("interrupted") };
  return m[s] ?? s;
}

function caseStateLabel(c: CaseEntry): string {
  switch (c.state) {
    case "ok":
      return "";
    case "missing":
      return t("missing");
    case "unavailable":
      return t("Drive {x}: not available", { x: c.drive ?? "?" });
    case "invalid":
      return t("not readable");
    case "too_new":
      return t("newer schema version");
  }
}

function percent(r: RunInfo): string {
  // Carving (ADR 0028): percent of the area currently being searched, with the phase name to tell them apart.
  if (r.phase === "carve") return [t("Carving"), r.progress.percent !== null && r.progress.percent !== undefined ? `${r.progress.percent.toFixed(0)} %` : null].filter(Boolean).join(" ");
  return r.progress.percent !== null && r.progress.percent !== undefined && (r.phase === "extract" || r.program === "image") ? `${r.progress.percent.toFixed(0)} %` : t("running");
}

const ICONS: Record<Area, ComponentChildren> = {
  image: (
    <>
      <rect x="3" y="5" width="18" height="14" rx="2" />
      <path d="M3 14h18" />
      <circle cx="17" cy="16.5" r="0.9" />
      <path d="M7 9.5h6" />
    </>
  ),
  new: (
    <>
      <ellipse cx="12" cy="6" rx="7" ry="3" />
      <path d="M5 6v6c0 1.7 3.1 3 7 3s7-1.3 7-3V6" />
      <path d="M5 12v6c0 1.7 3.1 3 7 3 1 0 2-.1 2.8-.3" />
      <path d="M19 16v6M16 19h6" />
    </>
  ),
  open: (
    <>
      <path d="M3 7.5A1.5 1.5 0 0 1 4.5 6H9l2 2h8.5A1.5 1.5 0 0 1 21 9.5v8a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z" />
      <path d="M9.5 13.5h5M12.5 11l2.5 2.5-2.5 2.5" />
    </>
  ),
  agent: (
    <>
      <circle cx="10.5" cy="10.5" r="6" />
      <path d="m15 15 6 6" />
      <path d="M10.5 7.5v6M7.5 10.5h6" />
    </>
  )
};

function AreaIcon({ area }: { area: Area }) {
  return (
    <svg width="26" height="26" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
      {ICONS[area]}
    </svg>
  );
}

/** Exhibits shown directly in a row of the case list; a case with more shows one fewer plus “… +n”. */
const EXHIBITS_INLINE = 4;

type Detail = { key: string; a: string; b: string; title?: string; disabled?: boolean; onClick: () => void };

/** Cases in the FLOW Explore list: search and "Open"; another case via the file picker. */
function CasesPane({
  cases,
  busy,
  onOpen,
  onPortable,
  onPick,
  onSettings,
  onContentIndex,
  onCaseNode,
  selfNode,
  onRemove,
  jobs,
  onJobDone
}: {
  cases: CaseEntry[] | null;
  busy: boolean;
  /** Index updates started here, by case folder (newer than the case list's `indexJob`). */
  jobs: Record<string, FallJob>;
  /** An index update ended (reload the case list). */
  onJobDone: (j: FallJob) => void;
  onOpen: (c: CaseEntry) => void;
  onPortable: (c: CaseEntry) => void;
  onPick: () => void;
  /** Case settings: add or remove exhibits. */
  onSettings: (c: CaseEntry) => void;
  /** Switch the content index of a case on or off (ADR 0067). */
  onContentIndex: (c: CaseEntry, on: boolean) => void;
  /** Network mode on: set the case node of a case (ADR 0034). */
  onCaseNode?: (c: CaseEntry) => void;
  /** Node ID of this computer (network mode); a case kept by another case node is changed only there. */
  selfNode?: string | null;
  /** Take a case out of the list (the case itself stays as it is). */
  onRemove: (c: CaseEntry) => void;
}) {
  const [q, setQ] = useState("");
  const shown = useMemo(() => {
    const s = q.trim().toLowerCase();
    if (!cases || !s) return cases;
    return cases.filter((c) => [c.name, c.path, c.image ?? c.facts?.image ?? ""].some((v) => v.toLowerCase().includes(s)));
  }, [cases, q]);
  const open = (shown ?? []).filter((c) => c.state === "ok");
  const off = (shown ?? []).filter((c) => c.state !== "ok");
  const row = (c: CaseEntry) => {
      const ok = c.state === "ok";
      const n = c.facts?.artifacts;
      const local = jobs[c.path];
      const listed = c.fall?.indexJob ?? null;
      const job = local && (!listed || local.id >= listed.id) ? local : listed;
      // Maintained by the case node of another computer (ADR 0034): exhibits, index and settings change only there.
      const foreign = !!c.fall?.caseNode && c.fall.caseNode.id !== selfNode;
      const foreignTitle = foreign && c.fall?.caseNode ? t("Maintained by the case node {name}: only that computer changes exhibits, index and settings.", { name: c.fall.caseNode.name }) : undefined;
      return (
        <li key={c.path} className={ok ? "hx3-case" : "hx3-case hx3-case--off"}>
          <div className="hx3-case__main" title={c.path}>
            <strong>
              {c.name}
              {c.fall ? <span className="wb-badge">{tn(c.fall.exhibits.length, "1 exhibit", "{n} exhibits", { n: c.fall.exhibits.length })}</span> : null}
              {c.fall?.reference ? <span className="list-match__muted"> · {c.fall.reference}</span> : null}
              {c.fall?.caseNode ? <span className="wb-badge" title={t("Case node: maintains the case index and notes")}>{t("Case node {name}", { name: c.fall.caseNode.name })}</span> : null}
              {c.fall?.pending?.length ? <span className="wb-badge hx3-badge--warn" title={c.fall.pending.map((p) => `${p.id} ${p.name}${p.error ? `: ${ts(p.error)}` : ""}`).join("\n")}>{t("{n} pending", { n: c.fall.pending.length })}</span> : null}
              {c.fall?.contentIndex?.state === "building" ? <span className="wb-badge" title={c.fall.contentIndex.progress ? ts(c.fall.contentIndex.progress) : undefined}>{t("Building content index …")}</span> : null}
              {c.fall?.contentIndex?.state === "missing" ? <span className="wb-badge hx3-badge--warn" title={t("The content index is switched on but not complete; it is completed with the next index update or by switching it on again.")}>{t("Content index incomplete")}</span> : null}
              {c.fall?.contentIndex?.state === "error" ? <span className="wb-badge hx3-badge--warn" title={ts(c.fall.contentIndex.error ?? "")}>{t("Content index failed")}</span> : null}
              {ok ? null : (
                <span className="wb-badge hx3-badge--warn" title={c.facts?.error ? ts(c.facts.error) : undefined}>
                  {caseStateLabel(c)}
                </span>
              )}
            </strong>
            <span>{c.path}</span>
            {c.fall && c.fall.exhibits.length ? (
              <ul className="hx3-exhibits" aria-label={t("Exhibits")}>
                {/* Many exhibits: only the first few; the full list is in the case settings. */}
                {(c.fall.exhibits.length > EXHIBITS_INLINE ? c.fall.exhibits.slice(0, EXHIBITS_INLINE - 1) : c.fall.exhibits).map((e) => (
                  <li key={e.id} title={[e.case, e.image].filter(Boolean).join("\n")}>
                    <strong>{e.id}</strong> {e.name}
                    {e.artifacts != null ? ` · ${formatCount(e.artifacts)}` : ""}
                    {e.exists ? null : <span className="wb-badge hx3-badge--warn">{t("missing")}</span>}
                  </li>
                ))}
                {c.fall.exhibits.length > EXHIBITS_INLINE ? (
                  <li>
                    <button type="button" className="hx3-exhibits__more" disabled={busy || !ok} onClick={() => onSettings(c)} aria-label={t("{n} more exhibits – case settings …", { n: formatCount(c.fall.exhibits.length - (EXHIBITS_INLINE - 1)) })} title={t("Case settings …")}>
                      … +{formatCount(c.fall.exhibits.length - (EXHIBITS_INLINE - 1))}
                    </button>
                    {c.fall.exhibits.slice(EXHIBITS_INLINE - 1).some((e) => !e.exists) ? <span className="wb-badge hx3-badge--warn">{t("missing")}</span> : null}
                  </li>
                ) : null}
              </ul>
            ) : null}
            {job ? <FallJobStatus key={job.id} job={job} onDone={onJobDone} /> : null}
          </div>
          <span className="hx3-case__meta">{n != null ? t("{n} artifacts", { n: formatCount(n) }) : "–"}</span>
          <span className="hx3-case__meta hx3-case__when">{when(c.openedMs)}</span>
          {c.fall && onCaseNode ? (
            <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" disabled={busy || !ok} onClick={() => onCaseNode(c)} title={t("Choose the computer that maintains this case's index and notes")}>
              {t("Case node …")}
            </button>
          ) : null}
          {c.fall ? (
            <button
              type="button"
              className="hx3-btn hx3-btn--sm hx3-btn--quiet"
              aria-pressed={!!c.fall.contentIndex?.on}
              disabled={busy || !ok || foreign || c.fall.contentIndex?.state === "building"}
              onClick={() => onContentIndex(c, !c.fall?.contentIndex?.on)}
              title={foreignTitle ?? t("Content index: makes the content filter fast on large cases; needs about as much disk space as the record data again")}
            >
              {c.fall.contentIndex?.on ? t("Content index: on") : t("Content index: off")}
            </button>
          ) : null}
          {c.fall ? (
            <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" disabled={busy || !ok || foreign} title={foreignTitle} onClick={() => onSettings(c)}>
              {t("Case settings …")}
            </button>
          ) : null}
          {ok ? null : (
            <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" disabled={busy} onClick={() => onRemove(c)} title={t("Only the entry in this list is removed; the case itself is not changed.")} aria-label={t("Remove {name} from the list", { name: c.name })}>
              {t("Remove from list")}
            </button>
          )}
          <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" disabled={busy || !ok} onClick={() => onPortable(c)} title={t("Copy the case with all media and FLOW Explore into a folder to hand over")} aria-label={t("Create a portable case from {name}", { name: c.name })}>
            {t("Hand over …")}
          </button>
          <button type="button" className="hx3-btn hx3-btn--sm" disabled={busy || !ok} onClick={() => onOpen(c)} aria-label={t("Open {name} in FLOW Explore", { name: c.name })}>
            {t("Open")}
          </button>
        </li>
      );
  };
  return (
    <div className="hx3-cases">
      <input className="hx3-search" type="search" aria-label={t("Search cases")} placeholder={t("Search cases …")} value={q} onInput={(e) => setQ((e.target as HTMLInputElement).value)} onKeyDown={(e) => e.key === "Escape" && setQ("")} />
      {shown === null ? (
        <Busy variant="block" label={t("Loading cases")} />
      ) : shown.length ? (
        <>
          {open.length ? <ul className="hx3-caselist">{open.map(row)}</ul> : null}
          {/* Cases that cannot be opened right now (missing, drive not available, …) stay out of the way; a search opens the group. */}
          {off.length ? (
            <details className="hx3-offcases" open={!!q.trim() || !open.length || undefined}>
              <summary>
                {t("Not available")} <span className="wb-badge">{formatCount(off.length)}</span>
              </summary>
              <ul className="hx3-caselist">{off.map(row)}</ul>
            </details>
          ) : null}
        </>
      ) : (
        <p className="reports-hint">{q ? t("No case matches the search.") : t("No cases in the list yet. Cases opened in FLOW Explore appear here; open an existing case with “Choose another case …”.")}</p>
      )}
      <button type="button" className="hx3-btn hx3-btn--ghost" disabled={busy} onClick={onPick}>
        {t("Choose another case …")}
      </button>
    </div>
  );
}

/** Case settings: the exhibits of a case – add an existing case file, remove one (ADR 0033). */
function CaseSettingsDialog({ c, busy, onClose, onAddExhibit, onRemoveExhibit, onFtsFold }: { c: CaseEntry; busy: boolean; onClose: () => void; onAddExhibit: (c: CaseEntry) => void; onRemoveExhibit: (c: CaseEntry, id: string, name: string) => void; onFtsFold: (c: CaseEntry, on: boolean) => void }) {
  const [q, setQ] = useState("");
  const exhibits = c.fall?.exhibits ?? [];
  const shown = useMemo(() => {
    const s = q.trim().toLowerCase();
    return s ? exhibits.filter((e) => [e.id, e.name, e.case ?? "", e.image ?? ""].some((v) => v.toLowerCase().includes(s))) : exhibits;
  }, [exhibits, q]);
  const heading = t("Case settings: {name}", { name: c.name });
  const dialog = useRef<HTMLDivElement>(null);
  useDialog(dialog, onClose);
  return (
    <div className="wb-picker" role="presentation" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div ref={dialog} className="wb-picker__dialog hx3-portable hx3-settings" role="dialog" aria-modal="true" aria-label={heading}>
        <header className="wb-picker__head">
          <h3>{heading}</h3>
          <button type="button" className="wb-source__close" aria-label={t("Close")} onClick={onClose}>
            ×
          </button>
        </header>
        <div className="hx3-portable__body">
          <div className="hx3-settings__head">
            <h4>
              {t("Exhibits")} <span className="wb-badge">{formatCount(exhibits.length)}</span>
            </h4>
            <button type="button" className="hx3-btn hx3-btn--sm" disabled={busy} onClick={() => onAddExhibit(c)} title={t("Add an existing case file as another exhibit; for new images use “New case” › “Add to case”")}>
              {t("Add exhibit …")}
            </button>
          </div>
          {exhibits.length > 8 ? <input className="hx3-search" type="search" aria-label={t("Filter …")} placeholder={t("Filter …")} value={q} onInput={(e) => setQ((e.target as HTMLInputElement).value)} /> : null}
          <ul className="hx3-settings__list" aria-label={t("Exhibits")}>
            {shown.map((e) => (
              <li key={e.id}>
                <div className="hx3-settings__main" title={[e.case, e.image].filter(Boolean).join("\n")}>
                  <span>
                    <strong>{e.id}</strong> {e.name}
                    {e.exists ? null : <span className="wb-badge hx3-badge--warn">{t("missing")}</span>}
                  </span>
                  <span className="hx3-settings__path">{e.case}</span>
                </div>
                <span className="hx3-case__meta">{e.artifacts != null ? formatCount(e.artifacts) : "–"}</span>
                <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" disabled={busy} onClick={() => onRemoveExhibit(c, e.id, e.name)} aria-label={t("Remove exhibit {id} from the case", { id: e.id })} title={t("Remove from the case (the case file is kept)")}>
                  {t("Remove")}
                </button>
              </li>
            ))}
          </ul>
          <div className="hx3-settings__head">
            <h4>{t("Full-text search")}</h4>
          </div>
          <label className="reports-check" title={t("The full-text search then finds Grüße, Grüsse and Gruesse with any of the three spellings (ß and ss, ä and ae, ö and oe, ü and ue). The index becomes slightly larger; other SQLite programs cannot read the full-text table of such a case file. In a case with several exhibits the setting applies to the whole case.")}>
            <input type="checkbox" checked={!!c.fall?.ftsFold} disabled={busy} onChange={(e) => onFtsFold(c, e.currentTarget.checked)} />
            {t("Full-text search: German spelling variants (ß/ss, ä/ae …)")}
          </label>
          <p className="tl-note">{t("A change rebuilds the case index in the background; until then the case searches as before.")}</p>
        </div>
      </div>
    </div>
  );
}

/** Next free exhibit identifier `A1`, `A2`, … (the server checks it again). */
function nextExhibitId(c: CaseEntry): string {
  const used = new Set((c.fall?.exhibits ?? []).map((e) => e.id.toLowerCase()));
  for (let n = 1; ; n++) if (!used.has(`a${n}`)) return `A${n}`;
}

/** Name proposed for an exhibit added from a case file: its folder (`…/<name>/case.db`) or file name. */
function exhibitNameOf(caseFile: string): string {
  const parts = caseFile.split(/[\\/]+/).filter(Boolean);
  const file = parts[parts.length - 1] ?? caseFile;
  return file.toLowerCase() === "case.db" && parts.length > 1 ? parts[parts.length - 2]! : file.replace(/\.db$/i, "");
}

/** Identifier and name of an exhibit before it is added: the identifier is permanent (a folder of the case). */
function AddExhibitDialog({ c, caseFile, busy, onClose, onAdd }: { c: CaseEntry; caseFile: string; busy: boolean; onClose: () => void; onAdd: (id: string, name: string) => void }) {
  const [id, setId] = useState(() => nextExhibitId(c));
  const [name, setName] = useState(() => exhibitNameOf(caseFile));
  const dialog = useRef<HTMLDivElement>(null);
  useDialog(dialog, onClose);
  const heading = t("Add exhibit to {name}", { name: c.name });
  return (
    <div className="wb-picker" role="presentation" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div ref={dialog} className="wb-picker__dialog hx3-portable" role="dialog" aria-modal="true" aria-label={heading}>
        <header className="wb-picker__head">
          <h3>{heading}</h3>
          <button type="button" className="wb-source__close" aria-label={t("Close")} onClick={onClose}>
            ×
          </button>
        </header>
        <form
          className="hx3-portable__body"
          onSubmit={(e) => {
            e.preventDefault();
            if (id.trim()) onAdd(id.trim(), name.trim());
          }}
        >
          <p className="hx3-settings__path" title={caseFile}>
            {t("Case file")}: {caseFile}
          </p>
          <label className="wb-field">
            <span className="wb-field__label">{t("Exhibit ID")}</span>
            <input className="wb-input" required value={id} spellcheck={false} title={t("Short ID, e.g. A1; appears as a folder in the file view and cannot be changed later.")} onInput={(e) => setId((e.target as HTMLInputElement).value)} />
          </label>
          <p className="reports-hint">{t("Short ID, e.g. A1; appears as a folder in the file view and cannot be changed later.")}</p>
          <label className="wb-field">
            <span className="wb-field__label">{t("Exhibit name")}</span>
            <input className="wb-input" value={name} placeholder={t("Name, e.g. suspect's iPhone")} onInput={(e) => setName((e.target as HTMLInputElement).value)} />
          </label>
          <div className="wb-row">
            <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" onClick={onClose}>
              {t("Cancel")}
            </button>
            <button type="submit" className="hx3-btn hx3-btn--sm" disabled={busy || !id.trim()}>
              {t("Add")}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}

/** Entry point of FLOW. */
export function FlowApp() {
  useLang();
  // Times of cases and runs follow the display zone chosen in the settings.
  useDisplayZone();
  useA1Skin("FLOW");
  const [st, setSt] = useState<LauncherStatus | null>(null);
  const [programs, setPrograms] = useState<ProgramsInfo | null>(null);
  const [runs, setRuns] = useState<RunInfo[]>([]);
  const [cases, setCases] = useState<CaseEntry[] | null>(null);
  // Index updates started from the case list (exhibit added/removed), by case folder.
  const [fallJobs, setFallJobs] = useState<Record<string, FallJob>>({});
  const [open, setOpen] = useState<Area | null>(null);
  // Areas opened once stay alive in the background (inputs, running session).
  const [visited, setVisited] = useState<Set<Area>>(new Set());
  // Run started in FLOW Acquire (pipeline, preview) that FLOW Process is to show.
  const [processJob, setProcessJob] = useState<number | null>(null);
  // Image from the image-creation pipeline for FLOW Identify.
  const [agentImage, setAgentImage] = useState<string | null>(null);
  const [picking, setPicking] = useState(false);
  const [portable, setPortable] = useState<CaseEntry | null>(null);
  // Case to which a finished case file is added as an exhibit (ADR 0033).
  const [addTo, setAddTo] = useState<CaseEntry | null>(null);
  // Picked case file waiting for identifier and name before it is added.
  const [addFile, setAddFile] = useState<{ c: CaseEntry; file: string } | null>(null);
  // Case settings dialog: by path, so the dialog follows the reloaded case list.
  const [settingsFor, setSettingsFor] = useState<string | null>(null);
  const settingsCase = settingsFor ? (cases?.find((c) => c.path === settingsFor) ?? null) : null;
  const [busy, setBusy] = useState(false);
  /** What the running action does (shown next to the spinner); null = generic. */
  const [busyLabel, setBusyLabel] = useState<string | null>(null);
  const [msg, setMsg] = useState<{ text: string; error: boolean } | null>(null);
  const msgTimer = useRef(0);
  // ADR 0034: view (apps/dashboard), network mode, machine per area.
  const [view, setView] = useState<FlowView>("apps");
  const [netCfg, setNetCfg] = useState<NetConfig | null>(null);
  const [ov, setOv] = useState<Overview | null>(null);
  const [netOpen, setNetOpen] = useState(false);
  const [aiOpen, setAiOpen] = useState(false);
  const [ffmpegOpen, setFfmpegOpen] = useState(false);
  const [targets, setTargets] = useState<Record<Area, string | null>>({ image: null, new: null, open: null, agent: null });
  const [caseNodeFor, setCaseNodeFor] = useState<CaseEntry | null>(null);
  const netOn = !!netCfg?.enabled;

  // The areas stay mounted behind the dashboard so that their forms keep the input – but not typed
  // passwords and keys: they are dropped here.
  const [forget, setForget] = useState(0);
  const switchView = (v: FlowView) => {
    setView(v);
    if (v === "dashboard" && v !== view) setForget((n) => n + 1);
    saveSetting({ view: v });
  };

  const show = (a: Area | null) => {
    setOpen(a);
    setHelpContext(a ? AREA_HELP[a] : "flow");
    if (a) setVisited((v) => (v.has(a) ? v : new Set(v).add(a)));
  };

  // Address with `#case=…`/`#share=…` (ADR 0060, e.g. from FLOW Explore): show FLOW Identify right away.
  useEffect(() => {
    if (readAnalysePreset()) show("agent");
  }, []);

  const toast = (text: string, error = false) => {
    window.clearTimeout(msgTimer.current);
    setMsg({ text, error });
    msgTimer.current = window.setTimeout(() => setMsg(null), error ? 8000 : 5000);
  };

  useEffect(() => {
    launcher
      .status()
      .then((s) => {
        setSt(s);
        if (s.settings.view === "dashboard") setView("dashboard");
      })
      .catch((e: Error) => toast(e.message, true));
    net
      .config()
      .then(setNetCfg)
      .catch(() => undefined);
    launcher
      .programs()
      .then(setPrograms)
      .catch(() => undefined);
  }, []);

  const loadCases = () =>
    launcher
      .cases({ sort: "opened", order: "desc", limit: 500 })
      .then((p) => setCases(p.rows))
      .catch((e: Error) => toast(e.message, true));

  // The case list every 15 s (not in the background) and when the window gets the focus.
  usePoll(
    () => ({
      fetch: () => loadCases(),
      onData: () => undefined,
      interval: 15_000,
      skipHidden: true
    }),
    []
  );
  useEffect(() => {
    const onFocus = () => void loadCases();
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, []);

  // Runs: every second while one is running, otherwise every 4 s.
  usePoll(() => {
    let lastRunning = -1;
    // FLOW Explore windows that could not open their case after the click was answered: each
    // once; those already there when FLOW (re)loads were reported before.
    let seenFailures: Set<number> | null = null;
    return {
      fetch: () => launcher.runs(),
      onData: (r) => {
        setRuns(r.rows);
        if (lastRunning > r.running) void loadCases();
        lastRunning = r.running;
        const failed = r.viewerFailures ?? [];
        if (seenFailures) {
          const fresh = failed.filter((f) => !seenFailures?.has(f.id));
          const last = fresh[fresh.length - 1];
          if (last) {
            toast(`${t("FLOW Explore could not open {name}", { name: caseLabel(last.case) })}: ${ts(last.error)}`, true);
            void loadCases();
          }
        }
        seenFailures = new Set(failed.map((f) => f.id));
        return r.running ? 1000 : 4000;
      },
      // Window in the background (minimized, other tab): do not read the runs every second.
      skipHidden: true,
      interval: 4000,
      onError: () => 5000
    };
  }, []);

  // Nodes for the selection per area and the case node (network mode only); one poll with the dashboard.
  useEffect(() => {
    if (!netOn) setOv(null);
  }, [netOn]);
  netOverview.use(netOn, 5000, setOv, undefined, [netCfg?.nodes.length]);

  // A case runs at most once: the server reports an already started viewer (ADR 0014).
  // `node`: result on a node, opened here via the share (ADR 0034). `false`: not opened.
  const openCase = async (path: string, image: string | null | undefined, name: string, node: string | null = null): Promise<boolean> => {
    setBusyLabel(t("Opening {name} …", { name }));
    setBusy(true);
    try {
      const l = node ? makeLauncher(net.base(node), node) : launcher;
      const r = await openViewerConfirmed(l, path, image, name);
      if (!r) return false;
      toast(
        !r.reused
          ? t("Starting FLOW Explore with {name}. Large cases take a moment to open the first time.", { name })
          : r.state === "starting"
            ? t("{name} is already being opened – please wait, the window will appear shortly.", { name })
            : r.url
              ? t("{name} is already open in FLOW Explore; the view has been opened again.", { name })
              : t("{name} is already open in FLOW Explore (see taskbar).", { name })
      );
      void loadCases();
      return true;
    } catch (e) {
      toast((e as Error).message, true);
      return false;
    } finally {
      setBusy(false);
      setBusyLabel(null);
    }
  };

  // Add or remove an exhibit: the server changes the case at once and updates the case index in
  // the background (large cases: up to an hour); the case row shows the progress.
  const trackJob = (c: CaseEntry, job: FallJob) => setFallJobs((m) => ({ ...m, [c.path]: job }));
  const fallJobDone = (j: FallJob) => {
    // Keep the final state: a row that mounts again must not poll and report it a second time.
    setFallJobs((m) => Object.fromEntries(Object.entries(m).map(([k, v]) => [k, v.id === j.id ? j : v])));
    if (j.state === "failed") toast(`${t("The case index of {name} could not be built", { name: j.name })}: ${ts(j.error ?? "")}`, true);
    else if (j.state === "cancelled") toast(t("Building the case index of {name} was cancelled; the case shows the previous state until it is built again.", { name: j.name }));
    else toast(t("The case index of {name} is up to date.", { name: j.name }));
    void loadCases();
  };
  const addExhibit = async (c: CaseEntry, caseFile: string, id: string, name: string) => {
    setBusyLabel(t("Adding exhibit …"));
    setBusy(true);
    try {
      const r = await launcher.fallAdd(c.path, caseFile, id, name);
      setAddFile(null);
      trackJob(c, r.job);
      toast(t("{id} ({name}) now belongs to {fall}.", { id: r.exhibit.id, name: r.exhibit.name, fall: c.name }) + (r.job.state === "running" ? ` ${t("The case index is updated in the background.")}` : ""));
      void loadCases();
    } catch (e) {
      toast((e as Error).message, true);
    } finally {
      setBusy(false);
      setBusyLabel(null);
    }
  };
  const switchContentIndex = async (c: CaseEntry, on: boolean) => {
    const ask = on
      ? t("Build a content index for {fall}? The content filter (“contains”) then answers in a fraction of a second even on a cold drive. The index needs about as much disk space as the record data again and is built in the background (large cases: up to an hour); FLOW Explore uses it the next time the case is opened.", { fall: c.name })
      : t("Remove the content index of {fall}? The content filter then reads all records again.", { fall: c.name });
    if (!window.confirm(ask)) return;
    setBusy(true);
    try {
      await launcher.fallContentIndex(c.path, on);
      toast(on ? t("The content index of {fall} is being built in the background.", { fall: c.name }) : t("The content index of {fall} is being removed.", { fall: c.name }));
      void loadCases();
    } catch (e) {
      toast((e as Error).message, true);
    } finally {
      setBusy(false);
      setBusyLabel(null);
    }
  };
  const removeCase = async (c: CaseEntry) => {
    try {
      await launcher.removeCase(c.path);
      setCases((list) => (list ? list.filter((x) => x.path !== c.path) : list));
      void loadCases();
    } catch (e) {
      toast((e as Error).message, true);
    }
  };
  const switchFtsFold = async (c: CaseEntry, on: boolean) => {
    const ask = on
      ? t("Rebuild the case index of {fall} so that its full-text search finds German spelling variants (Grüße, Grüsse, Gruesse)? The rebuild runs in the background; the case can be used meanwhile.", { fall: c.name })
      : t("Rebuild the case index of {fall} without German spelling variants in the full-text search?", { fall: c.name });
    if (!window.confirm(ask)) return;
    setBusy(true);
    try {
      const r = await launcher.fallFtsFold(c.path, on);
      if (r.job) trackJob(c, r.job);
      toast(r.job ? t("The case index of {fall} is rebuilt in the background.", { fall: c.name }) : t("Saved; applied when the case index is built."));
      void loadCases();
    } catch (e) {
      toast((e as Error).message, true);
    } finally {
      setBusy(false);
      setBusyLabel(null);
    }
  };
  const removeExhibit = async (c: CaseEntry, id: string, name: string) => {
    if (!window.confirm(t("Remove {id} ({name}) from {fall}? The case file is kept; tags and comments remain in the case.", { id, name, fall: c.name }))) return;
    setBusy(true);
    try {
      const r = await launcher.fallRemove(c.path, id);
      trackJob(c, r.job);
      toast(t("{id} was removed from {fall}.", { id, fall: c.name }) + (r.job.state === "running" ? ` ${t("The case index is updated in the background.")}` : ""));
      void loadCases();
    } catch (e) {
      toast((e as Error).message, true);
    } finally {
      setBusy(false);
      setBusyLabel(null);
    }
  };

  // Acquisitions of the running system (`live-…`) belong to FLOW Acquire as well.
  const isImaging = (r: RunInfo) => r.program === "image" || r.program.startsWith("live-");
  const processing = runs.filter((r) => r.program !== "analyse" && !isImaging(r));
  const imaging = runs.filter(isImaging);
  const imagingRunning = imaging.filter((r) => r.state === "running");
  const runningCase = processing.filter((r) => r.state === "running");
  const agentRuns = runs.filter((r) => r.program === "analyse");
  const agentRunning = agentRuns.some((r) => r.state === "running");

  const details: Record<Area, { label: string; rows: Detail[] }> = {
    image: imagingRunning.length
      ? {
          label: t("Running now"),
          rows: imagingRunning.slice(0, 3).map((r) => ({ key: r.id, a: baseName(r.image), b: percent(r), title: `${r.image} → ${r.output ?? ""}`, onClick: () => show("image") }))
        }
      : {
          label: t("Recently created"),
          rows: imaging.slice(0, 3).map((r) => ({ key: r.id, a: baseName(r.output), b: r.state === "done" ? when(r.finishedMs ?? r.updatedMs) : stateLabel(r.state), title: `${r.image} → ${r.output ?? ""}`, onClick: () => show("image") }))
        },
    new: runningCase.length
      ? {
          label: t("Running now"),
          rows: runningCase.slice(0, 3).map((r) => ({ key: r.id, a: caseLabel(r.output ?? r.image), b: percent(r), title: [r.image, phaseLine(r.phase, r.step, r.progress.percent)].filter(Boolean).join("\n"), onClick: () => show("new") }))
        }
      : {
          label: t("Recently created"),
          rows: processing
            .filter((r) => r.state === "done" && r.output && r.outputExists !== false)
            .slice(0, 3)
            .map((r) => ({ key: r.id, a: caseLabel(r.output), b: when(r.finishedMs ?? r.updatedMs), title: r.output ?? undefined, disabled: busy, onClick: () => void openCase(r.output ?? "", r.image, caseLabel(r.output)) }))
        },
    open: {
      label: t("Recently opened"),
      rows: (cases ?? [])
        .filter((c) => c.state === "ok")
        .slice(0, 3)
        .map((c) => ({ key: c.path, a: c.name, b: when(c.openedMs), title: c.path, disabled: busy, onClick: () => void openCase(c.path, c.image ?? c.facts?.image, c.name) }))
    },
    agent: {
      label: t("Recent searches"),
      rows: agentRuns.slice(0, 3).map((r) => ({ key: r.id, a: baseName(r.image), b: r.state === "running" ? t("running") : when(r.finishedMs ?? r.updatedMs), title: `${r.image}\n${stateLabel(r.state)}`, onClick: () => show("agent") }))
    }
  };

  const areas: Array<{ id: Area; title: string; tagline: string; cta: string; badge: string | null }> = [
    { id: "image", title: "FLOW Acquire", tagline: t("Secure storage media – E01, AFF4, raw"), cta: t("Choose device"), badge: imagingRunning.length ? percent(imagingRunning[0]) : null },
    { id: "new", title: "FLOW Process", tagline: t("Process, parse and enrich data and prepare it for FLOW Explore"), cta: t("Choose image"), badge: runningCase.length ? percent(runningCase[0]) : null },
    { id: "open", title: "FLOW Explore", tagline: t("Open cases: search, filter, tag and evaluate the data"), cta: t("Choose case"), badge: null },
    { id: "agent", title: "FLOW Identify", tagline: t("Use AI to open up unknown data sources"), cta: t("Set up search"), badge: agentRunning ? t("running") : null }
  ];

  const info = programs ? `FLOW ${programs.versions.program} · ${t("Engine")} ${programs.versions.engine}` : undefined;

  // Start page and dashboard: logo top left, Apps/Dashboard switch and gear top right. An opened
  // area fills the window; its header row has "Back", logo, title and the gear only – other
  // areas are reached via the start page.
  const logo = <span className="app-logo tl-logo" aria-hidden="true" style={{ ["--app-logo" as string]: LOGO }} />;
  const corner = (withSwitch: boolean) => (
    <div className="hx3-corner">
      {withSwitch ? (
        <nav className="net-viewtoggle" aria-label={t("View")}>
          <button type="button" aria-pressed={view === "apps"} onClick={() => switchView("apps")}>
            {t("Apps")}
          </button>
          <button type="button" aria-pressed={view === "dashboard"} onClick={() => switchView("dashboard")}>
            {t("Dashboard")}
          </button>
        </nav>
      ) : null}
      <HelpButton className="hx3-gear hx3-help" />
      <SettingsMenu title="FLOW" info={info} className="hx3-gear" activeClass="hx3-gear--active" menuStyle={{ right: 16, top: 60 }} extra={[{ label: t("Network mode …"), onClick: () => setNetOpen(true) }, { label: t("AI services …"), onClick: () => setAiOpen(true) }, { label: t("ffmpeg …"), onClick: () => setFfmpegOpen(true) }]} rows={<ParallelRunsItem />} />
    </div>
  );

  // Network mode: case nodes for new cases (this machine, if it is a case node, and nodes).
  const caseNodes = netOn
    ? [
        ...(ov?.self.serve && ov.self.roles.includes("case") && ov.self.id ? [{ id: ov.self.id, name: ov.self.name }] : []),
        ...(ov?.nodes ?? []).filter((n) => n.online && (n.status?.roles ?? n.roles).includes("case")).map((n) => ({ id: n.id, name: n.name }))
      ]
    : [];
  const setTarget = (a: Area, node: string | null) => setTargets((x) => ({ ...x, [a]: node }));

  // ADR 0034 addendum 2026-11-27: while this computer is shared in the LAN (network mode with
  // "Share this computer as a node"), FLOW says so on every view – a node set up once keeps
  // listening at every start.
  const lanNotice =
    netCfg?.enabled && netCfg.serve ? (
      <div className="hx3-lan" role="status">
        <span>
          {netCfg.server.running
            ? t("LAN sharing is on: paired orchestrators can reach this computer on port {port}.", { port: netCfg.port })
            : t("LAN sharing is switched on, but its server does not run.")}
        </span>
        <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" onClick={() => setNetOpen(true)}>
          {t("Network mode …")}
        </button>
      </div>
    ) : null;

  const dialogs = (
    <>
      {lanNotice}
      {msg ? (
        <div className={msg.error ? "hx3-toast hx3-toast--error" : "hx3-toast"} role={msg.error ? "alert" : "status"}>
          {msg.text}
        </div>
      ) : null}
      {aiOpen ? (
        <AiSettingsDialog
          onClose={() => {
            setAiOpen(false);
            // A form that shows the service content goes to reads the settings again.
            window.dispatchEvent(new Event("flown6-ai-settings"));
          }}
        />
      ) : null}
      {ffmpegOpen ? <FfmpegDialog onClose={() => setFfmpegOpen(false)} /> : null}
      <FfmpegPrompt />
      {netOpen && st ? (
        <NetworkDialog
          roots={st.roots}
          onClose={() => setNetOpen(false)}
          onChanged={(c) => {
            setNetCfg(c);
            // An area on a node that is gone (removed, network mode off) runs on this computer again.
            const known = (id: string | null) => (c.enabled && c.nodes.some((n) => n.id === id) ? id : null);
            setTargets((x) => ({ image: known(x.image), new: known(x.new), open: known(x.open), agent: known(x.agent) }));
          }}
        />
      ) : null}
      {caseNodeFor ? (
        <CaseNodeDialog
          c={caseNodeFor}
          ov={ov}
          onClose={() => setCaseNodeFor(null)}
          onDone={() => {
            setCaseNodeFor(null);
            toast(t("Case node set."));
            void loadCases();
          }}
        />
      ) : null}
    </>
  );

  const dash = view === "dashboard";

  return (
    <main className={dash ? "hx3 net-dashview" : open ? "hx3 hx3--open" : "hx3"}>
      <h1 className="sr-only">FLOW</h1>
      {dash ? (
        <>
          <header className="net-dashview__head">
            <span className="hx3-home" role="img" aria-label="FLOW" title="FLOW">
              {logo}
            </span>
            <h2>{t("Dashboard")}</h2>
            {corner(true)}
          </header>
          <Dashboard cases={cases} onOpenCase={(p, img, name, node) => void openCase(p, img, name, node)} onNetwork={() => setNetOpen(true)} toast={toast} />
        </>
      ) : open === null ? (
        <>
          <span className="hx3-home" role="img" aria-label="FLOW" title="FLOW">
            {logo}
          </span>
          {corner(true)}
        </>
      ) : null}
      {areas.map((a) => {
        const big = !dash && open === a.id;
        const strip = open !== null && !big;
        const idle = !dash && open === null;
        const d = details[a.id];
        return (
          // Behind the dashboard only the panes stay (their forms keep the input), out of sight.
          <section key={a.id} style={dash ? { display: "none" } : undefined} className={big ? "hx3-col hx3-col--big" : strip ? "hx3-col hx3-col--strip" : "hx3-col hx3-col--idle"} aria-label={a.title}>
            {idle ? <button type="button" className="hx3-hit" aria-label={t("Open {name}", { name: a.title })} onClick={() => show(a.id)} /> : null}
            {idle ? (
              <div className="hx3-idle">
                <span className="hx3-icon">
                  <AreaIcon area={a.id} />
                  {a.badge ? <span className="hx3-run" role="img" aria-label={t("Running now")} title={`${t("Running now")} · ${a.badge}`} /> : null}
                </span>
                <h2>{a.title}</h2>
                {/* Idle state: only icon and title; everything else appears on hover or focus. */}
                <div className="hx3-more">
                  <p>{a.tagline}</p>
                  <span className="hx3-cta" aria-hidden="true">
                    {a.cta}
                  </span>
                  {d.rows.length ? (
                    <>
                      <span className="hx3-more__label">{d.label}</span>
                      {d.rows.map((r) => (
                        <button key={r.key} type="button" className="hx3-more__row" title={r.title} disabled={r.disabled} onClick={r.onClick}>
                          <span>{r.a}</span>
                          <span>{r.b}</span>
                        </button>
                      ))}
                    </>
                  ) : null}
                </div>
              </div>
            ) : null}
            {big ? (
              <header className="hx3-head">
                <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet hx3-back" aria-label={t("Back to overview")} title={t("Back to overview")} onClick={() => show(null)}>
                  <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <path d="m15 6-6 6 6 6" />
                  </svg>
                  {t("Back")}
                </button>
                <span className="hx3-home" aria-hidden="true">
                  {logo}
                </span>
                <h2>{a.title}</h2>
                {netOn && AREA_ROLE[a.id] ? <NodePicker ov={ov} role={AREA_ROLE[a.id] as NodeRole} value={targets[a.id]} onChange={(n) => setTarget(a.id, n)} /> : null}
                {corner(false)}
              </header>
            ) : null}
            <div className="hx3-pane" hidden={!big}>
              {/* The case list goes on in the background while another area is in front: it reports finished index builds. */}
              <AreaContext.Provider value={{ active: big || (a.id === "open" && !dash), forget }}>
                {visited.has(a.id) ? (
                  a.id === "image" ? (
                    <TargetPane key={targets.image ?? "local"} node={targets.image}>
                      <ImagerPane
                        active={big}
                        onProcessing={(id) => {
                          // The pipeline continues processing on the same machine.
                          setTarget("new", targets.image);
                          setProcessJob(id ?? null);
                          show("new");
                        }}
                        onAgent={(img) => {
                          setAgentImage(img);
                          setTarget("agent", targets.image);
                          show("agent");
                        }}
                      />
                    </TargetPane>
                  ) : a.id === "new" ? (
                    <TargetPane key={targets.new ?? "local"} node={targets.new}>
                      <ProcessingPane active={big} showJob={processJob} onJobShown={() => setProcessJob(null)} net={netOn ? { priority: targets.new !== null || (ov?.self.slots ?? 0) > 0, caseNodes, node: ov?.nodes.find((n) => n.id === targets.new)?.name ?? null, enrich: ov?.nodes.find((n) => n.id === targets.new)?.status?.enrich, embed: ov?.nodes.find((n) => n.id === targets.new)?.status?.embed } : undefined} />
                    </TargetPane>
                  ) : a.id === "open" ? (
                    <CasesPane
                      cases={cases}
                      busy={busy}
                      onOpen={(c) => void openCase(c.path, c.image ?? c.facts?.image, c.name)}
                      onPortable={setPortable}
                      onPick={() => setPicking(true)}
                      onSettings={(c) => setSettingsFor(c.path)}
                      onContentIndex={(c, on) => void switchContentIndex(c, on)}
                      onCaseNode={netOn ? setCaseNodeFor : undefined}
                      selfNode={netOn ? (ov?.self.id ?? null) : null}
                      onRemove={(c) => void removeCase(c)}
                      jobs={fallJobs}
                      onJobDone={fallJobDone}
                    />
                  ) : (
                    <TargetPane key={targets.agent ?? "local"} node={targets.agent}>
                      <WithStatus>
                        {(s) => (
                          <section className="reports-builder wb-launch__pane tl">
                            <AnalyseView st={s} active={big} presetImage={agentImage} onOpenFall={(f) => openCase(f, null, f.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || f, targets.agent)} />
                          </section>
                        )}
                      </WithStatus>
                    </TargetPane>
                  )
                ) : null}
              </AreaContext.Provider>
            </div>
          </section>
        );
      })}
      {dialogs}
      {portable ? <PortableDialog c={portable} roots={st?.roots ?? []} onClose={() => setPortable(null)} /> : null}
      {settingsCase ? <CaseSettingsDialog c={settingsCase} busy={busy} onClose={() => setSettingsFor(null)} onAddExhibit={setAddTo} onRemoveExhibit={(c, id, name) => void removeExhibit(c, id, name)} onFtsFold={(c, on) => void switchFtsFold(c, on)} /> : null}
      {addTo ? (
        <FilePicker
          mode="case"
          heading={t("Add exhibit to {name}", { name: addTo.name })}
          roots={st?.roots ?? []}
          start={addTo.path}
          onCancel={() => setAddTo(null)}
          onPick={(p) => {
            const c = addTo;
            setAddTo(null);
            setAddFile({ c, file: p });
          }}
        />
      ) : null}
      {addFile ? <AddExhibitDialog c={addFile.c} caseFile={addFile.file} busy={busy} onClose={() => setAddFile(null)} onAdd={(id, name) => void addExhibit(addFile.c, addFile.file, id, name)} /> : null}
      {picking ? (
        <FilePicker
          mode="case"
          heading={t("Open case")}
          roots={st?.roots ?? []}
          start={cases?.[0]?.path ?? ""}
          onCancel={() => setPicking(false)}
          onPick={(p) => {
            setPicking(false);
            void openCase(p, null, caseLabel(p));
          }}
        />
      ) : null}
      <Busy variant="float" active={busy} label={busyLabel ?? t("Please wait …")} />
    </main>
  );
}
