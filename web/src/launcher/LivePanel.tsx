import { useEffect, useRef, useState } from "react";
import { formatBytes } from "../format";
import { t } from "../i18n";
import { useLauncher } from "./api";
import { poll } from "./usePoll";
import { ts } from "../i18n/server";

// Volatile data and memory of the running system (ADR 0063): in order of
// volatility before the disk acquisition. The work is done by `flown6-acquire::volatile` in the server.

type LiveJob = {
  id: number;
  kind: string;
  status: string;
  label?: string;
  progress?: { done?: number; total?: number } | null;
  error?: string | null;
  target?: string;
};

/** Target folder of the volatile data next to the disk image. */
export const volatileTarget = (base: string) => `${base}-volatile`;
/** Target file of the memory dump (LiME). */
export const memoryTarget = (base: string) => `${base}-ram.lime`;

export function LivePanel({ targetDir, name, sep, windows }: { targetDir: string; name: string; sep: string; windows: boolean }) {
  const launcher = useLauncher();
  const [jobs, setJobs] = useState<Record<string, LiveJob | null>>({});
  const [err, setErr] = useState<string | null>(null);
  const alive = useRef(true);
  useEffect(
    () => () => {
      alive.current = false;
    },
    []
  );

  const follow = (kind: string, id: number) =>
    poll({
      live: () => alive.current,
      fetch: () => launcher.liveJob(id),
      onData: (j) => {
        setJobs((x) => ({ ...x, [kind]: j }));
        if (j.status !== "running") return false;
      },
      // No response (connection) or a passing server error: keep asking (default policy). If the
      // server no longer knows the acquisition, do not stay on "running" (the button would
      // otherwise stay blocked).
      onError: (e, gone) => {
        if (gone) setJobs((x) => ({ ...x, [kind]: { id, kind, status: "failed", error: (e as Error).message } }));
      },
      interval: 800,
      retry: 2000
    });

  const base = `${targetDir}${sep}${name || "live"}`;
  // Blocked between click and response: otherwise a double click starts two acquisitions into the same target.
  const [starting, setStarting] = useState<Record<string, boolean>>({});
  const start = async (kind: "volatile" | "memory") => {
    if (starting[kind]) return;
    setErr(null);
    setStarting((x) => ({ ...x, [kind]: true }));
    try {
      // English suffixes since 2026-11 (older cases keep "-fluechtig"; nothing looks a folder up by its suffix).
      const r = kind === "volatile" ? await launcher.liveVolatile(volatileTarget(base)) : await launcher.liveMemory(memoryTarget(base), "lime");
      if (alive.current) setJobs((x) => ({ ...x, [kind]: { id: r.id, kind, status: "running" } }));
      void follow(kind, r.id);
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      if (alive.current) setStarting((x) => ({ ...x, [kind]: false }));
    }
  };

  // Cancel a running acquisition (a RAM dump takes minutes); the job then ends as "cancelled".
  const [cancelling, setCancelling] = useState<Record<string, boolean>>({});
  const cancel = async (kind: "volatile" | "memory") => {
    const j = jobs[kind];
    if (!j || j.status !== "running" || cancelling[kind]) return;
    setCancelling((x) => ({ ...x, [kind]: true }));
    try {
      await launcher.liveCancel(j.id);
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      if (alive.current) setCancelling((x) => ({ ...x, [kind]: false }));
    }
  };

  const row = (kind: "volatile" | "memory", title: string, hint: string) => {
    const j = jobs[kind];
    const pct = j?.progress?.total ? Math.round(((j.progress.done ?? 0) * 100) / j.progress.total) : null;
    return (
      <div className="im-live__row">
        <div>
          <strong>{title}</strong>
          <p className="reports-hint">{hint}</p>
          {j ? (
            <p className={j.status === "failed" ? "wb-error" : "reports-hint"} role="status">
              {j.status === "running"
                ? `${j.label ? ts(j.label) : t("running")}${pct !== null ? ` · ${pct} %` : ""}${j.progress?.done ? ` · ${formatBytes(j.progress.done)}` : ""}`
                : j.status === "done"
                  ? t("Done: {path}", { path: j.target ?? "" })
                  : j.status === "cancelled"
                    ? t("Cancelled")
                    : j.error ? ts(j.error) : t("Failed")}
            </p>
          ) : null}
        </div>
        {j?.status === "running" ? (
          <button type="button" className="ui-button ui-button--md wb-button-secondary" disabled={cancelling[kind]} onClick={() => void cancel(kind)}>
            {t("Cancel")}
          </button>
        ) : (
          <button type="button" className="ui-button ui-button--md wb-button-secondary" disabled={!targetDir || starting[kind]} onClick={() => void start(kind)}>
            {t("Acquire")}
          </button>
        )}
      </div>
    );
  };

  return (
    <details className="wb-more im-live">
      <summary>
        {t("Running system: volatile data and memory")}
        <span className="reports-hint"> · {t("acquire before the disk")}</span>
      </summary>
      {row("volatile", t("Volatile data"), t("Processes, network connections, open ports, logged-in users, interfaces, ARP and routes – with timestamp and SHA-256 per file."))}
      {row(
        "memory",
        t("Memory (RAM)"),
        windows
          ? t("Needs WinPmem next to FLOW and administrator rights. Target: LiME format.")
          : t("Linux: needs root, read via /proc/kcore. macOS: not possible (system protection). Target: LiME format.")
      )}
      <p className="reports-hint">{t("Target: the target folder below, name with “-volatile” or “-ram.lime”.")}</p>
      {err ? <p className="wb-error">{err}</p> : null}
    </details>
  );
}
