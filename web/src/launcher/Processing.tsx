import type { ComponentChildren } from "preact";
import { useEffect, useId, useRef, useState } from "react";
import { formatBytes, formatCount } from "../format";
import { Busy } from "../components/Busy";
import { aiApi, type AiConfig } from "../ai/api";
import { t, tn } from "../i18n";
import { FilePicker, type PickMode } from "./FilePicker";
import { PathField } from "./PathField";
import { FfmpegNotice } from "./Ffmpeg";
import { UnlockPanel } from "./Unlock";
import { Side, Step, ToolFrame, sideTitle } from "./Tool";
import { phaseLine } from "./phase";
import { useLauncher, LauncherError, type Priority, type CarvingSummary, type StoredHashesCheck, type DetectResult, type JobState, type KeyKind, type LauncherStatus } from "./api";
import { useForget, usePaused } from "./area";
import { openViewerConfirmed } from "./openViewer";
import { poll } from "./usePoll";
import { ts, tsLines } from "../i18n/server";
import { BatchProgress, MoreExhibits, extraMissing, extraPlatforms, toBatchExhibit, type ExtraExhibit } from "./Batch";

export const PLATFORM_LABELS: Record<string, string> = { android: "Android", ios: "iOS", linux: "Linux", macos: "macOS", windows: "Windows", chromeos: "ChromeOS", desktop: "Desktop" };

export function baseName(p: string): string {
  const parts = p.split(/[\\/]+/).filter(Boolean);
  return parts[parts.length - 1] ?? p;
}

/** Suggestion for the case folder: `<FLOW>/<image without extension>-<date>`. */
function suggestDir(st: LauncherStatus, image: string): string {
  const stem = baseName(image).replace(/\.(e01|ex01|s01|l01|lx01|aff4|vmdk|vhdx?|qcow2|dd|raw|img|001|tar\.gz|tgz|tar|zip|ab|dmg|bin)$/i, "") || "Fall";
  const d = new Date();
  const day = `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
  return `${st.defaultCaseDir}${st.sep}${stem}-${day}`;
}

/** Is `child` the same path as `parent` or below it? Separators of both kinds and trailing ones
 *  don't count; on Windows neither does case. */
export function pathInside(child: string, parent: string, sep: string): boolean {
  const norm = (p: string) => {
    const s = p.trim().replace(/[\\/]+/g, "/").replace(/\/+$/, "");
    return sep === "\\" ? s.toLowerCase() : s;
  };
  const c = norm(child);
  const p = norm(parent);
  return !!c && !!p && (c === p || c.startsWith(`${p}/`));
}

/** Is `child` inside one of the image folders? */
function pathInsideAny(child: string, parents: string[], sep: string): boolean {
  return parents.some((p) => p.trim() && pathInside(child, p, sep));
}

/** An exhibit ID given twice (case-insensitive, as on Windows); `null` if none. */
function duplicateIds(ids: string[]): string | null {
  const seen = new Set<string>();
  for (const id of ids.map((x) => x.trim()).filter(Boolean)) {
    const k = id.toLowerCase();
    if (seen.has(k)) return t("The ID “{id}” is given twice.", { id });
    seen.add(k);
  }
  return null;
}

/** The same image twice in a batch; `null` if none. */
function duplicateImages(images: string[], sep: string): string | null {
  const seen = new Set<string>();
  for (const p of images.map((x) => x.trim()).filter(Boolean)) {
    const k = sep === "\\" ? p.toLowerCase() : p;
    if (seen.has(k)) return t("The image {name} is in the batch twice.", { name: baseName(p) });
    seen.add(k);
  }
  return null;
}

/** Key file per platform: keystore for Android, keychain for iOS. */
export const KEY_KINDS: Array<{ kind: KeyKind; platform: string }> = [
  { kind: "keystore", platform: "android" },
  { kind: "keychain", platform: "ios" }
];

/** Backups bring their own keys (or need none); only extractions require a key file. */
export const BACKUP_KINDS = new Set(["itunes-backup", "adb-backup"]);

/** `missing`: the image does not exist (never startable); other errors: unknown or damaged format. */
export type Detect = { status: "idle" } | { status: "running" } | { status: "error"; error: string; missing?: boolean } | { status: "done"; result: DetectResult };

export interface KeyState {
  path: string;
  /** Chosen automatically from the image's folder (replaced for a different image). */
  auto: boolean;
  skip: boolean;
}

export const NO_KEY: KeyState = { path: "", auto: false, skip: false };

/** Key files after the detection of a (new) image: the suggestion from the image's folder replaces an
 *  automatic choice; a file chosen by the user stays. "Skip" is reset, the new image is asked anew. */
export function suggestKeys(prev: Record<KeyKind, KeyState>, found: DetectResult["keyFiles"]): Record<KeyKind, KeyState> {
  const next = { ...prev };
  for (const { kind } of KEY_KINDS) {
    const hit = found.find((k) => k.kind === kind);
    const cur = prev[kind];
    if (!cur.path || cur.auto) next[kind] = hit ? { path: hit.path, auto: true, skip: false } : NO_KEY;
    else next[kind] = { ...cur, skip: false };
  }
  return next;
}

function rootsLabel(roots: string[]): string {
  if (!roots.length || (roots.length === 1 && roots[0] === "")) return t("Image root");
  return roots.map((r) => (r === "" ? "/" : r)).join(", ");
}

/** Detected operating systems: one line below the image field. */
export function DetectInfo({ detect }: { detect: Detect }) {
  if (detect.status === "idle") return null;
  if (detect.status === "running")
    return (
      <p className="reports-hint wb-detect" role="status">
        {t("Detecting operating system …")}
      </p>
    );
  if (detect.status === "error") return <p className="wb-error">{t("Detection not possible: {error}", { error: detect.error })}</p>;
  const { systems } = detect.result;
  if (detect.result.locked) return null;
  return (
    <>
      {systems.length ? (
        <ul className="wb-systems" role="status" aria-label={t("Detected operating systems")}>
          {systems.map((s) => (
            <li key={s.platform} className="wb-system" title={`${rootsLabel(s.roots)}\n${s.evidence.join("\n")}`}>
              <span className="wb-badge wb-badge--ok">{PLATFORM_LABELS[s.platform] ?? s.platform}</span>
              {s.name && s.name !== PLATFORM_LABELS[s.platform] ? <span>{s.name}</span> : null}
            </li>
          ))}
        </ul>
      ) : (
        <p className="reports-hint wb-detect" role="status">
          {t("No operating system detected – please choose the platforms below yourself.")}
        </p>
      )}
      <ImageWarnings warnings={detect.result.warnings ?? []} files={detect.result.files} />
    </>
  );
}

/** Notices of the image access (unreadable ranges read as zeros, incomplete segment series,
 *  partitions or file systems left out, format not supported) and "no files": parts of the
 *  evidence are not read – never only in the log. */
export function ImageWarnings({ warnings, files }: { warnings: string[]; files?: number | null }) {
  const empty = files === 0;
  if (!warnings.length && !empty) return null;
  // The headline and the number always show; the notices themselves (often long lists of
  // paths) only on request, so a damaged image does not push the form off the screen.
  const shown = warnings.slice(0, MAX_IMAGE_WARNINGS);
  const list = (
    <ul>
      {shown.map((w) => {
        const text = ts(w);
        return (
          <li key={w} title={text}>
            {text}
          </li>
        );
      })}
      {warnings.length > shown.length ? <li>{tn(warnings.length - shown.length, "1 more notice in errors.jsonl", "{n} more notices in errors.jsonl")}</li> : null}
    </ul>
  );
  return (
    <div className="reports-hint wb-hint--warn wb-image-warnings" role="alert">
      <strong>{empty ? t("No files could be read from the image.") : t("The image could only be read in part.")}</strong>
      {warnings.length === 1 ? (
        list
      ) : warnings.length > 1 ? (
        <details>
          <summary>{tn(warnings.length, "Show 1 notice", "Show {n} notices")}</summary>
          {list}
        </details>
      ) : null}
    </div>
  );
}

/** Notices listed in the image warning; the rest are in `errors.jsonl`. */
const MAX_IMAGE_WARNINGS = 50;

/** Labelled field without numbers and explanatory text. */
function Field({ label, children }: { label: string; children: ComponentChildren }) {
  // The visible label also names the controls below it for screen readers.
  const id = useId();
  return (
    <div className="wb-field" role="group" aria-labelledby={id}>
      <span id={id} className="wb-field__label">{label}</span>
      {children}
    </div>
  );
}

function elapsed(job: JobState, now: number): string {
  const s = Math.max(0, Math.round(((job.finishedMs ?? now) - job.startedMs) / 1000));
  return s < 60 ? `${s} s` : `${Math.floor(s / 60)} min ${s % 60} s`;
}

/** Carving in one line: numbers, finds per extension and file systems not searched (ADR 0028). */
/** Check of the hashes an E01/AFF4 container stores (`run.json` › `image.stored_hashes_check`),
 *  only when it was asked for. */
export function StoredHashLine({ c }: { c: StoredHashesCheck }) {
  const names = (v?: string[]) => (v ?? []).map((a) => a.toUpperCase().replace("SHA", "SHA-")).join(", ");
  const bad = c.result === "mismatch" || c.result === "damaged";
  const text =
    c.result === "verified"
      ? t("Hashes stored in the image verified: {list} match", { list: names(c.compared) })
      : c.result === "mismatch"
        ? t("Hashes stored in the image do NOT match: {list} differ", { list: names(c.mismatches) })
        : c.result === "damaged"
          ? t("Hashes stored in the image: the image is damaged ({size} unreadable)", { size: formatBytes(c.bad_bytes ?? 0) })
          : t("Hashes stored in the image: not applicable (no E01/AFF4 container with stored hashes)");
  return (
    <p className={bad ? "reports-hint wb-hint--warn" : "reports-hint"} role={bad ? "alert" : "status"}>
      {text}
    </p>
  );
}

function CarvingLine({ c }: { c: CarvingSummary }) {
  const types = c.byType.map((x) => `${x.type} ${formatCount(x.count)}`).join(", ");
  return (
    <p className="reports-hint wb-carving" role="status">
      <strong>{t("Carving")}:</strong> {tn(c.files, "1 file", "{n} files", { n: formatCount(c.files) })}
      {c.fragments || c.fragmentFiles ? `, ${tn(c.fragmentFiles, "1 fragment", "{n} fragments", { n: formatCount(c.fragmentFiles) })}` : ""}
      {types ? ` (${types})` : ""}
      {` · ${t("{size} searched", { size: formatBytes(c.scannedBytes) })}`}
      {c.skipped.length ? ` · ${t("not searched: {list}", { list: c.skipped.join(", ") })}` : ""}
      {(c.diskHeaders ?? []).map((d) => (
        <span key={`${d.location}-${d.offset}`} className="wb-carving-disk">
          <br />
          {t("Virtual disk header ({format}) in {location} at byte {offset}", {
            format: d.format.toUpperCase(),
            location: d.location,
            offset: String(d.offset),
          })}
          {d.diskSize ? ` · ${t("disk {size}", { size: formatBytes(d.diskSize) })}` : ""}
          {d.uuid ? ` · UUID ${d.uuid}` : ""}
          {` · ${d.complete ? t("contiguous") : t("rest fragmented or overwritten")}`}
        </span>
      ))}
    </p>
  );
}

/** Label of a queue priority (ADR 0034). */
export function priorityLabel(p: string): string {
  const m: Record<string, string> = { low: t("low"), normal: t("normal"), high: t("high"), urgent: t("urgent") };
  return m[p] ?? p;
}

function RunProgress({ job, log, err, stalled, viewerStarted, onCancel, onOpen, onBack, onReveal }: { job: JobState; log: string[]; err: string | null; stalled: boolean; viewerStarted: boolean; onCancel: () => void; onOpen: () => void; onBack: () => void; onReveal: (path: string) => void }) {
  const [now, setNow] = useState(Date.now());
  const logRef = useRef<HTMLPreElement>(null);
  useEffect(() => {
    if (job.status !== "running") return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [job.status]);
  useEffect(() => {
    const el = logRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [log.length]);
  const s = job.summary;
  const errors = s ? s.totals.conversion_errors + s.totals.file_errors : 0;
  // Notices of the image access: the evidence was not read completely.
  const imageWarnings = s?.image?.warnings ?? [];
  const warned = job.status === "done" && (imageWarnings.length > 0 || s?.image?.files === 0);
  const details = s && (s.uncovered?.length || s.hits.length || s.untouchedTotal);
  return (
    <>
      <div className="reports-builder__scroll">
        <header className="reports-builder__head">
          <h3>
            {job.status === "queued"
              ? t("Processing is waiting …")
              : job.status === "running"
                ? t("Processing running …")
                : job.status === "done"
                  ? warned
                    ? t("Processing complete – with warnings")
                    : t("Processing complete")
                  : job.status === "cancelled"
                    ? t("Processing cancelled")
                    : job.status === "interrupted"
                      ? t("Processing interrupted")
                      : t("Processing failed")}
          </h3>
          <p className="wb-lean__path" title={`${job.image}\n→ ${job.case}`}>
            {baseName(job.image)} → <code>{job.case}</code>
          </p>
        </header>
        {job.status === "queued" ? (
          <p className="reports-hint" role="status">
            {t("Waiting in the node's queue (priority: {p}). The run starts as soon as a slot is free.", { p: priorityLabel(job.priority ?? "normal") })}
          </p>
        ) : null}
        {job.status === "running" ? (
          <>
            <div className="wb-progress" role="progressbar" aria-label={t("Processing running")} />
            {phaseLine(job.phase, job.step, job.percent) ? (
              <p className="wb-lean__phase" role="status">
                {phaseLine(job.phase, job.step, job.percent)}
              </p>
            ) : null}
            <p className="reports-hint wb-lean__last">{ts(log[log.length - 1] ?? "")}</p>
          </>
        ) : null}
        {s ? (
          <div className="wb-tiles">
            <div className="wb-tile">
              <strong>{formatCount(s.totals.artifacts)}</strong>
              <span>{t("Artifacts")}</span>
            </div>
            <div className={errors > 0 ? "wb-tile wb-tile--warn" : "wb-tile"}>
              <strong>{formatCount(errors)}</strong>
              <span>{tn(errors, "Error", "Errors")}</span>
            </div>
            {imageWarnings.length ? (
              <div className="wb-tile wb-tile--warn">
                <strong>{formatCount(imageWarnings.length)}</strong>
                <span>{tn(imageWarnings.length, "Notice while reading the image", "Notices while reading the image")}</span>
              </div>
            ) : null}
            {s.media ? (
              <div className="wb-tile">
                <strong>{formatCount(s.media.copied + s.media.already_present)}</strong>
                <span>{t("Media in store ({size})", { size: formatBytes(s.media.bytes) })}</span>
              </div>
            ) : null}
            {s.totals.uncovered_files ? (
              <div className="wb-tile wb-tile--warn">
                <strong>{formatCount(s.totals.uncovered_files)}</strong>
                <span>{t("Files with uncovered structure")}</span>
              </div>
            ) : null}
          </div>
        ) : null}
        {s?.image ? <ImageWarnings warnings={imageWarnings} files={s.image.files} /> : null}
        {s?.carving ? <CarvingLine c={s.carving} /> : null}
        {s?.storedHashesCheck ? <StoredHashLine c={s.storedHashesCheck} /> : null}
        {s?.portable ? (
          s.portable.error ? (
            <p className="wb-error">{ts(s.portable.error)}</p>
          ) : (
            <p className="reports-hint" role="status">
              {t("Portable case: {n} files, {size}, {media} of {total} media files", {
                n: formatCount(s.portable.files ?? 0),
                size: formatBytes(s.portable.bytes ?? 0),
                media: formatCount(s.portable.media?.included ?? 0),
                total: formatCount(s.portable.media?.total ?? 0)
              })}
              {s.portable.viewer ? "" : ` · ${t("without FLOW Explore")}`}
              {s.portable.out ? (
                <>
                  {" "}
                  <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" onClick={() => onReveal(s.portable?.out ?? "")}>
                    {t("Show folder")}
                  </button>
                </>
              ) : null}
            </p>
          )
        ) : null}
        {job.error ? <p className="wb-error">{ts(job.error)}</p> : null}
        {err ? <p className="wb-error">{err}</p> : null}
        {s && details ? (
          <details className="wb-more">
            <summary>{t("Details")}</summary>
            {s.uncovered?.length ? (
              <>
                <h4>{t("Uncovered structure")}</h4>
                <table className="wb-hits">
                  <tbody>
                    {s.uncovered.slice(0, 15).map((u) => (
                      <tr key={`${u.id}/${u.path}`}>
                        <td>{u.id}</td>
                        <td>{u.path}</td>
                        <td>{ts(u.reason)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </>
            ) : null}
            {s.hits.length ? (
              <>
                <h4>{t("Hits per description file")}</h4>
                <table className="wb-hits">
                  <tbody>
                    {s.hits.slice(0, 25).map((h) => (
                      <tr key={h.id}>
                        <td>
                          <code>{h.id}</code>
                          {h.status === "seed" ? <span className="wb-badge wb-badge--seed">seed</span> : null}
                        </td>
                        <td className="wb-num">{formatCount(h.rows)}</td>
                        <td className="wb-num">{h.errors ? <span className="wb-error">{tn(h.errors, "1 error", "{n} errors", { n: formatCount(h.errors) })}</span> : null}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </>
            ) : null}
            {s.untouchedTotal ? (
              <>
                <h4>{t("Packages with untouched files")}</h4>
                <table className="wb-hits">
                  <tbody>
                    {s.untouched.map((g) => (
                      <tr key={`${g.platform}/${g.package}`}>
                        <td>
                          <code>{g.package}</code> <span className="reports-hint">{g.platform}</span>
                        </td>
                        <td className="wb-num">{tn(g.files, "1 file", "{n} files", { n: formatCount(g.files) })}</td>
                        <td className="wb-num">{formatBytes(g.bytes)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </>
            ) : null}
            <p className="reports-hint">{t("Complete list in run.json.")}</p>
          </details>
        ) : null}
        <details className="wb-more">
          <summary>{t("Log")}</summary>
          <pre ref={logRef} className="wb-runlog" aria-live="polite">
            {tsLines(log).join("\n")}
          </pre>
        </details>
      </div>
      <footer className="reports-builder__footer">
        <Side
          title={t("Job")}
          rows={[
            { label: t("Image"), value: job.image, mono: true },
            { label: t("Case"), value: job.case, mono: true }
          ]}
        />
        <div className="reports-builder__summary" role="status">
          {viewerStarted ? t("FLOW Explore has been started.") : elapsed(job, now)}
        </div>
        {(job.status === "running" || job.status === "queued") && !stalled ? (
          <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={onCancel}>
            {t("Cancel")}
          </button>
        ) : (
          <>
            <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={onBack}>
              {t("Back")}
            </button>
            {job.status === "done" ? (
              <button type="button" className="ui-button ui-button--primary ui-button--md" onClick={onOpen}>
                {t("Open in FLOW Explore")}
              </button>
            ) : null}
          </>
        )}
      </footer>
    </>
  );
}

/** Program "Processing" as its own window. */
export function ProcessingApp() {
  return (
    <ToolFrame title="FLOW Process" sub={t("New case from an image – local, no network")}>
      <ProcessingPane />
    </ToolFrame>
  );
}

/** Processing: image → catalog → case file; the case is opened in the viewer. Own program and
 *  area "New case" in FLOW. */
/** Network mode (ADR 0034): queue priority and case node for new cases. */
export interface ProcessingNet {
  /** Show priority selection (run on a node with a queue). */
  priority: boolean;
  /** Possible case nodes for a new case; empty = none (as without network mode). */
  caseNodes: Array<{ id: string; name: string }>;
  /** Name of the node the area runs on; missing = this machine. */
  node?: string | null;
  /** Enrichment as that node is set up (older nodes: missing). */
  enrich?: { active: boolean; after: boolean; cloudHosts: string[] } | null;
  embed?: { active: boolean; after: boolean; cloudHosts: string[] } | null;
}

/** `showJob`: a run started elsewhere (image pipeline, preview) to be shown; `onJobShown` then clears it. */
export function ProcessingPane({ active = true, net, showJob, onJobShown }: { active?: boolean; net?: ProcessingNet; showJob?: number | null; onJobShown?: () => void } = {}) {
  const launcher = useLauncher();
  const [st, setSt] = useState<LauncherStatus | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [image, setImage] = useState("");
  const [outDir, setOutDir] = useState("");
  const [outTouched, setOutTouched] = useState(false);
  // Target (ADR 0033): new case, existing case (each as an exhibit) or a single case file.
  const [target, setTarget] = useState<"new" | "existing" | "single">("new");
  const [fallName, setFallName] = useState("");
  const [fallRef, setFallRef] = useState("");
  const [fallDir, setFallDir] = useState("");
  const [exhibitId, setExhibitId] = useState("");
  const [exhibitName, setExhibitName] = useState("");
  // Further exhibits (a batch): the image above is the first one.
  const [extras, setExtras] = useState<ExtraExhibit[]>([]);
  const [batchId, setBatchId] = useState<string | null>(null);
  const [priority, setPriority] = useState<Priority>("normal");
  const [caseNode, setCaseNode] = useState("");
  const [catalog, setCatalog] = useState("");
  const [platforms, setPlatforms] = useState<Set<string>>(new Set());
  const [md5, setMd5] = useState(true);
  const [sha1, setSha1] = useState(false);
  const [extractMedia, setExtractMedia] = useState(true);
  const [maxMediaMb, setMaxMediaMb] = useState(50);
  const [carve, setCarve] = useState(false);
  const [carveFragments, setCarveFragments] = useState(false);
  const [docPreviews, setDocPreviews] = useState(true);
  // Hash the whole image and compare with the hashes an E01/AFF4 container stores (default off).
  const [verifyStored, setVerifyStored] = useState(false);
  const [ftsFold, setFtsFold] = useState(false);
  const [localPending, setLocalPending] = useState(false);
  // AI enrichment (ADR 0071): only offered when the AI services are switched on in FLOW.
  const [ai, setAi] = useState<AiConfig | null>(null);
  const [enrich, setEnrich] = useState(false);
  const enrichTouched = useRef(false);
  /** The node's own setting is known and counts instead of the one of this computer. */
  const nodeSet = useRef(false);
  // Consent of the new case for cloud services of the enrichment (ADR 0071): given when starting,
  // for the hosts shown at that moment (another computer or setting asks again).
  const [enrichConsent, setEnrichConsent] = useState<string | null>(null);
  // Embeddings for search by meaning (ADR 0080): offered when a service is set up.
  const [embed, setEmbed] = useState(false);
  const embedTouched = useRef(false);
  const nodeEmbedSet = useRef(false);
  const [embedConsent, setEmbedConsent] = useState<string | null>(null);
  useEffect(() => {
    aiApi
      .config()
      .then((c) => {
        setAi(c);
        if (!nodeSet.current) setEnrich(c.settings.enabled && c.settings.afterProcessing);
        if (!nodeEmbedSet.current) setEmbed(c.settings.enabled && c.settings.embeddings.provider === "endpoint" && c.settings.embeddings.afterProcessing);
      })
      .catch(() => setAi(null));
  }, []);
  // The AI services may be changed while the form is open.
  useEffect(() => {
    const on = () =>
      void aiApi
        .config()
        .then(setAi)
        .catch(() => undefined);
    window.addEventListener("flown6-ai-settings", on);
    return () => window.removeEventListener("flown6-ai-settings", on);
  }, []);
  // On a node its own services do the work, not those of this computer.
  const nodeEnrich = net?.node ? net.enrich : undefined;
  nodeSet.current = !!nodeEnrich;
  useEffect(() => {
    if (nodeEnrich && !enrichTouched.current) setEnrich(nodeEnrich.active && nodeEnrich.after);
  }, [!!nodeEnrich]);
  const aiActive = nodeEnrich !== undefined ? !!nodeEnrich?.active : !!ai && ai.settings.enabled && (ai.settings.transcription.provider !== "off" || ai.settings.translation.provider !== "off");
  const nodeEmbed = net?.node ? net.embed : undefined;
  nodeEmbedSet.current = !!nodeEmbed;
  useEffect(() => {
    if (nodeEmbed && !embedTouched.current) setEmbed(nodeEmbed.active && nodeEmbed.after);
  }, [!!nodeEmbed]);
  const embedActive = nodeEmbed !== undefined ? !!nodeEmbed?.active : !!ai && ai.settings.enabled && ai.settings.embeddings.provider === "endpoint";
  const enrichCloud = nodeEnrich !== undefined ? (nodeEnrich?.cloudHosts ?? []) : (ai?.enrichCloudHosts ?? []);
  const embedCloud = nodeEmbed !== undefined ? (nodeEmbed?.cloudHosts ?? []) : (ai?.embedCloudHosts ?? []);
  // Only a person at the computer that sends can approve (ADR 0034): not for a run on a node.
  const embedConsented = !net?.node && embedCloud.length > 0 && embedConsent === embedCloud.join("\n");
  const embedCloudHosts = embedActive && embed && embedConsented ? embedCloud : undefined;
  const nodeApproval = (hosts: string[]) => <p className="reports-hint">{t("Sends content of the case to {hosts}. Only a person at the computer {name} can approve this, with the case open in FLOW Explore there. Until then nothing is sent; the run itself is not affected.", { hosts: hosts.join(", "), name: net?.node ?? "" })}</p>;
  const enrichConsented = !net?.node && enrichCloud.length > 0 && enrichConsent === enrichCloud.join("\n");
  const enrichCloudHosts = aiActive && enrich && enrichConsented ? enrichCloud : undefined;
  const aiUsesNetwork = !!ai && [ai.settings.transcription.provider, ai.settings.translation.provider].some((p) => p === "endpoint" || p === "node");
  // Portable case (ADR 0032): none, additionally (own folder) or portable only (package folder).
  const [portable, setPortable] = useState<"none" | "also" | "only">("none");
  const [portableDir, setPortableDir] = useState("");
  const [portableTouched, setPortableTouched] = useState(false);
  const [portableLimit, setPortableLimit] = useState(0);
  const [portableViewer, setPortableViewer] = useState(true);
  const [portableZip, setPortableZip] = useState(true);
  const [exists, setExists] = useState<string | null>(null);
  // The image is already an exhibit of the chosen case (`same_image`): add again only on request.
  const [sameImage, setSameImage] = useState<string | null>(null);
  // The case to replace was made from a different image (`different_image`): replace only on request.
  const [differentImage, setDifferentImage] = useState<string | null>(null);
  // The image could not be detected (unknown format, damaged): start only on explicit request.
  const [anyway, setAnyway] = useState(false);
  const [busy, setBusy] = useState(false);
  // "portable": folder for the additional portable case.
  const [picker, setPicker] = useState<PickMode | "portable" | null>(null);
  const [job, setJob] = useState<JobState | null>(null);
  const [log, setLog] = useState<string[]>([]);
  const [viewerStarted, setViewerStarted] = useState(false);
  const [detect, setDetect] = useState<Detect>({ status: "idle" });
  const [optionsOpen, setOptionsOpen] = useState(false);
  const [keys, setKeys] = useState<Record<KeyKind, KeyState>>({ keystore: NO_KEY, keychain: NO_KEY });
  const detectSeq = useRef(0);
  const [unlock, setUnlock] = useState<string[]>([]);
  const [unlocking, setUnlocking] = useState(false);
  /** The server no longer knows the run (e.g. restarted): polling ended, "Back" instead of "Cancel". */
  const [stalled, setStalled] = useState(false);
  const following = useRef(0);
  const jobRef = useRef(job);
  jobRef.current = job;
  const mounted = useRef(true);
  useEffect(
    () => () => {
      mounted.current = false;
    },
    []
  );

  // Takes over a running run if none is displayed at response time and none was started since the
  // request (`jobRef` instead of `job`: after "Back", `job` here is still the acknowledged run).
  const reload = (resetCatalog = false) => {
    const before = following.current;
    return launcher
      .status()
      .then((s) => {
        if (!mounted.current) return;
        setSt(s);
        if (resetCatalog || !catalog) setCatalog(s.catalog.path ?? "");
        if (resetCatalog || platforms.size === 0) setPlatforms(new Set((s.catalog.platforms ?? []).map((p) => p.id)));
        // The latest one: a run started just now is what the person is waiting for.
        if (s.running.length && !jobRef.current && before === following.current) void follow(Math.max(...s.running));
      })
      .catch((e: Error) => setErr(e.message));
  };

  // Visible again (FLOW): take over a running run, e.g. from the image pipeline.
  useEffect(() => {
    if (active && st && !job) void reload();
  }, [active]);

  useEffect(() => {
    void reload(true);
  }, []);

  // A run started from FLOW Acquire: exactly that one, not whichever else is running. After the
  // two effects above, so that their answer no longer takes over another run.
  useEffect(() => {
    if (!showJob) return;
    setBatchId(null);
    setLog([]);
    setErr(null);
    setViewerStarted(false);
    void follow(showJob);
    onJobShown?.();
  }, [showJob]);

  // An answer of the server about the destination ("already exists …") belongs to the input it was
  // given for: with another destination, "Replace" would replace a case nobody was asked about.
  useEffect(() => {
    setExists(null);
    setSameImage(null);
    setDifferentImage(null);
  }, [image, outDir, fallDir, target, portable, fallName, extras.map((x) => x.image).join("\n")]);

  // Typed keys are dropped: the image is detected again without them.
  const [redetect, setRedetect] = useState(0);
  useForget(() => {
    if (unlock.length || unlocking) setRedetect((n) => n + 1);
  });

  // Detect the image (debounced, because the field reports on every keystroke); older responses expire.
  useEffect(() => {
    const p = image.trim();
    const seq = ++detectSeq.current;
    setUnlock([]);
    // At once, not only after the debounce: otherwise Start would still judge by the previous
    // image's result (lock, key files) for 400 ms.
    setDetect(p ? { status: "running" } : { status: "idle" });
    setAnyway(false);
    if (!p) return;
    const ac = new AbortController();
    const timer = window.setTimeout(() => {
      launcher
        .detect(p, undefined, ac.signal)
        .then((result) => {
          if (seq !== detectSeq.current) return;
          setDetect({ status: "done", result });
          setKeys((prev) => suggestKeys(prev, result.keyFiles));
        })
        .catch((e: Error) => {
          if (seq === detectSeq.current) setDetect({ status: "error", error: e.message, missing: e instanceof LauncherError && e.code === "not_found" });
        });
    }, 400);
    return () => {
      window.clearTimeout(timer);
      // Another image: the server stops opening this one.
      ac.abort();
    };
  }, [image, redetect]);

  // A catalog typed or chosen in the field: read its platforms (debounced). Without this the platform
  // list stayed that of the default catalog – empty if there is none, so the run could never start.
  const [catalogErr, setCatalogErr] = useState<string | null>(null);
  useEffect(() => {
    const path = catalog.trim();
    setCatalogErr(null);
    if (!st || !path || path === st.catalog.path) return;
    let alive = true;
    const timer = window.setTimeout(() => {
      void launcher
        .status(path)
        .then((s) => {
          if (!alive || !mounted.current) return;
          setSt((prev) => (prev ? { ...prev, catalog: s.catalog } : s));
          const ids = (s.catalog.platforms ?? []).map((p) => p.id);
          setPlatforms((prev) => {
            const kept = [...prev].filter((p) => ids.includes(p));
            return new Set(kept.length ? kept : ids);
          });
        })
        // Shown at the field: otherwise the run would only fail at Start.
        .catch((e: Error) => alive && mounted.current && setCatalogErr(e.message));
    }, 400);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [catalog, st?.catalog.path]);

  // Preselect platforms from the detected system; without detection all.
  const detected = detect.status === "done" ? detect.result : null;
  useEffect(() => {
    const ids = (st?.catalog.platforms ?? []).map((p) => p.id);
    if (!detected || !ids.length) return;
    const hit = detected.systems.map((s) => s.platform).filter((p) => ids.includes(p));
    setPlatforms(new Set(hit.length ? hit : ids));
  }, [detected, st?.catalog.path]);

  // Follow the run: status and new log lines every 400 ms.
  // If the server does not answer (connection), keep asking; if it reports an error, polling ends
  // and the display gets the way back. Also ends when the view is closed.
  const paused = usePaused();
  const follow = async (id: number) => {
    // Only the latest poll counts: a start while `reload` is taking over a running run
    // would otherwise yield two loops that overwrite the display alternately.
    const token = ++following.current;
    const stale = () => !mounted.current || token !== following.current;
    let since = 0;
    let lines: string[] = [];
    let failing = false;
    setStalled(false);
    await poll<JobState>({
      live: () => !stale(),
      paused,
      fetch: () => launcher.job(id, since),
      onData: (j) => {
        if (failing) {
          failing = false;
          setErr(null);
        }
        if (since === 0) setBusy(false);
        since = j.next;
        if (j.log.length) {
          lines = [...lines, ...j.log].slice(-5000);
          setLog(lines);
        }
        // A run of a batch (e.g. taken over after switching areas): show the whole batch.
        if (j.batch) {
          setJob(null);
          setLog([]);
          setBatchId(j.batch);
          return false;
        }
        setJob(j);
        if (j.status !== "running" && j.status !== "queued") return false;
      },
      onError: (e, gone) => {
        setBusy(false);
        setErr((e as Error).message);
        if (gone) setStalled(true);
        else failing = true;
      },
      // Window in the background: poll less often (the run continues on the server).
      interval: 400,
      hiddenInterval: 2000,
      retry: 2000
    });
  };

  const chooseImage = (p: string) => {
    setImage(p);
    if (st && !outTouched) setOutDir(suggestDir(st, p));
  };

  // Desktop: a second start of the program with `--image` hands the image to this window.
  useEffect(() => {
    const on = (e: Event) => {
      const p = (e as CustomEvent<{ image?: string | null }>).detail?.image;
      if (p && !job) chooseImage(p);
    };
    window.addEventListener("flown6-handover", on);
    return () => window.removeEventListener("flown6-handover", on);
  });

  const start = async (overwrite = false, allowSameImage = false, replaceDifferentImage = false) => {
    setErr(null);
    setExists(null);
    setSameImage(null);
    setDifferentImage(null);
    setBusy(true);
    try {
      const keyFiles = neededKeys.filter(({ kind }) => !keys[kind].skip && keys[kind].path.trim()).map(({ kind }) => ({ kind, path: keys[kind].path.trim() }));
      // "Portable only": the case is created in a subfolder of the package folder.
      const dir = only ? caseInPackage : outDir.trim();
      const fall =
        target === "single"
          ? undefined
          : target === "new"
            ? { dir, create: true, name: fallName.trim() || baseName(outDir.trim()), reference: fallRef.trim() || undefined, exhibitId: exhibitId.trim() || undefined, exhibitName: exhibitName.trim() || baseName(image.trim()), caseNode: net?.caseNodes.find((n) => n.id === caseNode) }
            : { dir: fallDir.trim(), create: false, exhibitId: exhibitId.trim() || undefined, exhibitName: exhibitName.trim() || baseName(image.trim()), allowSameImage: allowSameImage || undefined };
      const portableTarget = portableMode === "none" ? undefined : { mode: portableMode, dir: only ? outDir.trim() : portableTargetDir.trim(), maxMediaMb: only ? undefined : portableLimit, viewer: portableViewer, mediaZip: portableZip };
      if (batch && fall) {
        const available = allPlatforms.map((p) => p.id);
        const first = { image: image.trim(), exhibitId: fall.exhibitId, exhibitName: fall.exhibitName, unlock, keyFiles, platforms: [...platforms] };
        const r = await launcher.runBatch({
          fall: { dir: fall.dir, create: fall.create, name: fall.name, reference: fall.reference, caseNode: fall.caseNode, allowSameImage: allowSameImage || undefined },
          exhibits: [first, ...extras.map((x) => toBatchExhibit(x, extraPlatforms(x, available, [...platforms]).ids))],
          catalog: catalog.trim() || undefined,
          platforms: [...platforms],
          hashes: ["sha256", ...(md5 ? (["md5"] as const) : []), ...(sha1 ? (["sha1"] as const) : [])],
          extractMedia,
          maxMediaMb,
          carve: carveOn,
          carveFragments: carveOn && carveFragments,
          docPreviews,
          verifyStoredHashes: verifyStored || undefined,
          ftsFold,
          localPending,
          priority: net?.priority ? priority : undefined,
          enrich: aiActive ? enrich : false, enrichCloudHosts, embed: embedActive ? embed : false, embedCloudHosts
        });
        setLog([]);
        setBatchId(r.batch);
        setBusy(false);
        return;
      }
      const r = await launcher.run({ fall, image: image.trim(), outDir: dir, catalog: catalog.trim() || undefined, platforms: [...platforms], hashes: ["sha256", ...(md5 ? (["md5"] as const) : []), ...(sha1 ? (["sha1"] as const) : [])], extractMedia: extractMedia || only, maxMediaMb, carve: carveOn, carveFragments: carveOn && carveFragments, docPreviews, verifyStoredHashes: verifyStored || undefined, ftsFold, localPending, overwrite, replaceDifferentImage: replaceDifferentImage || undefined, keyFiles, unlock, portable: portableTarget, priority: net?.priority ? priority : undefined, enrich: aiActive ? enrich : false, enrichCloudHosts, embed: embedActive ? embed : false, embedCloudHosts });
      setLog([]);
      // Stay blocked until the run is displayed (`follow` releases): no second start in between.
      void follow(r.id);
    } catch (e) {
      if (e instanceof LauncherError && e.code === "exists") setExists(e.message);
      else if (e instanceof LauncherError && e.code === "same_image") setSameImage(e.message);
      else if (e instanceof LauncherError && e.code === "different_image") setDifferentImage(e.message);
      else setErr((e as Error).message);
      setBusy(false);
    }
  };

  const open = async (path: string, img?: string | null) => {
    setErr(null);
    setBusy(true);
    try {
      const r = await openViewerConfirmed(launcher, path, img, baseName(path.replace(/[\\/]case\.db$/, "")));
      if (r) setViewerStarted(true);
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const cat = st?.catalog;
  const allPlatforms = cat?.platforms ?? [];
  const detectedIds = new Set(detected?.systems.map((s) => s.platform) ?? []);
  // Require a key file if an Android or iOS extraction was detected (not for backups).
  const neededKeys = detected && !BACKUP_KINDS.has(detected.kind) ? KEY_KINDS.filter((k) => detectedIds.has(k.platform)) : [];
  const keysMissing = neededKeys.filter(({ kind }) => !keys[kind].skip && !keys[kind].path.trim());
  // Only expand options if something is missing there (catalog error, no platform).
  const optionsNeeded = Boolean(cat?.error) || (st !== null && platforms.size === 0);
  // Several exhibits at once (not for a single case file).
  const batch = target !== "single" && extras.length > 0;
  // Carving only searches the unallocated space of disk images: off for logical extractions only.
  const carveDetects = [detect, ...(batch ? extras.map((x) => x.detect) : [])];
  const carveApplies = carveDetects.some((d) => d.status !== "done" || d.result.carvable !== false);
  const carveOn = carve && carveApplies;
  // "Portable only" is not possible when adding to an existing case; with several exhibits the
  // portable case is created afterwards from the case list.
  const portableMode = batch ? "none" : portable === "only" && target === "existing" ? "none" : portable;
  const only = portableMode === "only";
  const sep = st?.sep ?? "/";
  // With "portable only" the folder field is the package folder; the case lies inside it.
  const caseFolder = (target === "new" ? fallName.trim() : "") || baseName(outDir.trim());
  const caseInPackage = outDir.trim() ? `${outDir.trim().replace(/[\\/]+$/, "")}${sep}${caseFolder}` : "";
  const resultDir = target === "existing" ? fallDir.trim() : outDir.trim();
  const suggestedPortable = resultDir ? `${resultDir.replace(/[\\/]+$/, "")}-portable` : "";
  const portableTargetDir = portableTouched ? portableDir : suggestedPortable;
  const targetReady = target === "existing" ? fallDir.trim() : outDir.trim();
  const portableReady = portableMode !== "also" || !!portableTargetDir.trim();
  // "Open existing case": for a case the case folder, otherwise the case file in the target folder
  // (with "portable only" both lie one level deeper in the package folder).
  const existingDir = target === "existing" ? fallDir.trim() : only ? caseInPackage : outDir.trim();
  const existingCase = target === "single" ? `${existingDir}${sep}case.db` : existingDir;
  // A folder as image (extracted FFS, backup): the result must not lie inside it – the run
  // would otherwise read its own output.
  const outInImage = [resultDir, portableMode === "also" ? portableTargetDir : ""].some((d) => pathInside(d, image, sep));
  // Further exhibits: each needs its image detected and its keys; the IDs must differ.
  const extraProblem = batch ? (extras.map((x) => extraMissing(x, anyway)).find(Boolean) ?? (pathInsideAny(resultDir, extras.map((x) => x.image), sep) ? t("The target folder is inside the image folder. Please choose a folder outside the image.") : null) ?? duplicateIds([exhibitId, ...extras.map((x) => x.exhibitId)]) ?? duplicateImages([image, ...extras.map((x) => x.image)], sep)) : null;
  // Detection failed: "not found" never starts; an unreadable or unknown format only on explicit
  // request (a damaged container can still be searched by carving, the case may stay empty).
  const detectError = detect.status === "error" ? detect.error : null;
  const imageMissing = detect.status === "error" && !!detect.missing;
  const detectBlocks = detectError !== null && (imageMissing || !anyway);
  // "Process anyway" also for further exhibits whose image could not be detected.
  const anywayOffered = (detectError !== null && !imageMissing) || (batch && extras.some((x) => x.detect.status === "error" && !x.detect.missing));
  const ready = !outInImage && image.trim() && targetReady && portableReady && (catalog.trim() || cat?.path) && platforms.size > 0 && detect.status !== "running" && !detectBlocks && !keysMissing.length && !detected?.locked && !extraProblem;
  const chosenCount = allPlatforms.filter((p) => platforms.has(p.id)).reduce((s, p) => s + p.count, 0);

  useEffect(() => {
    if (optionsNeeded) setOptionsOpen(true);
  }, [optionsNeeded]);

  return (
    <>
            <section className="reports-builder wb-launch__pane wb-lean tl">
              {batchId ? (
                <BatchProgress
                  id={batchId}
                  busy={busy}
                  openErr={err}
                  viewerStarted={viewerStarted}
                  onOpen={(fall) => void open(fall)}
                  onBack={() => {
                    setBatchId(null);
                    setExtras([]);
                    setErr(null);
                    setViewerStarted(false);
                    void reload();
                  }}
                />
              ) : job ? (
                <RunProgress
                  job={job}
                  log={log}
                  err={err}
                  stalled={stalled}
                  viewerStarted={viewerStarted}
                  onCancel={() => void launcher.cancel(job.id).catch((e: Error) => setErr(e.message))}
                  onOpen={() => void open(job.summary?.fall?.dir ?? job.case, job.image)}
                  onReveal={(p) => void launcher.reveal(p).catch((e: Error) => setErr(e.message))}
                  onBack={() => {
                    setJob(null);
                    setLog([]);
                    setErr(null);
                    setStalled(false);
                    setViewerStarted(false);
                    jobRef.current = null;
                    void reload();
                  }}
                />
              ) : (
                <>
                  <div className="reports-builder__scroll">
                    <Step n={1} done={!!image.trim() && detect.status === "done" && !detect.result.locked} title={t("Image")}>
                      <PathField label={t("Image")} value={image} placeholder={t("E01, FFS as tar/zip, raw/dd, AFF4, VMDK/VHD(X)/QCOW2, iTunes or adb backup, folder")} onChange={chooseImage} onBrowse={() => setPicker("image")} />
                      <DetectInfo detect={detect} />
                      {anywayOffered ? (
                        <label className="reports-check" title={t("Damaged or unknown images: carving can still search the raw content; without it the case may stay empty.")}>
                          <input type="checkbox" checked={anyway} onChange={(e) => setAnyway(e.currentTarget.checked)} />
                          {t("Process anyway")}
                        </label>
                      ) : null}
                    </Step>
                    {detected?.encrypted?.length ? (
                      <Step title={t("Encryption")}>
                        {detected.locked ? <p className="reports-hint wb-hint--warn">{t("The image is encrypted. With a password, recovery key or key it is decrypted while reading.")}</p> : null}
                        <UnlockPanel
                          key={detected.image}
                          volumes={detected.encrypted}
                          checking={unlocking}
                          onUnlock={(specs) => {
                            const p = image.trim();
                            const seq = ++detectSeq.current;
                            setUnlocking(true);
                            launcher
                              .detect(p, specs)
                              .then((result) => {
                                if (seq !== detectSeq.current) return;
                                setDetect({ status: "done", result });
                                setUnlock(specs);
                              })
                              .catch((e: Error) => {
                                if (seq === detectSeq.current) setErr(e.message);
                              })
                              .finally(() => setUnlocking(false));
                          }}
                        />
                      </Step>
                    ) : null}
                    {neededKeys.map(({ kind, platform }) => {
                      const k = keys[kind];
                      const label = kind === "keystore" ? t("Keystore (Android)") : t("Keychain (iOS)");
                      return (
                        <Step key={kind} title={label} done={!!k.path.trim()}>
                          <PathField
                            label={label}
                            value={k.path}
                            disabled={k.skip}
                            placeholder={kind === "keystore" ? t("Keystore file from the same extraction") : t("Keychain file from the same extraction (e.g. keychain.plist)")}
                            onChange={(v) => setKeys({ ...keys, [kind]: { path: v, auto: false, skip: false } })}
                            onBrowse={() => setPicker(kind)}
                          />
                          {k.path ? null : (
                            <>
                              {k.skip ? null : <p className="reports-hint wb-hint--warn">{t("No matching file was found in the image's folder. Please choose the file from the same {platform} extraction.", { platform: PLATFORM_LABELS[platform] })}</p>}
                              <label className="reports-check">
                                <input type="checkbox" checked={k.skip} onChange={(e) => setKeys({ ...keys, [kind]: { ...k, skip: e.currentTarget.checked } })} />
                                {kind === "keystore" ? t("Continue without keystore") : t("Continue without keychain")}
                              </label>
                            </>
                          )}
                        </Step>
                      );
                    })}
                    <Step n={2} done={!!targetReady} title={t("Case")}>
                      <div className="reports-options__checks" role="radiogroup" aria-label={t("Destination")}>
                        <label className="reports-check" title={t("Creates a case folder; the image becomes its first exhibit. More exhibits can be added later.")}>
                          <input type="radio" name="wb-target" checked={target === "new"} onChange={() => setTarget("new")} />
                          {t("New case")}
                        </label>
                        <label className="reports-check" title={t("The image becomes another exhibit of an existing case.")}>
                          <input type="radio" name="wb-target" checked={target === "existing"} onChange={() => setTarget("existing")} />
                          {t("Add to case")}
                        </label>
                        <label className="reports-check" title={t("Just one case file in a folder, without a case (as before).")}>
                          <input type="radio" name="wb-target" checked={target === "single"} onChange={() => setTarget("single")} />
                          {t("Single case file")}
                        </label>
                      </div>
                      {target === "existing" ? (
                        <PathField label={t("Case")} value={fallDir} placeholder={t("Case folder with fall.json")} onChange={setFallDir} onBrowse={() => setPicker("fall")} />
                      ) : (
                        <PathField
                          label={only ? t("Package folder (new or empty)") : t("Case folder")}
                          value={outDir}
                          placeholder={st ? `${st.defaultCaseDir}${st.sep}…` : ""}
                          onChange={(v) => {
                            setOutTouched(true);
                            setOutDir(v);
                          }}
                          onBrowse={() => setPicker("dir")}
                        />
                      )}
                      {target === "new" ? (
                        <div className="wb-row">
                          <label className="wb-field wb-field--inline">
                            <span className="wb-field__label">{t("Case name")}</span>
                            <input className="wb-input" placeholder={outDir.trim() ? baseName(outDir.trim()) : t("Case name")} value={fallName} onInput={(e) => setFallName((e.target as HTMLInputElement).value)} />
                          </label>
                          <label className="wb-field wb-field--inline">
                            <span className="wb-field__label">{t("Case reference")}</span>
                            <input className="wb-input" placeholder={t("Case reference (optional)")} value={fallRef} onInput={(e) => setFallRef((e.target as HTMLInputElement).value)} />
                          </label>
                        </div>
                      ) : null}
                      {target === "new" && net?.caseNodes.length ? (
                        <div className="wb-row">
                          <label className="wb-inline-label">
                            {t("Case node")}
                            <select className="wb-input" value={caseNode} onChange={(e) => setCaseNode((e.target as HTMLSelectElement).value)} title={t("Computer that alone maintains this case's index and notes; the case folder must be on a share.")}>
                              <option value="">{t("none (as without network mode)")}</option>
                              {net.caseNodes.map((n) => (
                                <option key={n.id} value={n.id}>
                                  {n.name}
                                </option>
                              ))}
                            </select>
                          </label>
                        </div>
                      ) : null}
                      {only && caseInPackage ? <span className="reports-hint">{t("The case is created in {path}; FLOW Explore and checksums are placed next to it.", { path: caseInPackage })}</span> : null}
                      {target !== "single" ? (
                        <div className="wb-row">
                          <label className="wb-field wb-field--inline wb-field--short">
                            <span className="wb-field__label">{t("Exhibit ID")}</span>
                            <input className="wb-input" title={t("Short ID, e.g. A1; appears as a folder in the file view and cannot be changed later.")} placeholder={t("ID (A1 …)")} value={exhibitId} onInput={(e) => setExhibitId((e.target as HTMLInputElement).value)} />
                          </label>
                          <label className="wb-field wb-field--inline">
                            <span className="wb-field__label">{t("Exhibit name")}</span>
                            <input className="wb-input" placeholder={image.trim() ? baseName(image.trim()) : t("Name, e.g. suspect's iPhone")} value={exhibitName} onInput={(e) => setExhibitName((e.target as HTMLInputElement).value)} />
                          </label>
                        </div>
                      ) : null}
                      {target !== "single" && st ? <MoreExhibits extras={extras} setExtras={setExtras} roots={st.roots} available={allPlatforms.map((p) => p.id)} fallback={[...platforms]} /> : null}
                    </Step>
                    <Step title={t("Hand over")}>
                      <div className="reports-options__checks" role="radiogroup" aria-label={t("Portable case")}>
                        <label className="reports-check">
                          <input type="radio" name="wb-portable" checked={portableMode === "none"} onChange={() => setPortable("none")} />
                          {t("No portable case")}
                        </label>
                        <label className="reports-check" title={batch ? t("With several exhibits: afterwards via “Hand over …” in the case list.") : t("After the run, additionally a package with the case, all media and FLOW Explore in a separate folder; the working case remains.")}>
                          <input type="radio" name="wb-portable" checked={portableMode === "also"} disabled={batch} onChange={() => setPortable("also")} />
                          {t("Also a portable case")}
                        </label>
                        <label className="reports-check" title={batch ? t("With several exhibits: afterwards via “Hand over …” in the case list.") : target === "existing" ? t("Not when adding to an existing case.") : t("The case is created directly in the package folder, with all media; FLOW Explore and checksums are added. No second folder.")}>
                          <input
                            type="radio"
                            name="wb-portable"
                            checked={only}
                            disabled={target === "existing" || batch}
                            onChange={() => {
                              setPortable("only");
                              // A portable case should work without the image: all media.
                              setMaxMediaMb(0);
                            }}
                          />
                          {t("Portable case only")}
                        </label>
                      </div>
                      {portableMode === "also" ? (
                        <>
                          <PathField
                            label={t("Folder for the portable case (new or empty)")}
                            value={portableTargetDir}
                            onChange={(v) => {
                              setPortableTouched(true);
                              setPortableDir(v);
                            }}
                            onBrowse={() => setPicker("portable")}
                          />
                          <select className="wb-input" aria-label={t("Media in the portable case")} value={String(portableLimit)} onChange={(e) => setPortableLimit(Number(e.currentTarget.value))}>
                            <option value="0">{t("all media")}</option>
                            <option value="1024">{t("up to {size} per file", { size: "1 GB" })}</option>
                            <option value="200">{t("up to {size} per file", { size: "200 MB" })}</option>
                            <option value="50">{t("up to {size} per file", { size: "50 MB" })}</option>
                          </select>
                        </>
                      ) : null}
                      {batch ? <span className="reports-hint">{t("With several exhibits the portable case is created afterwards: “Hand over …” in the case list.")}</span> : null}
                      {only ? <span className="reports-hint">{t("The folder under “Case” becomes the package folder. Media always go into the case; the per-file limit is under Options (suggested: no limit).")}</span> : null}
                      {portableMode !== "none" ? (
                        <label className="reports-check">
                          <input type="checkbox" checked={portableViewer} onChange={(e) => setPortableViewer(e.currentTarget.checked)} />
                          {t("Include FLOW Explore (opens the case on start)")}
                        </label>
                      ) : null}
                      {portableMode !== "none" ? (
                        <label className="reports-check" title={t("One file instead of one per media item: much faster to copy and move. The viewer reads directly from the ZIP.")}>
                          <input type="checkbox" checked={portableZip} onChange={(e) => setPortableZip(e.currentTarget.checked)} />
                          {t("Media as a single ZIP file (uncompressed)")}
                        </label>
                      ) : null}
                    </Step>
                    <details className="wb-more" open={optionsOpen} onToggle={(e) => setOptionsOpen((e.currentTarget as HTMLDetailsElement).open)}>
                      <summary>
                        {t("Options")}
                        <span className="reports-hint">
                          {" · "}
                          {[allPlatforms.filter((p) => platforms.has(p.id)).map((p) => PLATFORM_LABELS[p.id] ?? p.id).join(", ") || "–", ["SHA-256", md5 ? "MD5" : null, sha1 ? "SHA-1" : null].filter(Boolean).join("/"), extractMedia ? t("copy media") : null, carveOn ? (carveFragments ? t("carving with fragments") : t("Carving")) : null]
                            .filter(Boolean)
                            .join(" · ")}
                        </span>
                      </summary>
                      <Field label={t("Catalog")}>
                        <PathField label={t("Catalog")} value={catalog} placeholder={t("Catalog directory (catalog/)")} onChange={setCatalog} onBrowse={() => setPicker("catalog")} />
                        {cat?.error ? <p className="wb-error">{ts(cat.error)}</p> : null}
                        {catalogErr ? <p className="wb-error">{catalogErr}</p> : null}
                      </Field>
                      <Field label={t("Platforms")}>
                        <div className="reports-options__checks" role="group" aria-label={t("Platforms")}>
                          {allPlatforms.map((p) => (
                            <label key={p.id} className="reports-check">
                              <input
                                type="checkbox"
                                checked={platforms.has(p.id)}
                                onChange={(e) => {
                                  const n = new Set(platforms);
                                  if (e.currentTarget.checked) n.add(p.id);
                                  else n.delete(p.id);
                                  setPlatforms(n);
                                }}
                              />
                              {PLATFORM_LABELS[p.id] ?? p.id} <span className="reports-tag__count">{p.count}</span>
                            </label>
                          ))}
                        </div>
                      </Field>
                      <Field label={t("Hash algorithms per file")}>
                        <div className="reports-options__checks">
                          <label className="reports-check">
                            <input type="checkbox" checked disabled /> SHA-256
                          </label>
                          <label className="reports-check">
                            <input type="checkbox" checked={md5} onChange={(e) => setMd5(e.currentTarget.checked)} /> MD5
                          </label>
                          <label className="reports-check">
                            <input type="checkbox" checked={sha1} onChange={(e) => setSha1(e.currentTarget.checked)} /> SHA-1
                          </label>
                        </div>
                      </Field>
                      <label className="reports-check" title={t("Images, videos and attachments, byte-identical; otherwise FLOW Explore shows thumbnails only.")}>
                        <input type="checkbox" checked={extractMedia || only} disabled={only} onChange={(e) => setExtractMedia(e.currentTarget.checked)} />
                        {t("Copy media into the case folder")}
                      </label>
                      {extractMedia || only ? (
                        <Field label={t("Largest media file")}>
                          <select className="wb-input" aria-label={t("Largest media file")} title={t("FLOW Explore reads larger media from the image as long as it is reachable. Without a limit the case folder needs correspondingly more space.")} value={String(maxMediaMb)} onChange={(e) => setMaxMediaMb(Number(e.currentTarget.value))}>
                            <option value="50">50 MB</option>
                            <option value="200">200 MB</option>
                            <option value="1024">1 GB</option>
                            <option value="0">{t("no limit (all media)")}</option>
                          </select>
                        </Field>
                      ) : null}
                      <label className="reports-check" title={t("Renders the first page of every PDF during the run and takes over the previews embedded in Office and OpenDocument files. Without this option FLOW Explore shows a tile with the file type for documents.")}>
                        <input type="checkbox" checked={docPreviews} onChange={(e) => setDocPreviews(e.currentTarget.checked)} />
                        {t("Thumbnails for documents (first page)")}
                      </label>
                      <label className="reports-check" title={t("Hashes the whole image once more and compares the result with the hashes the acquisition stored in the E01 or AFF4 container. Takes about as long as reading the image; the result is in the run report. Other image formats store no hashes.")}>
                        <input type="checkbox" checked={verifyStored} onChange={(e) => setVerifyStored(e.currentTarget.checked)} />
                        {t("Verify the hashes stored in the image (E01/AFF4)")}
                      </label>
                      <label className="reports-check" title={t("The full-text search then finds Grüße, Grüsse and Gruesse with any of the three spellings (ß and ss, ä and ae, ö and oe, ü and ue). The index becomes slightly larger; other SQLite programs cannot read the full-text table of such a case file. In a case with several exhibits the setting applies to the whole case.")}>
                        <input type="checkbox" checked={ftsFold} onChange={(e) => setFtsFold(e.currentTarget.checked)} />
                        {t("Full-text search: German spelling variants (ß/ss, ä/ae …)")}
                      </label>
                      <label className="reports-check" title={t("Description files that FLOW Identify wrote for a case are used once they are verified on the device. With this option also those that are validated but not yet verified. Files changed since they were registered are never used.")}>
                        <input type="checkbox" checked={localPending} onChange={(e) => setLocalPending(e.currentTarget.checked)} />
                        {t("Also use local description files not yet verified")}
                      </label>
                      {aiActive ? (
                        <label className="reports-check" title={t("After the run: transcribe voice messages and recordings and translate chat texts with the AI services set up in FLOW (Settings › AI services …). Results go into the sidecar; the case file stays unchanged.")}>
                          <input type="checkbox" checked={enrich} onChange={(e) => {
                            enrichTouched.current = true;
                            setEnrich(e.currentTarget.checked);
                          }} />
                          {t("Transcribe voice messages and translate texts (AI)")}
                        </label>
                      ) : null}
                      {aiActive && enrich && enrichCloud.length && net?.node ? nodeApproval(enrichCloud) : aiActive && enrich && enrichCloud.length ? (
                        <label className="reports-check" title={t("The enrichment sends voice messages and texts of this case to a service outside your network. Each case needs its own approval; it is recorded with your name in the activity log of the case. Without it the enrichment of this case is refused.")}>
                          <input type="checkbox" checked={enrichConsented} onChange={(e) => setEnrichConsent(e.currentTarget.checked ? enrichCloud.join("\n") : null)} />
                          {t("Approve sending the content of this case to {hosts}", { hosts: enrichCloud.join(", ") })}
                        </label>
                      ) : null}
                      {embedActive ? (
                        <label className="reports-check" title={t("After the run: turn the texts of the records and the thumbnails of the images into vectors with the embedding service set up in FLOW (Settings › AI services …). They make search by meaning and “similar content” possible in FLOW Explore. They are stored next to the case (case.vectors); the case file stays unchanged. For large cases this takes long; it can be continued later with flowN6 embed.")}>
                          <input type="checkbox" checked={embed} onChange={(e) => {
                            embedTouched.current = true;
                            setEmbed(e.currentTarget.checked);
                          }} />
                          {t("Create embeddings for search by meaning (AI)")}
                        </label>
                      ) : null}
                      {embedActive && embed && embedCloud.length && net?.node ? nodeApproval(embedCloud) : embedActive && embed && embedCloud.length ? (
                        <label className="reports-check" title={t("Search by meaning sends the texts and preview images of this case to a service outside your network. Each case needs its own approval; it is recorded with your name in the activity log of the case. Without it no embeddings are created.")}>
                          <input type="checkbox" checked={embedConsented} onChange={(e) => setEmbedConsent(e.currentTarget.checked ? embedCloud.join("\n") : null)} />
                          {t("Approve sending texts and preview images of this case to {hosts}", { hosts: embedCloud.join(", ") })}
                        </label>
                      ) : null}
                      <Field label={t("Carving")}>
                        <div className="reports-options__checks">
                          <label className="reports-check" title={t("Searches the unallocated space of disk images for pictures, videos, documents, archives and SQLite databases whose directory entry no longer exists. Finds have no name and no timestamps. Makes the run longer.")}>
                            <input type="checkbox" checked={carveOn} disabled={!carveApplies} onChange={(e) => setCarve(e.currentTarget.checked)} />
                            {t("Search unallocated space for files")}
                          </label>
                          <label className="reports-check" title={t("Without this option only files whose end follows from the file structure and which therefore probably open completely. With it also files of which only the beginning was found.")}>
                            <input type="checkbox" checked={carveOn && carveFragments} disabled={!carveOn} onChange={(e) => setCarveFragments(e.currentTarget.checked)} />
                            {t("Include fragments (incomplete files)")}
                          </label>
                          {carveApplies ? null : <p className="reports-hint">{t("Only for disk images – a logical extraction (file system archive, folder, backup) has no unallocated space.")}</p>}
                        </div>
                      </Field>
                    </details>
                    {sameImage ? (
                      <div className="wb-notice" role="alert">
                        <p>{ts(sameImage)}</p>
                        <div className="wb-notice__actions">
                          <button type="button" className="ui-button ui-button--md wb-button-secondary" disabled={busy} onClick={() => setSameImage(null)}>
                            {t("Cancel")}
                          </button>
                          <button type="button" className="ui-button ui-button--md wb-button-danger" disabled={busy} onClick={() => void start(false, true)}>
                            {t("Add anyway")}
                          </button>
                        </div>
                      </div>
                    ) : null}
                    {differentImage ? (
                      <div className="wb-notice" role="alert">
                        <p>
                          <strong>{t("Replace with a different image – keep tags and comments?")}</strong>
                        </p>
                        <p>{ts(differentImage)}</p>
                        <div className="wb-notice__actions">
                          <button type="button" className="ui-button ui-button--md wb-button-secondary" disabled={busy} onClick={() => setDifferentImage(null)}>
                            {t("Cancel")}
                          </button>
                          <button type="button" className="ui-button ui-button--md wb-button-danger" disabled={busy} onClick={() => void start(true, false, true)}>
                            {t("Replace and keep tags and comments")}
                          </button>
                        </div>
                      </div>
                    ) : null}
                    {exists ? (
                      <div className="wb-notice" role="alert">
                        <p>{exists}</p>
                        <div className="wb-notice__actions">
                          <button type="button" className="ui-button ui-button--md wb-button-secondary" disabled={busy} onClick={() => void open(existingCase, image)}>
                            {t("Open existing case")}
                          </button>
                          <button type="button" className="ui-button ui-button--md wb-button-danger" disabled={busy} onClick={() => void start(true)}>
                            {t("Replace (notes are kept)")}
                          </button>
                        </div>
                      </div>
                    ) : null}
                    {viewerStarted ? <p className="reports-hint" role="status">{t("FLOW Explore has been started.")}</p> : null}
                    {outInImage ? <p className="wb-error">{t("The target folder is inside the image folder. Please choose a folder outside the image.")}</p> : null}
                    {err ? <p className="wb-error">{err}</p> : null}
                  </div>
                  <footer className="reports-builder__footer">
                    <Side
                      title={sideTitle()}
                      rows={[
                        { label: t("Image"), value: image.trim() || "–", mono: true },
                        target === "single"
                          ? { label: t("Case"), value: outDir.trim() ? `${only ? caseInPackage : outDir.trim()}${sep}case.db` : "–", mono: true }
                          : { label: t("Case"), value: (target === "new" ? outDir : fallDir).trim() ? `${target === "new" ? (only ? caseInPackage : outDir.trim()) : fallDir.trim()} · ${exhibitId.trim() || t("next exhibit")}` : "–", mono: true },
                        ...(batch ? [{ label: t("Exhibits"), value: tn(extras.length + 1, "1 exhibit", "{n} exhibits, one after another", { n: String(extras.length + 1) }) }] : []),
                        { label: t("Portable case"), value: portableMode === "none" ? t("none") : only ? t("portable only in {path}", { path: outDir.trim() || "–" }) : t("additionally in {path}", { path: portableTargetDir.trim() || "–" }), mono: portableMode !== "none" },
                        { label: t("Platforms"), value: allPlatforms.filter((p) => platforms.has(p.id)).map((p) => PLATFORM_LABELS[p.id] ?? p.id).join(", ") || "–" },
                        { label: t("Hashes"), value: ["SHA-256", md5 ? "MD5" : null, sha1 ? "SHA-1" : null].filter(Boolean).join(", ") },
                        { label: t("Media"), value: extractMedia || only ? (maxMediaMb ? t("copy into the case folder (up to {size} per file)", { size: maxMediaMb >= 1024 ? `${maxMediaMb / 1024} GB` : `${maxMediaMb} MB` }) : t("copy all into the case folder")) : t("thumbnails only") },
                        { label: t("Carving"), value: !carveOn ? t("off") : carveFragments ? t("complete files and fragments") : t("complete files only") },
                        { label: t("Document preview"), value: docPreviews ? t("first page") : t("off") },
                        ...(verifyStored ? [{ label: t("Stored image hashes"), value: t("verified after reading") }] : []),
                        { label: t("Spelling variants"), value: ftsFold ? "ß/ss, ä/ae, ö/oe, ü/ue" : t("off") },
                        ...(aiActive ? [{ label: t("AI enrichment"), value: enrich ? t("transcription and translation after the run") : t("off") }] : []),
                        ...(embedActive ? [{ label: t("Embeddings"), value: embed ? t("texts and images after the run") : t("off") }] : [])
                      ]}
                    >
                      <p className="tl-note">
                        <span>{net?.node ? t("Runs on the node {name}; paths are the node's. The image is only read.", { name: net.node }) : (aiActive && enrich && aiUsesNetwork) || (embedActive && embed) ? t("Runs locally; the image is only read. The AI enrichment sends voice messages and texts to the configured service.") : t("Runs locally, without network. The image is only read.")}</span>
                      </p>
                      {net?.node ? null : <FfmpegNotice />}
                    </Side>
                    <div className="reports-builder__summary" role="status">
                      {ready
                        ? batch
                          ? t("{n} description files against {count} images", { n: formatCount(chosenCount), count: String(extras.length + 1) })
                          : t("{n} description files against {image}", { n: formatCount(chosenCount), image: baseName(image) })
                        : extraProblem && image.trim() && targetReady
                          ? extraProblem
                        : detect.status === "running"
                          ? t("Detecting operating system …")
                          : outInImage
                            ? t("The target folder is inside the image folder. Please choose a folder outside the image.")
                          : imageMissing
                            ? t("The image was not found. Please check the path.")
                          : detectBlocks
                            ? t("The image could not be detected. Choose another image or tick “Process anyway”.")
                          : detected?.locked
                            ? t("Unlock the image first (Encryption).")
                          : keysMissing.length && image.trim()
                            ? keysMissing[0].kind === "keystore"
                              ? t("Choose a keystore or continue without.")
                              : t("Choose a keychain or continue without.")
                            : !image.trim() || !targetReady
                              ? target === "existing"
                                ? t("Choose an image and a case.")
                                : t("Choose an image and a case folder.")
                              : !(catalog.trim() || cat?.path)
                                ? t("Choose the catalog directory under Options.")
                                : platforms.size === 0
                                  ? t("Choose at least one platform under Options.")
                                  : target === "existing"
                                    ? t("Choose an image and a case.")
                                    : t("Choose an image and a case folder.")}
                    </div>
                    {net?.priority ? (
                      <label className="wb-inline-label">
                        {t("Priority")}
                        <select className="wb-input wb-input--short" value={priority} onChange={(e) => setPriority((e.target as HTMLSelectElement).value as Priority)}>
                          {(["low", "normal", "high", "urgent"] as const).map((p) => (
                            <option key={p} value={p}>
                              {priorityLabel(p)}
                            </option>
                          ))}
                        </select>
                      </label>
                    ) : null}
                    <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={!ready || busy} onClick={() => void start()}>
                      {batch ? t("Start processing ({n} exhibits)", { n: String(extras.length + 1) }) : t("Start processing")}
                    </button>
                  </footer>
                </>
              )}
            </section>
      {picker ? (
        <FilePicker
          mode={picker === "portable" ? "dir" : picker}
          heading={picker === "portable" ? t("Choose folder for the portable case") : undefined}
          roots={st?.roots ?? []}
          start={picker === "image" ? image : picker === "dir" ? outDir : picker === "portable" ? portableTargetDir || outDir : picker === "fall" ? fallDir || outDir : picker === "catalog" ? catalog : keys[picker as KeyKind].path || image}
          onCancel={() => setPicker(null)}
          onPick={(p) => {
            const mode = picker;
            setPicker(null);
            if (mode === "image") chooseImage(p);
            else if (mode === "dir") {
              setOutTouched(true);
              setOutDir(p);
            } else if (mode === "portable") {
              setPortableTouched(true);
              setPortableDir(p);
            } else if (mode === "fall") setFallDir(p);
            else if (mode === "catalog") setCatalog(p);
            else setKeys({ ...keys, [mode as KeyKind]: { path: p, auto: false, skip: false } });
          }}
        />
      ) : null}
      <Busy variant="float" active={busy} label={t("Please wait …")} />
    </>
  );
}
