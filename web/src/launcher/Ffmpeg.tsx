// ffmpeg on request (ADR 0074): FLOW does not ship ffmpeg (patents on H.264/HEVC/AAC in some
// countries). At the first start of FLOW, FLOW Process and FLOW Acquire a dialog offers the
// download (Windows) or names the install command (Linux/macOS); "Choose file …" takes an ffmpeg or
// a build ZIP for computers without internet. Also reachable from the settings menu.

import { apiRequest } from "../adapter/request";
import { useEffect, useRef, useState } from "react";
import { useDialog } from "./useDialog";
import { Busy } from "../components/Busy";
import { formatBytes } from "../format";
import { t, useLang } from "../i18n";
import { ts } from "../i18n/server";
import { FilePicker } from "./FilePicker";
import { useLauncher } from "./api";
import { usePoll } from "./usePoll";

export type FfmpegStatus = {
  found: boolean;
  path: string | null;
  source: "tools" | "env" | "bundled" | "path" | null;
  version: string | null;
  declined: boolean;
  toolsDir: string | null;
  offer: { version: string; url: string; size: number; sha256: string; builder: string; page: string; license: string } | null;
  installHint: string | null;
  download: { status: "running" | "installing" | "done" | "failed" | "cancelled"; done?: number; total?: number; error?: string } | null;
};

const request = apiRequest;

export const ffmpegApi = {
  status: () => request<FfmpegStatus>("GET", "/api/tools/ffmpeg"),
  download: () => request<void>("POST", "/api/tools/ffmpeg/download"),
  cancel: () => request<void>("POST", "/api/tools/ffmpeg/cancel"),
  file: (path: string) => request<{ path: string; version: string | null }>("POST", "/api/tools/ffmpeg/file", { path }),
  decline: (on: boolean) => request<void>("POST", "/api/tools/ffmpeg/decline", { on }),
  remove: () => request<void>("POST", "/api/tools/ffmpeg/remove")
};

/** Status of this computer's ffmpeg; `null` while loading or where the program has no such interface.
 *  A failed reload keeps the last status (a download in progress keeps being followed); the third
 *  value is the error of the last request. */
export function useFfmpeg(): [FfmpegStatus | null, () => Promise<void>, string | null] {
  const [s, setS] = useState<FfmpegStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = () =>
    ffmpegApi
      .status()
      .then((x) => {
        setS(x);
        setError(null);
      })
      .catch((e: Error) => setError(e.message));
  useEffect(() => void load(), []);
  return [s, load, error];
}

const SESSION_KEY = "flown6-ffmpeg-asked";

/** Opens the dialog once per session at start if ffmpeg is missing and the user did not decline. */
export function FfmpegPrompt() {
  const [s] = useFfmpeg();
  const [open, setOpen] = useState(false);
  useEffect(() => {
    if (!s || s.found || s.declined) return;
    try {
      if (sessionStorage.getItem(SESSION_KEY)) return;
      sessionStorage.setItem(SESSION_KEY, "1");
    } catch {
      // no storage: ask anyway
    }
    setOpen(true);
  }, [s]);
  return open ? <FfmpegDialog onClose={() => setOpen(false)} /> : null;
}

/** Short note with a button where the absence of ffmpeg matters (before processing). */
export function FfmpegNotice() {
  useLang();
  const [s, reload] = useFfmpeg();
  const [open, setOpen] = useState(false);
  if (!s || s.found) return null;
  return (
    <>
      <p className="ff-notice" role="note">
        {t("ffmpeg is not set up: videos and HEIC pictures (e.g. iPhone photos) get no thumbnails and no filmstrip.")}{" "}
        <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setOpen(true)}>
          {t("Set up ffmpeg …")}
        </button>
      </p>
      {open ? (
        <FfmpegDialog
          onClose={() => {
            setOpen(false);
            void reload();
          }}
        />
      ) : null}
    </>
  );
}

export function FfmpegDialog({ onClose }: { onClose: () => void }) {
  useLang();
  const launcher = useLauncher();
  const [s, reload, loadError] = useFfmpeg();
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [roots, setRoots] = useState<Array<{ label: string; path: string; mounted?: boolean }> | null>(null);
  const [picking, setPicking] = useState(false);

  const dl = s?.download;
  const running = dl?.status === "running" || dl?.status === "installing";
  // Follow the download every second (`reload` reports its errors itself).
  usePoll(() => (running ? { fetch: reload, onData: () => undefined, interval: 1000 } : null), [running]);
  useEffect(() => {
    if (dl?.status === "done") setMsg({ ok: true, text: t("ffmpeg is set up. It is used for the next processing run.") });
    if (dl?.status === "failed") setMsg({ ok: false, text: ts(dl.error ?? "") });
  }, [dl?.status]);

  // Escape and focus like every dialog; the file picker opened from here comes first.
  const dialog = useRef<HTMLDivElement>(null);
  useDialog(dialog, () => !picking && onClose());

  const act = async (f: () => Promise<unknown>, ok?: string) => {
    setBusy(true);
    setMsg(null);
    try {
      await f();
      if (ok) setMsg({ ok: true, text: ok });
    } catch (e) {
      setMsg({ ok: false, text: (e as Error).message });
    } finally {
      setBusy(false);
      void reload();
    }
  };

  const choose = () => {
    if (roots) return setPicking(true);
    launcher
      .status()
      .then((st) => {
        setRoots(st.roots);
        setPicking(true);
      })
      .catch((e: Error) => setMsg({ ok: false, text: e.message }));
  };

  const later = () => onClose();
  const never = () => void ffmpegApi.decline(true).finally(onClose);

  const pct = dl?.status === "running" && dl.total ? Math.round(((dl.done ?? 0) / dl.total) * 100) : null;
  const sourceLabel = (src: FfmpegStatus["source"]) =>
    src === "tools" ? t("set up in FLOW") : src === "bundled" ? t("next to the program") : src === "env" ? "FLOWN6_FFMPEG" : src === "path" ? t("installed on the system") : "";

  const body = !s ? (
    loadError !== null ? (
      <p className="wb-error" role="alert">
        {loadError}
      </p>
    ) : (
      <Busy variant="block" />
    )
  ) : (
    <>
      <p>{t("FLOW uses the free program ffmpeg for thumbnails of videos and HEIC pictures (e.g. iPhone photos), video filmstrips and the transcription of voice messages. Without it, everything else works.")}</p>

      {s.found ? (
        <section className="net-section">
          <h4>{t("In use")}</h4>
          <p>
            <code>{s.version}</code>
          </p>
          <p className="reports-hint">
            {s.path} · {sourceLabel(s.source)}
          </p>
          {s.source === "tools" ? (
            <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={busy} onClick={() => void act(ffmpegApi.remove, t("Removed."))}>
              {t("Remove")}
            </button>
          ) : null}
        </section>
      ) : (
        <p className="agent-settings__note">
          {t("ffmpeg is not part of FLOW: it decodes formats such as H.264, HEVC and AAC, which are covered by patents in some countries. Whether you need a patent licence depends on your country and your use; this note is not legal advice.")}
        </p>
      )}

      {s.offer && !(s.found && s.source !== "tools") ? (
        <section className="net-section">
          <h4>{t("Download")}</h4>
          <p className="reports-hint">
            {t("FFmpeg {version} for Windows by {builder}, linked from ffmpeg.org. Licence {license}. FLOW checks the download against a fixed SHA-256 and keeps only ffmpeg.exe with its licence.", { version: s.offer.version, builder: s.offer.builder, license: s.offer.license })}{" "}
            <a href={s.offer.page} target="_blank" rel="noreferrer">
              {s.offer.page}
            </a>
          </p>
          {running ? (
            <div className="ff-row">
              <span className="reports-hint">{dl?.status === "installing" ? t("Checking and installing …") : pct === null ? t("Starting …") : t("{pct} % of {size}", { pct, size: formatBytes(dl?.total ?? 0) })}</span>
              {dl?.status === "running" ? (
                <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => void ffmpegApi.cancel().then(reload, (e: Error) => setMsg({ ok: false, text: e.message }))}>
                  {t("Cancel")}
                </button>
              ) : null}
            </div>
          ) : (
            <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={busy} onClick={() => void act(ffmpegApi.download)}>
              {s.found ? t("Download again ({size})", { size: formatBytes(s.offer.size) }) : t("Download ffmpeg ({size})", { size: formatBytes(s.offer.size) })}
            </button>
          )}
        </section>
      ) : null}

      {s.installHint && !s.found ? (
        <section className="net-section">
          <h4>{t("Install")}</h4>
          <p className="reports-hint">{t("Install it with the package manager, then start FLOW again:")}</p>
          <pre className="ff-cmd">{s.installHint}</pre>
        </section>
      ) : null}

      <section className="net-section">
        <h4>{t("Choose file")}</h4>
        <p className="reports-hint">{t("For computers without internet: get ffmpeg (the program or a build ZIP) on another computer and choose it here. FLOW copies it into its configuration folder.")}</p>
        <button type="button" className="ui-button ui-button--tonal ui-button--sm" disabled={busy || running} onClick={choose}>
          {t("Choose file …")}
        </button>
      </section>
    </>
  );

  return (
    <div className="wb-picker" role="presentation" onMouseDown={(e) => e.target === e.currentTarget && !picking && onClose()}>
      <div ref={dialog} className="wb-picker__dialog net-dialog ff-dialog" role="dialog" aria-modal="true" aria-label={t("ffmpeg for videos and HEIC pictures")}>
        <header className="wb-picker__head">
          <h3>{t("ffmpeg for videos and HEIC pictures")}</h3>
          <button type="button" className="wb-source__close" aria-label={t("Close")} onClick={onClose}>
            ×
          </button>
        </header>
        <div className="net-dialog__body">{body}</div>
        {msg ? <p className={msg.ok ? "agent-settings__msg ai-dialog__msg" : "agent-settings__msg agent-settings__msg--error ai-dialog__msg"} role="status">{msg.text}</p> : null}
        <footer className="wb-row net-save ai-dialog__foot">
          {s && !s.found ? (
            <>
              <button type="button" className="ui-button ui-button--ghost ui-button--md" title={t("FLOW does not ask again at start; ffmpeg can still be set up in the settings menu.")} onClick={never}>
                {t("Don't ask again")}
              </button>
              <button type="button" className="ui-button ui-button--ghost ui-button--md" onClick={later}>
                {t("Later")}
              </button>
            </>
          ) : (
            <button type="button" className="ui-button ui-button--ghost ui-button--md" onClick={onClose}>
              {t("Close")}
            </button>
          )}
        </footer>
      </div>
      {picking && roots ? (
        <FilePicker
          mode="tool"
          start=""
          roots={roots}
          onCancel={() => setPicking(false)}
          onPick={(path) => {
            setPicking(false);
            void act(() => ffmpegApi.file(path), t("ffmpeg is set up. It is used for the next processing run."));
          }}
        />
      ) : null}
    </div>
  );
}
