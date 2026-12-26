import { Busy } from "../components/Busy";
import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState, useId } from "react";
import { formatBytes, formatElapsed } from "../format";
import { locale, t, tn } from "../i18n";
import { FilePicker, type PickMode } from "./FilePicker";
import { Side, Step, ToolFrame, sideTitle } from "./Tool";
import { PathField } from "./PathField";
import { useLauncher, type DeviceList, type DiskDevice, type EncryptedVolume, type ImageFormat, type ImageJob, type LauncherStatus, type RepairMode, type WriteBlockPolicy } from "./api";
import { useForget, usePaused } from "./area";
import { poll } from "./usePoll";
import { UnlockPanel } from "./Unlock";
import { SourceTree, allVolumes, type Selection } from "./SourceTree";
import { LivePanel } from "./LivePanel";
import { VerifyPanel, VerifyResult } from "./VerifyPanel";
import { ts, tsLines } from "../i18n/server";

// Create disk image (ADR 0021): separate program and section in FLOW. Thin UI over
// `flowN6 image create`; the work is done by `flown6-acquire` in the server.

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

const FORMATS: Array<{ id: ImageFormat; label: string }> = [
  { id: "e01", label: "E01" },
  { id: "aff4", label: "AFF4" },
  { id: "raw", label: "Raw (dd)" }
];

function compressions(f: ImageFormat): Array<{ id: string; label: () => string }> {
  if (f === "e01")
    return [
      { id: "fast", label: () => t("fast (zlib)") },
      { id: "best", label: () => t("best (zlib)") },
      { id: "none", label: () => t("none") }
    ];
  if (f === "aff4")
    return [
      { id: "snappy", label: () => "Snappy" },
      { id: "lz4", label: () => "LZ4" },
      { id: "deflate", label: () => "Deflate" },
      { id: "none", label: () => t("none") }
    ];
  return [];
}

/** Segment sizes (bytes, label); 0 = no segmentation. */
const GiB = 1024 * 1024 * 1024;
const SEGMENTS: [number, string][] = [
  [640 * 1024 * 1024, "640 MB"],
  [1536 * 1024 * 1024, "1,5 GB"],
  [2040 * 1024 * 1024, "2 GB"],
  [4 * GiB, "4 GB"],
  [8 * GiB, "8 GB"],
  [16 * GiB, "16 GB"],
  [64 * GiB, "64 GB"],
];

const REPAIRS: Array<{ id: RepairMode; label: () => string; hint: () => string }> = [
  { id: "auto", label: () => t("Automatic (recommended)"), hint: () => t("Read normally; on read errors sector by sector with retries, on severe damage rescue with a map file.") },
  { id: "sector", label: () => t("Sector by sector"), hint: () => t("Retry faulty blocks sector by sector, no rescue across damaged zones.") },
  { id: "rescue", label: () => t("Rescue"), hint: () => t("Map file from the start: copy all good data first, skip damaged zones, then trim, scrape, retry. Resumable.") },
  { id: "intensive", label: () => t("Intensive"), hint: () => t("Like rescue, with smaller blocks, finer skipping and more retries. Takes longer.") },
  { id: "off", label: () => t("Off"), hint: () => t("The first read error aborts the acquisition.") }
];

const LEVELS = ["normal", "sektorweise", "Rettung", "intensiv"];

function levelLabel(n: number): string {
  return [t("normal"), t("sector by sector"), t("Rescue"), t("intensive")][n] ?? LEVELS[n] ?? String(n);
}

function deviceLabel(d: { vendor?: string; model?: string; path: string }): string {
  const name = [d.vendor, d.model].filter(Boolean).join(" ");
  return name || d.path;
}

function baseName(p: string): string {
  const parts = p.split(/[\\/]+/).filter(Boolean);
  return parts[parts.length - 1] ?? p;
}

const DISMISSED = "flown6-image-dismissed";

function dismissed(): number {
  try {
    return Number(sessionStorage.getItem(DISMISSED) ?? 0) || 0;
  } catch {
    return 0;
  }
}

function dismiss(id: number) {
  try {
    sessionStorage.setItem(DISMISSED, String(id));
  } catch {
    // without storage: then the acquisition shows up again on the next expand
  }
}

function today(): string {
  const d = new Date();
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

function safeName(s: string): string {
  return s.replace(/[\\/:*?"<>|\s]+/g, "_").replace(/^_+|_+$/g, "").slice(0, 80);
}

const duration = (s: number) => formatElapsed(Math.round(s));

function phaseLabel(p: string): string {
  if (p.startsWith("rescue")) return t("Rescue");
  return (
    ({ acquire: t("Reading and writing"), convert: t("Writing target format"), hash: t("Computing hashes"), verify: t("Verifying"), "verify-source": t("Re-reading source") } as Record<string, string>)[p] ?? p
  );
}

/** Progress, result and pipeline of an acquisition. */
function JobView({ job, log, err, stalled, onCancel, onBack, onProcessing, onAgent }: { job: ImageJob; log: string[]; err: string | null; stalled: boolean; onCancel: () => void; onBack: () => void; onProcessing?: (job?: number) => void; onAgent?: (image: string) => void }) {
  const logRef = useRef<HTMLPreElement>(null);
  useEffect(() => {
    const el = logRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [log.length]);
  const p = job.progress;
  const r = job.report;
  const pct = p && p.total > 0 ? (p.done * 100) / p.total : null;
  const eta = p && p.rate > 0 && p.total > p.done ? (p.total - p.done) / p.rate : null;
  const level = Math.max(p?.level ?? 0, r?.repair.level ?? 0);
  const decrypted = r?.related?.find((x) => x.role === "decrypted");
  const image = (decrypted?.state === "done" ? decrypted.files[0] : undefined) ?? r?.target.files[0];
  const lg = r?.logical;
  // Repair tiles only once something was read (not for a start refused before reading).
  const read = !!p || !!r?.hashes || (r?.repair.badSectors ?? 0) > 0;
  if (job.kind === "verify") return <VerifyJobView job={job} log={log} err={err} stalled={stalled} onCancel={onCancel} onBack={onBack} />;
  return (
    <>
      <div className="reports-builder__scroll">
        <header className="reports-builder__head">
          <h3>{job.status === "running" ? ts(job.label) || t("Acquisition running …") : job.status === "done" ? (r?.verification.cancelled ? (lg ? t("Acquisition created – verification cancelled") : t("Image created – verification cancelled")) : lg ? t("Acquisition created") : t("Image created")) : job.status === "cancelled" ? t("Acquisition cancelled") : t("Acquisition failed")}</h3>
          <p className="wb-lean__path" title={`${job.source}\n→ ${job.target}`}>
            {job.source} → <code>{job.target}</code>
          </p>
        </header>
        {job.status === "running" ? (
          <div className="im-progress">
            {pct !== null ? (
              <div className="im-bar" role="progressbar" aria-label={t("Progress")} aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(pct)}>
                <span style={{ width: `${pct}%` }} />
              </div>
            ) : (
              <div className="wb-progress" role="progressbar" aria-label={t("Progress")} />
            )}
            <div className="im-progress__meta">
              <span>{p ? phaseLabel(p.phase) : ts(job.label)}</span>
              {pct !== null ? <span>{pct.toFixed(1)} %</span> : null}
              {p ? (
                <span>
                  {formatBytes(p.done)} / {formatBytes(p.total)}
                </span>
              ) : null}
              {p && p.rate > 0 ? <span>{formatBytes(p.rate)}/s</span> : null}
              {eta !== null ? <span>{t("{time} left", { time: duration(eta) })}</span> : null}
            </div>
          </div>
        ) : null}
        <div className="wb-tiles">
          {lg ? (
            <>
              <div className="wb-tile">
                <strong>{lg.files}</strong>
                <span>{t("files acquired")}</span>
              </div>
              <div className={(lg.skippedTotal ?? 0) > 0 ? "wb-tile wb-tile--warn" : "wb-tile"}>
                <strong>{lg.skippedTotal ?? 0}</strong>
                <span>{t("not acquired")}</span>
              </div>
            </>
          ) : read ? (
            <>
              <div className={level >= 2 ? "wb-tile wb-tile--warn" : "wb-tile"}>
                <strong>{levelLabel(level)}</strong>
                <span>{t("Repair level")}</span>
              </div>
              <div className={(p?.badBytes ?? r?.repair.badBytes ?? 0) > 0 ? "wb-tile wb-tile--warn" : "wb-tile"}>
                <strong>{r ? r.repair.badSectors : Math.ceil((p?.badBytes ?? 0) / 512)}</strong>
                <span>{t("unreadable sectors")}</span>
              </div>
              {r?.repair.damagedBytes ? (
                <div className="wb-tile wb-tile--warn">
                  <strong>{formatBytes(r.repair.damagedBytes)}</strong>
                  <span>{t("damaged in the source")}</span>
                </div>
              ) : null}
            </>
          ) : null}
          {r ? (
            <div className={r.verification.ok === false || r.verification.cancelled ? "wb-tile wb-tile--warn" : "wb-tile"}>
              <strong>{r.verification.ok === true ? t("OK") : r.verification.ok === false ? t("Mismatch") : r.verification.cancelled ? t("Cancelled") : "–"}</strong>
              <span>{t("Verification")}</span>
            </div>
          ) : null}
          {r ? (
            <div className="wb-tile">
              <strong>{formatBytes(r.target.storedBytes)}</strong>
              <span>{lg ? t("Container size") : t("Image size")}</span>
            </div>
          ) : null}
        </div>
        {job.error ? <p className="wb-error">{ts(job.error)}</p> : null}
        {err ? <p className="wb-error">{err}</p> : null}
        {r?.hashes ? (
          <table className="wb-hits im-hashes">
            <tbody>
              {r.hashes.md5 ? (
                <tr>
                  <td>MD5</td>
                  <td>
                    <code className="wb-select">{r.hashes.md5}</code>
                  </td>
                </tr>
              ) : null}
              {r.hashes.sha1 ? (
                <tr>
                  <td>SHA-1</td>
                  <td>
                    <code className="wb-select">{r.hashes.sha1}</code>
                  </td>
                </tr>
              ) : null}
              <tr>
                <td>SHA-256</td>
                <td>
                  <code className="wb-select">{r.hashes.sha256}</code>
                </td>
              </tr>
            </tbody>
          </table>
        ) : null}
        {decrypted ? (
          <table className="wb-hits im-hashes" aria-label={t("Decrypted image")}>
            <tbody>
              <tr>
                <td>{t("Decrypted")}</td>
                <td>
                  <code className="wb-select">{decrypted.files[0] ?? "–"}</code>
                </td>
              </tr>
              {decrypted.hashes ? (
                <tr>
                  <td>SHA-256</td>
                  <td>
                    <code className="wb-select">{decrypted.hashes.sha256}</code>
                  </td>
                </tr>
              ) : null}
            </tbody>
          </table>
        ) : null}
        {r?.encryption?.length ? (
          <p className="reports-hint">
            {r.encryption.map((v) => `${v.name} · ${v.label}${v.unlocked ? ` · ${t("unlocked")}` : ""}`).join(" — ")}
            {r.decrypted ? ` — ${t("this image is decrypted")}` : ""}
          </p>
        ) : null}
        {r?.verification.notes?.length ? <p className="reports-hint">{tsLines(r.verification.notes).join(" · ")}</p> : null}
        {r?.writeBlock ? (
          <p className="reports-hint">
            {t("Software write blocking")}:{" "}
            {!r.writeBlock.applied
              ? t("not set")
              : r.writeBlock.alreadyReadOnly
                ? t("was already write-protected")
                : `${t("active")} (${r.writeBlock.devices.join(", ")})`}
            {r.writeBlock.restored === true ? ` · ${t("lifted afterwards")}` : r.writeBlock.restored === false ? ` · ${t("lifting failed")}` : ""}
            {r.writeBlock.notes?.length ? ` · ${tsLines(r.writeBlock.notes).join(" · ")}` : ""}
          </p>
        ) : null}
        {r?.host ? (
          <p className="reports-hint" title={r.host.os}>
            {t("Acquired on {host}: {os} ({arch}) · {tool}", { host: r.host.name || "–", os: r.host.osVersion || r.host.os, arch: r.host.arch, tool: r.host.tool })}
          </p>
        ) : null}
        {r?.warnings?.map((w) => (
          <p key={w} className="reports-hint wb-hint--warn">
            {ts(w)}
          </p>
        ))}
        {r && (r.target.files.length > 0 || r.reportFile) ? (
          <p className="reports-hint">
            {r.target.files.length === 0 ? null : r.target.files.length === 1 ? t("Image: {path}", { path: r.target.files[0] }) : t("Image: {path} (+{n} segments)", { path: r.target.files[0], n: r.target.files.length - 1 })}
            {r.target.files.length > 0 && r.reportFile ? <br /> : null}
            {r.reportFile ? t("Report: {path}", { path: r.reportFile }) : null}
          </p>
        ) : null}
        {job.status === "done" && (job.pipeline.process || job.pipeline.agent) ? (
          <section className="im-pipeline" aria-label={t("Afterwards")}>
            {job.pipeline.processingJob ? (
              <p>
                {t("Processing is running on the new image.")}{" "}
                {onProcessing ? (
                  <button type="button" className="im-link" onClick={() => onProcessing(job.pipeline.processingJob)}>
                    {t("Go to processing")}
                  </button>
                ) : null}
              </p>
            ) : job.pipeline.processingError ? (
              <p className="wb-error">{t("Processing not started: {error}", { error: job.pipeline.processingError })}</p>
            ) : null}
            {job.pipeline.agent && image ? (
              <p>
                {onAgent ? (
                  <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={() => onAgent(image)}>
                    {t("FLOW Identify: find additional artifacts")}
                  </button>
                ) : (
                  t("FLOW Identify has been started with the image.")
                )}
              </p>
            ) : null}
          </section>
        ) : null}
        <details className="wb-more" open={job.status === "failed"}>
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
            { label: t("Source"), value: job.source, mono: true },
            { label: t("Image"), value: job.target, mono: true }
          ]}
        />
        <div className="reports-builder__summary" role="status">
          {job.status === "running" ? t("The source is only read.") : r ? t("Duration {time}", { time: duration(r.durationSecs) }) : null}
        </div>
        {job.status === "running" && !stalled ? (
          <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={onCancel}>
            {t("Cancel")}
          </button>
        ) : (
          <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={onBack}>
            {t("Back")}
          </button>
        )}
      </footer>
    </>
  );
}

/** Progress and result of "Verify image" (IMG-5). */
function VerifyJobView({ job, log, err, stalled, onCancel, onBack }: { job: ImageJob; log: string[]; err: string | null; stalled: boolean; onCancel: () => void; onBack: () => void }) {
  const p = job.progress;
  const pct = p && p.total > 0 ? (p.done * 100) / p.total : null;
  const v = job.verify;
  const title =
    job.status === "running" ? t("Verifying the image …") : job.status === "cancelled" ? t("Verification cancelled") : job.status === "failed" ? t("Verification failed") : v?.ok ? t("Image verified") : t("Image NOT verified");
  return (
    <>
      <div className="reports-builder__scroll">
        <header className="reports-builder__head">
          <h3>{title}</h3>
          <p className="wb-lean__path" title={job.source}>
            <code>{job.source}</code>
          </p>
        </header>
        {job.status === "running" ? (
          <div className="im-progress">
            {pct !== null ? (
              <div className="im-bar" role="progressbar" aria-label={t("Progress")} aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(pct)}>
                <span style={{ width: `${pct}%` }} />
              </div>
            ) : (
              <div className="wb-progress" role="progressbar" aria-label={t("Progress")} />
            )}
            <div className="im-progress__meta">
              <span>{ts(job.label)}</span>
              {pct !== null ? <span>{pct.toFixed(1)} %</span> : null}
              {p ? <span>{formatBytes(p.done)}</span> : null}
              {p && p.rate > 0 ? <span>{formatBytes(p.rate)}/s</span> : null}
            </div>
          </div>
        ) : null}
        {v ? <VerifyResult v={v} /> : null}
        {job.error ? <p className="wb-error">{ts(job.error)}</p> : null}
        {err ? <p className="wb-error">{err}</p> : null}
        <details className="wb-more" open={job.status === "failed"}>
          <summary>{t("Log")}</summary>
          <pre className="wb-runlog" aria-live="polite">
            {tsLines(log).join("\n")}
          </pre>
        </details>
      </div>
      <footer className="reports-builder__footer">
        <Side title={t("Job")} rows={[{ label: t("Image"), value: job.source, mono: true }, ...(job.target ? [{ label: t("Report"), value: job.target, mono: true }] : [])]} />
        <div className="reports-builder__summary" role="status">
          {job.status === "running" ? t("The image is only read.") : job.finishedMs ? t("Duration {time}", { time: duration((job.finishedMs - job.startedMs) / 1000) }) : null}
        </div>
        {job.status === "running" && !stalled ? (
          <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={onCancel}>
            {t("Cancel")}
          </button>
        ) : (
          <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={onBack}>
            {t("Back")}
          </button>
        )}
      </footer>
    </>
  );
}

/**
 * Create disk image. `onProcessing`/`onAgent`: in FLOW these switch to the respective section (with the
 * run that was started from here);
 * in the standalone program the server starts FLOW Identify itself.
 */
export function ImagerPane({ active = true, onProcessing, onAgent }: { active?: boolean; onProcessing?: (job?: number) => void; onAgent?: (image: string) => void }) {
  const launcher = useLauncher();
  const [st, setSt] = useState<LauncherStatus | null>(null);
  const [devs, setDevs] = useState<DeviceList | null>(null);
  const [loadingDevs, setLoadingDevs] = useState(false);
  const [source, setSource] = useState("");
  const [targetDir, setTargetDir] = useState("");
  const [name, setName] = useState("");
  const [nameTouched, setNameTouched] = useState(false);
  const [format, setFormat] = useState<ImageFormat>("e01");
  const [compression, setCompression] = useState("fast");
  const [md5, setMd5] = useState(true);
  const [sha1, setSha1] = useState(true);
  const [segment, setSegment] = useState<number>(0);
  const [repair, setRepair] = useState<RepairMode>("auto");
  const [verify, setVerify] = useState(true);
  const [verifySource, setVerifySource] = useState(false);
  const [resume, setResume] = useState(false);
  const [keepRescue, setKeepRescue] = useState(false);
  const [writeBlock, setWriteBlock] = useState(false);
  const [wbPolicy, setWbPolicy] = useState<WriteBlockPolicy | null>(null);
  const [wbBusy, setWbBusy] = useState(false);
  const [meta, setMeta] = useState({ caseNumber: "", evidenceNumber: "", examiner: "", description: "", notes: "" });
  const [doProcess, setDoProcess] = useState(true);
  const [caseDir, setCaseDir] = useState("");
  const [caseDirTouched, setCaseDirTouched] = useState(false);
  const [doAgent, setDoAgent] = useState(false);
  const [picker, setPicker] = useState<PickMode | "case" | "folder" | "verify" | "verifyReport" | null>(null);
  // "Verify an existing image" (IMG-5).
  const [verifyImage, setVerifyImage] = useState("");
  const [verifyReport, setVerifyReport] = useState("");
  const [job, setJob] = useState<ImageJob | null>(null);
  const [log, setLog] = useState<string[]>([]);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [optionsOpen, setOptionsOpen] = useState(false);
  /** Disks without read access are collapsed into one notice until they are requested. */
  const [showOff, setShowOff] = useState(false);
  const [enc, setEnc] = useState<EncryptedVolume[]>([]);
  const [encChecking, setEncChecking] = useState(false);
  const [unlock, setUnlock] = useState<string[]>([]);
  const [decrypt, setDecrypt] = useState<"none" | "only" | "both">("both");
  /** Logical acquisition (ADR 0061): selected files and folders per volume. */
  const [selection, setSelection] = useState<Selection>({});
  /** Files, images and folders added via "Choose …". */
  const [extra, setExtra] = useState<Array<{ path: string; folder: boolean }>>([]);
  const [snapshot, setSnapshot] = useState(false);
  // Logical acquisition: folders with all versions (deleted, shadow copies; ADR 0064).
  const [versions, setVersions] = useState(true);
  /** Container format of the logical acquisition. */
  const [container, setContainer] = useState<"aff4" | "zip">("aff4");
  const [previewMsg, setPreviewMsg] = useState<string | null>(null);
  /** Existing files under the chosen name (checked while typing) and the first free name. */
  const [taken, setTaken] = useState<{ target: string; conflicts: string[]; suggestion: string | null } | null>(null);
  const following = useRef(0);
  const scanSeq = useRef(0);
  /** The server no longer knows the acquisition: polling ended, "Back" instead of "Cancel". */
  const [stalled, setStalled] = useState(false);

  // Show the last acquisition (running or finished) until it is acknowledged with "Back".
  const resumeLast = () => {
    launcher
      .imageJobs()
      .then((r) => {
        const last = r.rows[r.rows.length - 1];
        if (last && (last.status === "running" || last.id > dismissed())) void follow(last.id);
      })
      .catch(() => undefined);
  };

  const loadDevices = (refresh = false) => {
    setLoadingDevs(true);
    launcher
      .imageDevices(refresh)
      .then(setDevs)
      .catch((e: Error) => setErr(e.message))
      .finally(() => setLoadingDevs(false));
    launcher
      .imageWriteBlock()
      .then(setWbPolicy)
      .catch(() => setWbPolicy(null));
  };

  const paused = usePaused();
  const follow = async (id: number) => {
    const token = ++following.current;
    let since = 0;
    let lines: string[] = [];
    let failing = false;
    setStalled(false);
    // If the server does not respond (connection), keep polling; if it reports an error, polling
    // ends and the display gets the way back.
    await poll<ImageJob>({
      live: () => token === following.current,
      paused,
      fetch: () => launcher.imageJob(id, since),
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
        setJob(j);
        if (j.status !== "running") return false;
      },
      onError: (e, gone) => {
        setBusy(false);
        setErr((e as Error).message);
        if (gone) setStalled(true);
        else failing = true;
      },
      // Window in the background: poll less often (the acquisition keeps running in the server).
      interval: 500,
      hiddenInterval: 2000,
      retry: 2000
    });
  };

  useEffect(() => {
    launcher
      .status()
      .then((s) => {
        setSt(s);
        setTargetDir((d) => d || s.defaultCaseDir);
      })
      .catch((e: Error) => setErr(e.message));
    loadDevices();
    resumeLast();
    return () => {
      following.current++;
    };
  }, []);

  // Visible again (FLOW): refresh devices and the last acquisition. Not on the first draw – the
  // effect above does that, otherwise the disks would be scanned twice.
  const firstActive = useRef(true);
  useEffect(() => {
    if (firstActive.current) {
      firstActive.current = false;
      return;
    }
    if (active && !job) {
      loadDevices();
      resumeLast();
    }
  }, [active]);

  const sep = st?.sep ?? "/";
  const volumes = allVolumes(devs);
  const allDevices: Array<{ dev: DiskDevice; part: boolean; path: string; size: number; label: string; unlocked?: string; mounts?: string[] }> = volumes.map((v) => {
    const dev = v.disk as DiskDevice;
    const part = v.path !== dev.path;
    return { dev, part, path: v.path, size: v.size, label: part ? (v.model ? ts(v.model) : (v.label ?? baseName(v.path))) : deviceLabel(dev), unlocked: v.unlocked, mounts: v.mounts };
  });
  const chosen = allDevices.find((x) => x.path === source);
  const logical = Object.keys(selection).length > 0;
  const selVolumes = Object.keys(selection).map((p) => allDevices.find((x) => x.path === p));
  const selCount = Object.values(selection).reduce((n, s) => n + s.paths.length, 0);
  // Live system (ADR 0061): volumes of this computer that are mounted or carry the system.
  const liveVols = logical ? selVolumes.filter(Boolean) : chosen ? [chosen] : [];
  const live = liveVols.some((v) => v && (v.dev.system || v.mounts?.length));
  const liveSystem = liveVols.some((v) => v?.dev.system);
  const letterMount = (m?: string[]) => (m ?? []).some((x) => /^[A-Za-z]:\\?$/.test(x));
  const canSnapshot = !!devs?.windows && (logical ? selVolumes.some((v) => v && v.part && letterMount(v.mounts)) : !!chosen && chosen.part && letterMount(chosen.mounts));

  // Suggest a name: exhibit number, otherwise model or file, plus the date.
  useEffect(() => {
    if (nameTouched) return;
    const firstSel = Object.keys(selection)[0];
    const selLabel = firstSel ? (allDevices.find((x) => x.path === firstSel)?.label ?? baseName(firstSel)) : "";
    const stem = meta.evidenceNumber || (logical ? `${selLabel}-files` : chosen ? chosen.label : source ? baseName(source).replace(/\.[^.]+$/, "") : "");
    setName(stem ? safeName(`${stem}-${today()}`) : "");
  }, [source, meta.evidenceNumber, nameTouched, devs, Object.keys(selection).join("\n")]);

  useEffect(() => {
    if (!caseDirTouched && targetDir && name) setCaseDir(`${targetDir}${sep}${name}-fall`);
  }, [targetDir, name, caseDirTouched]);

  useEffect(() => {
    setCompression(compressions(format)[0]?.id ?? "none");
    setSegment(format === "e01" ? 1536 << 20 : 0);
  }, [format]);

  // Detect encrypted volumes of the selected source (BitLocker, LUKS, …).
  const scan = (specs: string[]) => {
    const src = source.trim();
    const seq = ++scanSeq.current;
    if (!src) {
      setEnc([]);
      return;
    }
    setEncChecking(true);
    launcher
      .imageScan(src, specs)
      .then((r) => {
        if (seq !== scanSeq.current) return;
        setEnc(r.volumes);
        setUnlock(specs);
      })
      .catch((e: Error) => {
        if (seq !== scanSeq.current) return;
        // Key check failed: keep the volumes and show the error.
        if (specs.length) setErr(e.message);
        else setEnc([]);
      })
      .finally(() => {
        if (seq === scanSeq.current) setEncChecking(false);
      });
  };
  useEffect(() => {
    // No source any more = files of the tree were ticked (logical acquisition): the keys of the
    // volume they are on are still needed to read them. Another source starts without them.
    if (source.trim()) setUnlock([]);
    scan([]);
  }, [source]);
  useForget(() => {
    if (!unlock.length && !encChecking) return;
    setUnlock([]);
    scan([]);
  });
  const anyUnlocked = enc.some((v) => v.unlocked);

  const target = targetDir && name ? `${targetDir}${sep}${name}` : "";
  // Images and reports are never overwritten: say so while the name is chosen, not after
  // "Create". A suggested (untouched) name moves on to the first free one (`-2`, `-3`, …).
  const checkFormat = logical ? container : format;
  const checkSegment = format === "aff4" ? null : segment;
  const checkDecrypt = anyUnlocked ? decrypt : "none";
  // `job`: checked again when the form comes back after an acquisition (that may have taken the name).
  const formShown = !job;
  useEffect(() => {
    setTaken(null);
    if (!target || resume || !formShown) return;
    let live = true;
    const timer = setTimeout(() => {
      launcher
        .imageCheckTarget({ target, format: checkFormat, segmentSize: checkSegment, logical, decrypt: checkDecrypt })
        .then((r) => {
          if (!live || r.conflicts.length === 0) return;
          if (!nameTouched && r.suggestion?.startsWith(target)) setName(name + r.suggestion.slice(target.length));
          else setTaken({ target, conflicts: r.conflicts, suggestion: r.suggestion });
        })
        .catch(() => {
          // Without the check the start itself still refuses an existing name.
        });
    }, 250);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [target, checkFormat, checkSegment, logical, checkDecrypt, resume, formShown]);
  const takenHere = taken && taken.target === target ? taken : null;
  // Like the checkbox in the options: not for a logical acquisition and not for the system disk
  // (there it is off and blocked – so the job must not request it either).
  const wantWriteBlock = writeBlock && !logical && !chosen?.dev.system;
  const ready = (logical ? selCount > 0 : source.trim()) && target && !busy && !takenHere;

  const start = async () => {
    setErr(null);
    setBusy(true);
    try {
      const select = logical ? Object.entries(selection).map(([src, x]) => ({ source: src, mount: x.mount ?? null, paths: x.paths })) : undefined;
      const r = await launcher.imageStart({
        source: logical ? Object.keys(selection)[0] : source.trim(),
        select,
        snapshot: canSnapshot && snapshot,
        versions: logical ? versions : undefined,
        target,
        format: logical ? (container as ImageFormat) : format,
        compression,
        md5,
        sha1,
        segmentSize: format === "aff4" ? null : segment,
        writeBlock: wantWriteBlock,
        repair,
        verify,
        verifySource,
        resume,
        keepRescueImage: keepRescue,
        metadata: meta,
        pipeline: { process: doProcess && caseDir.trim() ? { outDir: caseDir.trim() } : null, agent: doAgent },
        unlock,
        decrypt: anyUnlocked ? decrypt : "none"
      });
      setLog([]);
      // Stay blocked until the acquisition is shown (`follow` releases): no second start in between.
      void follow(r.id);
    } catch (e) {
      setErr((e as Error).message);
      setBusy(false);
    }
  };

  const optionSummary = [
    ["SHA-256", md5 ? "MD5" : null, sha1 ? "SHA-1" : null].filter(Boolean).join("/"),
    logical ? null : compressions(format).find((c) => c.id === compression)?.label(),
    logical ? null : REPAIRS.find((r) => r.id === repair)?.label(),
    verify ? t("verify") : t("no verification")
  ]
    .filter(Boolean)
    .join(" · ");
  const offCount = (devs?.devices ?? []).filter((d) => !d.readable).length;
  const notReadable = offCount > 0;
  const ext = logical ? container : format === "e01" ? "E01" : format;
  // Quick preview (ADR 0061): process a volume or the selection directly.
  const previewParts = logical
    ? Object.entries(selection).map(([src, x]) => ({ source: src, mount: x.mount ?? null, paths: x.paths }))
    : chosen && chosen.part
      ? [{ source: chosen.path, mount: chosen.mounts?.[0] ?? null, paths: [""] }]
      : extra.some((x) => x.path === source)
        ? [{ source, paths: [""] }]
        : [];
  const canPreview = previewParts.length > 0 && !!targetDir && !!name && !busy;
  const preview = async () => {
    setErr(null);
    setPreviewMsg(null);
    setBusy(true);
    const outDir = `${targetDir}${sep}${name}-vorschau`;
    try {
      const r = await launcher.run({
        image: logical ? sourceLabel : source,
        preview: previewParts,
        outDir,
        platforms: [],
        hashes: ["sha256"],
        extractMedia: false,
        docPreviews: false,
        unlock
      });
      setPreviewMsg(t("Preview running (run {id}) → {dir}", { id: r.id, dir: outDir }));
      onProcessing?.(r.id);
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  const sourceLabel = logical
    ? tn(selCount, "1 selection from {vols}", "{n} selections from {vols}", { n: selCount, vols: selVolumes.map((v, i) => v?.label ?? baseName(Object.keys(selection)[i])).join(", ") })
    : chosen
      ? chosen.label
      : baseName(source);
  const sideRows = [
    {
      label: t("Source"),
      value: logical ? (
        <>
          <strong>{sourceLabel}</strong>
          <span className="tl-mono">{container === "zip" ? t("logical acquisition (ZIP)") : t("logical acquisition (AFF4-L)")}</span>
        </>
      ) : source ? (
        <>
          <strong>{chosen ? chosen.label : baseName(source)}</strong>
          <span className="tl-mono">{chosen ? `${chosen.path} · ${formatBytes(chosen.size)}` : source}</span>
        </>
      ) : (
        "–"
      )
    },
    { label: t("Image"), value: target ? `${target}.${ext}` : "–", mono: true },
    { label: t("Hashes"), value: ["SHA-256", md5 ? "MD5" : null, sha1 ? "SHA-1" : null].filter(Boolean).join(", ") },
    ...(logical
      ? []
      : [
          { label: t("Read errors"), value: REPAIRS.find((r) => r.id === repair)?.label() ?? "–" },
          { label: t("Software write blocking"), value: wantWriteBlock ? t("during acquisition") : t("off") }
        ]),
    { label: t("Verification"), value: verify ? t("verify") : t("no verification") },
    { label: t("Afterwards"), value: [doProcess ? "FLOW Process" : null, doAgent ? "FLOW Identify" : null].filter(Boolean).join(" + ") || t("nothing") }
  ];

  return (
    <>
      <section className="reports-builder wb-launch__pane wb-lean tl">
        {job ? (
          <JobView
            job={job}
            log={log}
            err={err}
            stalled={stalled}
            onCancel={() => void launcher.imageCancel(job.id).catch((e: Error) => setErr(e.message))}
            onBack={() => {
              dismiss(job.id);
              following.current++;
              setJob(null);
              setLog([]);
              setErr(null);
              setStalled(false);
              loadDevices();
            }}
            onProcessing={onProcessing}
            onAgent={onAgent}
          />
        ) : (
          <>
            <div className="reports-builder__scroll">
              <Step
                n={1}
                done={!!source.trim()}
                title={t("Source")}
                tools={
                  <>
                    <button type="button" className="ui-button ui-button--md wb-button-secondary" disabled={loadingDevs} onClick={() => loadDevices(true)}>
                      {t("Search again")}
                    </button>
                    <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={() => setPicker("image")}>
                      {t("Choose file or image …")}
                    </button>
                    <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={() => setPicker("folder")}>
                      {t("Choose folder …")}
                    </button>
                  </>
                }
              >
                <SourceTree
                  devs={devs}
                  showOff={showOff}
                  extra={extra}
                  source={source}
                  onSource={(p) => {
                    setSource(p);
                    setSelection({});
                  }}
                  selection={selection}
                  onSelection={(x) => {
                    setSelection(x);
                    if (Object.keys(x).length) setSource("");
                  }}
                  unlock={unlock}
                  versions={versions}
                />
                {logical ? (
                  <label className="reports-check">
                    <input type="checkbox" checked={versions} onChange={(e) => setVersions(e.currentTarget.checked)} /> {t("With all versions: selected folders and files including deleted and earlier versions (shadow copies)")}
                  </label>
                ) : null}
                {devs && !allDevices.length && !extra.length ? <p className="reports-hint">{t("No storage devices found.")}</p> : null}
                {!devs && loadingDevs ? <Busy variant="inline" label={t("Looking for storage devices")} /> : null}
                <p className="reports-hint">{t("Choose a whole disk or volume – or expand it and tick individual files and folders (logical acquisition).")}</p>
                {notReadable ? (
                  <div className="tl-note tl-note--warn">
                    <span>
                      <strong>{tn(offCount, "1 device without access.", "{n} devices without access.", { n: offCount })}</strong> {t("Internal disks and USB devices need administrator rights.")}
                    </span>
                    {devs?.windows ? (
                      <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={() => void launcher.elevate().catch((e: Error) => setErr(e.message))}>
                        {t("Restart as administrator")}
                      </button>
                    ) : null}
                    <button type="button" className="ui-button ui-button--md wb-button-secondary" aria-expanded={showOff} onClick={() => setShowOff(!showOff)}>
                      {showOff ? t("Hide") : t("Show")}
                    </button>
                  </div>
                ) : null}
                {source && !chosen ? <p className="reports-hint">{t("File: {path}", { path: source })}</p> : null}
                {live ? (
                  <div className="tl-note tl-note--warn">
                    <span>
                      <strong>{liveSystem ? t("Running system.") : t("Mounted volume.")}</strong>{" "}
                      {t("The source is in use and may change during acquisition. Computer, user, privileges and program path go into the report. The target must be on a different disk.")}
                    </span>
                  </div>
                ) : null}
                {canSnapshot ? (
                  <label className="reports-check">
                    <input type="checkbox" checked={snapshot} onChange={(e) => setSnapshot(e.currentTarget.checked)} /> {t("Read from a shadow copy (VSS): a consistent state of the volume")}
                  </label>
                ) : null}
                {devs?.hints.map((h) => (
                  <p key={ts(h)} className="reports-hint">
                    {/* `command` in a server hint is shown as code, not with visible backticks. */}
                    {ts(h)
                      .split(/`([^`]+)`/)
                      .map((part, i) => (i % 2 ? <code key={i}>{part}</code> : part))}
                  </p>
                ))}

                {chosen && !chosen.part && chosen.dev.readOnly === false ? <p className="reports-hint">{t("No write protection reported. FLOW only reads; a hardware write blocker is still recommended.")}</p> : null}
              </Step>
              {enc.length ? (
                <Step title={t("Encryption")}>
                  {/* `key`: another source starts without the keys typed for the previous one. */}
                  <UnlockPanel key={source} volumes={enc} checking={encChecking} onUnlock={scan} />
                  {anyUnlocked ? (
                    <div className="im-row">
                      <div className="im-seg" role="radiogroup" aria-label={t("Which image")}>
                        {(
                          [
                            ["none", t("Encrypted (as on the device)")],
                            ["only", t("Decrypted")],
                            ["both", t("Both")]
                          ] as const
                        ).map(([id, label]) => (
                          <button key={id} type="button" role="radio" aria-checked={decrypt === id} className={decrypt === id ? "im-seg__btn im-seg__btn--on" : "im-seg__btn"} onClick={() => setDecrypt(id)}>
                            {label}
                          </button>
                        ))}
                      </div>
                    </div>
                  ) : (
                    <p className="reports-hint">{t("Without a key, the image contains the encrypted data as stored on the device.")}</p>
                  )}
                  {anyUnlocked && decrypt !== "none" ? (
                    <p className="reports-hint">
                      {decrypt === "both"
                        ? t("First the image as on the device, then “{name}-decrypted” from it: same device, unlocked volumes in plain text.", { name: name || "…" })
                        : t("Same device with the same partition table, unlocked volumes in plain text. The hashes apply to this decrypted view.")}
                    </p>
                  ) : null}
                </Step>
              ) : null}
              <LivePanel targetDir={targetDir} name={name} sep={sep} windows={!!devs?.windows} />
              <VerifyPanel
                image={verifyImage}
                report={verifyReport}
                onImage={setVerifyImage}
                onReport={setVerifyReport}
                onBrowseImage={() => setPicker("verify")}
                onBrowseReport={() => setPicker("verifyReport")}
                onStarted={(id) => void follow(id)}
              />
              <Step n={2} done={!!target} title={t("Destination")}>
                <PathField label={t("Destination folder")} value={targetDir} onChange={setTargetDir} onBrowse={() => setPicker("dir")} />
                <div className="im-row">
                  <input
                    className="wb-input im-name"
                    aria-label={t("Image name")}
                    placeholder={t("Image name")}
                    value={name}
                    spellcheck={false}
                    onInput={(e) => {
                      setNameTouched(true);
                      setName(safeName((e.target as HTMLInputElement).value) || (e.target as HTMLInputElement).value);
                    }}
                  />
                  {logical ? (
                    <div className="im-seg" role="radiogroup" aria-label={t("Format")}>
                      {(
                        [
                          ["aff4", "AFF4-L", t("Logical acquisition: files with path, timestamps and hashes in an AFF4-L container (open standard)")],
                          ["zip", "ZIP", t("Plain zip with hash list inside: readable by any tool, but only with modification time")]
                        ] as const
                      ).map(([id, label, title]) => (
                        <button key={id} type="button" role="radio" title={title} aria-checked={container === id} className={container === id ? "im-seg__btn im-seg__btn--on" : "im-seg__btn"} onClick={() => setContainer(id)}>
                          {label}
                        </button>
                      ))}
                    </div>
                  ) : null}
                  {logical ? null : (
                    <div className="im-seg" role="radiogroup" aria-label={t("Format")}>
                      {FORMATS.map((f) => (
                        <button key={f.id} type="button" role="radio" aria-checked={format === f.id} className={format === f.id ? "im-seg__btn im-seg__btn--on" : "im-seg__btn"} onClick={() => setFormat(f.id)}>
                          {f.label}
                        </button>
                      ))}
                    </div>
                  )}
                </div>
                {takenHere ? (
                  <p className="wb-hint wb-hint--warn" role="alert">
                    {t("“{name}” is already taken: {path} exists. Images and reports are never overwritten.", { name, path: takenHere.conflicts[0] })}{" "}
                    {takenHere.suggestion && takenHere.suggestion.startsWith(target) ? (
                      <button type="button" className="im-link" onClick={() => setName(name + takenHere.suggestion!.slice(target.length))}>
                        {t("Use “{name}”", { name: name + takenHere.suggestion.slice(target.length) })}
                      </button>
                    ) : null}
                  </p>
                ) : null}
              </Step>
              <Step n={3} title={t("Case details")} meta={t("optional, recorded in the image report")}>
                <div className="im-meta">
                  <label className="wb-field wb-field--inline">
                    <span className="wb-field__label">{t("Case number")}</span>
                    <input className="wb-input" value={meta.caseNumber} onInput={(e) => setMeta({ ...meta, caseNumber: (e.target as HTMLInputElement).value })} />
                  </label>
                  <label className="wb-field wb-field--inline">
                    <span className="wb-field__label">{t("Evidence number")}</span>
                    <input className="wb-input" value={meta.evidenceNumber} onInput={(e) => setMeta({ ...meta, evidenceNumber: (e.target as HTMLInputElement).value })} />
                  </label>
                  <label className="wb-field wb-field--inline">
                    <span className="wb-field__label">{t("Examiner")}</span>
                    <input className="wb-input" value={meta.examiner} onInput={(e) => setMeta({ ...meta, examiner: (e.target as HTMLInputElement).value })} />
                  </label>
                  <label className="wb-field wb-field--inline">
                    <span className="wb-field__label">{t("Description")}</span>
                    <input className="wb-input" value={meta.description} onInput={(e) => setMeta({ ...meta, description: (e.target as HTMLInputElement).value })} />
                  </label>
                </div>
              </Step>
              <details className="wb-more" open={optionsOpen} onToggle={(e) => setOptionsOpen((e.currentTarget as HTMLDetailsElement).open)}>
                <summary>
                  {t("Options")}
                  <span className="reports-hint"> · {optionSummary}</span>
                </summary>
                <Field label={t("Hash algorithms")}>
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
                {format !== "raw" && !logical ? (
                  <Field label={t("Compression")}>
                    <select className="wb-input im-select" aria-label={t("Compression")} value={compression} onChange={(e) => setCompression(e.currentTarget.value)}>
                      {compressions(format).map((c) => (
                        <option key={c.id} value={c.id}>
                          {c.label()}
                        </option>
                      ))}
                    </select>
                  </Field>
                ) : null}
                {format !== "aff4" && !logical ? (
                  <Field label={t("Segment size")}>
                    <select className="wb-input im-select" aria-label={t("Segment size")} value={String(segment)} onChange={(e) => setSegment(Number(e.currentTarget.value))}>
                      <option value="0">{t("no segmentation (single file)")}</option>
                      {SEGMENTS.map(([bytes, label]) => (
                        <option key={bytes} value={String(bytes)}>
                          {/* Decimal separator of the display language ("1,5 GB" / "1.5 GB"). */}
                          {label.replace(",", (0.5).toLocaleString(locale()).charAt(1))}
                        </option>
                      ))}
                    </select>
                  </Field>
                ) : null}
                {logical ? null : (
                <Field label={t("Repair on read errors")}>
                  <select className="wb-input im-select" aria-label={t("Repair on read errors")} value={repair} onChange={(e) => setRepair(e.currentTarget.value as RepairMode)}>
                    {REPAIRS.map((r) => (
                      <option key={r.id} value={r.id}>
                        {r.label()}
                      </option>
                    ))}
                  </select>
                  <p className="reports-hint">{REPAIRS.find((r) => r.id === repair)?.hint()}</p>
                </Field>
                )}
                <div className="reports-options__checks im-checks">
                  <label className="reports-check">
                    <input type="checkbox" checked={verify} onChange={(e) => setVerify(e.currentTarget.checked)} /> {t("Verify image after acquisition")}
                  </label>
                  {logical ? null : (
                    <>
                      <label className="reports-check">
                        <input type="checkbox" checked={verifySource} onChange={(e) => setVerifySource(e.currentTarget.checked)} /> {t("Re-read source and compare")}
                      </label>
                      <label className="reports-check">
                        <input type="checkbox" checked={resume} onChange={(e) => setResume(e.currentTarget.checked)} /> {t("Resume interrupted rescue")}
                      </label>
                      <label className="reports-check">
                        <input type="checkbox" checked={keepRescue} onChange={(e) => setKeepRescue(e.currentTarget.checked)} /> {t("Keep intermediate rescue image")}
                      </label>
                    </>
                  )}
                </div>
                <Field label={t("Software write blocking")}>
                  <label className="reports-check">
                    <input
                      type="checkbox"
                      checked={wantWriteBlock}
                      disabled={logical || !!chosen?.dev.system}
                      title={chosen?.dev.system ? t("The disk the system runs on cannot be write-protected.") : undefined}
                      onChange={(e) => setWriteBlock(e.currentTarget.checked)}
                    />{" "}
                    {t("Write-protect the source during acquisition")}
                  </label>
                  <p className="reports-hint">
                    {t("The operating system blocks writes to the source disk and lifts the block afterwards. Requires administrator rights; if it fails, the acquisition does not start. A hardware write blocker is still recommended.")}
                  </p>
                  {wbPolicy?.supported ? (
                    <div className="im-wb">
                      <p className="reports-hint">
                        <strong>{t("Newly connected disks:")}</strong> {wbPolicy.active ? t("write-protected, not mounted automatically") : t("unprotected")}{" "}
                        <button
                          type="button"
                          className="im-link"
                          disabled={wbBusy || !wbPolicy.canChange}
                          title={wbPolicy.canChange ? undefined : t("Requires administrator rights.")}
                          onClick={() => {
                            setWbBusy(true);
                            launcher
                              .imageSetWriteBlock(!wbPolicy.active)
                              .then(setWbPolicy)
                              .catch((e: Error) => setErr(e.message))
                              .finally(() => setWbBusy(false));
                          }}
                        >
                          {wbPolicy.active ? t("Turn off") : t("Turn on")}
                        </button>
                      </p>
                      <p className="reports-hint">
                        {t("Turn on before connecting the evidence. Connect the target drive first – USB disks connected afterwards are write-protected.")}
                      </p>
                    </div>
                  ) : null}
                </Field>
                <Field label={t("Notes")}>
                  <textarea className="wb-input im-notes" aria-label={t("Notes")} rows={2} value={meta.notes} onInput={(e) => setMeta({ ...meta, notes: (e.target as HTMLTextAreaElement).value })} />
                </Field>
              </details>
              <details className="wb-more" open>
                <summary>
                  {t("Afterwards")}
                  <span className="reports-hint"> · {[doProcess ? "FLOW Process" : null, doAgent ? "FLOW Identify" : null].filter(Boolean).join(" + ") || t("nothing")}</span>
                </summary>
                <label className="reports-check">
                  <input type="checkbox" checked={doProcess} onChange={(e) => setDoProcess(e.currentTarget.checked)} /> {t("FLOW Process: create a new case from the image")}
                </label>
                {doProcess ? (
                  <PathField
                    label={t("Case folder")}
                    value={caseDir}
                    onChange={(v) => {
                      setCaseDirTouched(true);
                      setCaseDir(v);
                    }}
                    onBrowse={() => setPicker("case")}
                  />
                ) : null}
                <label className="reports-check">
                  <input type="checkbox" checked={doAgent} onChange={(e) => setDoAgent(e.currentTarget.checked)} /> {t("FLOW Identify: find additional artifacts (completeness check)")}
                </label>
              </details>
              {err ? <p className="wb-error">{err}</p> : null}
            </div>
            <footer className="reports-builder__footer">
              <Side title={sideTitle()} rows={sideRows}>
                {chosen && !chosen.part && chosen.dev.readOnly ? (
                  <p className="tl-note tl-note--ok">
                    <span>
                      <strong>{t("Write protection active.")}</strong> {t("The source is reported as write-protected.")}
                    </span>
                  </p>
                ) : null}
              </Side>
              <div className="reports-builder__summary" role="status">
                {ready ? t("{source} → {target}.{ext}", { source: sourceLabel, target: name, ext }) : !source && !logical ? t("Choose a source.") : takenHere ? t("“{name}” is already taken: {path} exists. Images and reports are never overwritten.", { name, path: takenHere.conflicts[0] }) : t("Choose a destination.")}
              </div>
              {previewParts.length ? (
                <button
                  type="button"
                  className="ui-button ui-button--md wb-button-secondary"
                  disabled={!canPreview}
                  title={t("Process directly and view in the viewer without acquiring first. The case is marked as a preview and is not reproducible.")}
                  onClick={() => void preview()}
                >
                  {t("Preview without acquisition")}
                </button>
              ) : null}
              {previewMsg ? <p className="reports-hint" role="status">{previewMsg}</p> : null}
              <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={!ready} onClick={() => void start()}>
                {logical ? t("Acquire selection") : t("Create image")}
              </button>
            </footer>
          </>
        )}
      </section>
      {picker ? (
        <FilePicker
          mode={picker === "case" || picker === "folder" ? "dir" : picker === "verify" || picker === "verifyReport" ? "image" : (picker as PickMode)}
          roots={st?.roots ?? []}
          start={picker === "image" ? source : picker === "dir" ? targetDir : picker === "folder" ? "" : picker === "verify" ? verifyImage : picker === "verifyReport" ? verifyReport || verifyImage : caseDir}
          heading={
            picker === "image"
              ? t("Choose file or image")
              : picker === "folder"
                ? t("Choose folder to acquire")
                : picker === "case"
                  ? t("Choose case folder")
                  : picker === "verify"
                    ? t("Choose the image to verify")
                    : picker === "verifyReport"
                      ? t("Choose the acquisition report")
                      : t("Choose destination folder")
          }
          onCancel={() => setPicker(null)}
          onPick={(p) => {
            const m = picker;
            setPicker(null);
            if (m === "image") {
              setSource(p);
              setSelection({});
              setExtra((x) => [{ path: p, folder: false }, ...x.filter((y) => y.path !== p)]);
            } else if (m === "folder") setExtra((x) => [{ path: p, folder: true }, ...x.filter((y) => y.path !== p)]);
            else if (m === "verify") setVerifyImage(p);
            else if (m === "verifyReport") setVerifyReport(p);
            else if (m === "dir") setTargetDir(p);
            else {
              setCaseDirTouched(true);
              setCaseDir(p);
            }
          }}
        />
      ) : null}
    </>
  );
}

/** Program "Create disk image" as a separate window. */
export function ImagerApp() {
  return (
    <ToolFrame title="FLOW Acquire" sub={t("Create disk images – E01, AFF4, raw")}>
      <ImagerPane />
    </ToolFrame>
  );
}
