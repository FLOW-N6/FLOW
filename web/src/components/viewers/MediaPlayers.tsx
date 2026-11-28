// Audio and video players with filmstrip, adapted to Preact and i18n.
//
// The filmstrip stills are computed by the run with ffmpeg (case file from schema 9, with their
// time in the video); they are available even without a playable original. Older case files have none: then
// they are made in the browser from the original (a second, invisible <video>, seek to the time,
// copy into a <canvas>); if the browser cannot decode the video, there is no filmstrip.
import { useEffect, useRef, useState } from "react";
import { api, type MediaRef } from "../../adapter";
import { t } from "../../i18n";
import { formatElapsed } from "../../format";

/** Stills per video. */
export const FILMSTRIP_FRAME_COUNT = 10;
/** Number of stills the filmstrip shows by default (slider: 1 to 10). */
export const FILMSTRIP_DEFAULT_VISIBLE = 5;
/** Below this duration the still times carry tenths of a second. */
const FILMSTRIP_TENTHS_BELOW_SECONDS = 20;
/** Width of the stills in pixels (tile 128 px, double density). */
const FRAME_WIDTH = 256;
/** A seek that does not finish within this time ends the filmstrip. */
const SEEK_TIMEOUT_MS = 8000;

function clampSeconds(value: number, durationSeconds: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.max(0, Math.min(value, Math.max(durationSeconds - 0.05, 0)));
}

/** Seconds from the start of the video for still `frameIndex`: evenly spaced, 8 % margin (at most 3 s). */
export function filmstripFrameSeconds(durationSeconds: number | null | undefined, frameIndex: number, frameCount: number = FILMSTRIP_FRAME_COUNT): number | null {
  if (typeof durationSeconds !== "number" || !Number.isFinite(durationSeconds) || durationSeconds <= 0) return null;
  if (!Number.isInteger(frameIndex) || frameIndex < 0 || frameIndex >= frameCount) return null;
  if (durationSeconds <= 0.1) return 0;
  let startPad = Math.min(Math.max(durationSeconds * 0.08, 0), 3);
  let endPad = startPad;
  if (durationSeconds - startPad - endPad <= 0.1) {
    startPad = 0;
    endPad = 0;
  }
  const usable = Math.max(durationSeconds - startPad - endPad, 0);
  if (frameCount === 1) return clampSeconds(startPad, durationSeconds);
  return clampSeconds(startPad + usable * (frameIndex / Math.max(frameCount - 1, 1)), durationSeconds);
}

/** „1:07“ or „1:02:07“; with `tenths` „0:00,3“. */
export function formatVideoPosition(seconds: number, options: { tenths?: boolean } = {}): string {
  const safe = Math.max(0, Number.isFinite(seconds) ? seconds : 0);
  if (!options.tenths) return formatElapsed(safe);
  const tenths = Math.floor(safe * 10 + 1e-6) % 10;
  return `${formatElapsed(safe + 1e-7)},${tenths}`;
}

/** Largest recording whose waveform is drawn: it is decoded completely in the browser. */
const WAVEFORM_MAX_BYTES = 24 * 1024 * 1024;
const WAVEFORM_BARS = 160;

/** Loudness per slice (0–1) of a recording, decoded in the browser; null when it cannot be decoded. */
function useWaveform(src: string, enabled: boolean): number[] | null {
  const [peaks, setPeaks] = useState<number[] | null>(null);
  useEffect(() => {
    setPeaks(null);
    const Ctx = window.AudioContext ?? (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!enabled || !Ctx) return;
    let alive = true;
    const ac = new AbortController();
    let ctx: AudioContext | null = null;
    void (async () => {
      try {
        const bytes = await (await fetch(src, { signal: ac.signal })).arrayBuffer();
        if (!alive || bytes.byteLength === 0 || bytes.byteLength > WAVEFORM_MAX_BYTES) return;
        ctx = new Ctx();
        const audio = await ctx.decodeAudioData(bytes);
        if (!alive) return;
        const data = audio.getChannelData(0);
        const step = Math.max(1, Math.floor(data.length / WAVEFORM_BARS));
        const out: number[] = [];
        for (let i = 0; i < WAVEFORM_BARS; i += 1) {
          let max = 0;
          const end = Math.min(data.length, (i + 1) * step);
          // Every 16th sample is enough for the shape and keeps long recordings fast.
          for (let k = i * step; k < end; k += 16) max = Math.max(max, Math.abs(data[k] ?? 0));
          out.push(max);
        }
        const top = Math.max(...out, 0.0001);
        setPeaks(out.map((v) => v / top));
      } catch {
        // Not decodable in this browser: the player stays, just without the waveform.
      } finally {
        void ctx?.close().catch(() => undefined);
      }
    })();
    return () => {
      alive = false;
      ac.abort();
    };
  }, [src, enabled]);
  return peaks;
}

/** Waveform of a recording; the played part is set off, a click moves the player there. */
function Waveform({ peaks, audio }: { peaks: number[]; audio: { current: HTMLAudioElement | null } }) {
  const [at, setAt] = useState(0);
  useEffect(() => {
    const el = audio.current;
    if (!el) return;
    const tick = () => setAt(el.duration > 0 ? el.currentTime / el.duration : 0);
    el.addEventListener("timeupdate", tick);
    el.addEventListener("seeked", tick);
    return () => {
      el.removeEventListener("timeupdate", tick);
      el.removeEventListener("seeked", tick);
    };
  }, [audio, peaks]);
  const seek = (clientX: number, box: DOMRect) => {
    const el = audio.current;
    if (!el || !(el.duration > 0)) return;
    el.currentTime = Math.min(1, Math.max(0, (clientX - box.left) / box.width)) * el.duration;
  };
  return (
    <button type="button" className="audio-waveform" aria-label={t("Waveform – click to move the player to this position")} title={t("Waveform – click to move the player to this position")} onClick={(e) => seek(e.clientX, e.currentTarget.getBoundingClientRect())}>
      <svg viewBox={`0 0 ${peaks.length} 40`} preserveAspectRatio="none" aria-hidden="true">
        {peaks.map((v, i) => {
          const h = Math.max(1, v * 38);
          return <rect key={i} className={i / peaks.length < at ? "audio-waveform__bar audio-waveform__bar--played" : "audio-waveform__bar"} x={i + 0.15} y={(40 - h) / 2} width={0.7} height={h} />;
        })}
      </svg>
    </button>
  );
}

export function AudioPlayer({ src, size }: { src: string; /** File size, when known: the waveform is only drawn for recordings up to 24 MB. */ size?: number | null }) {
  const [playable, setPlayable] = useState(true);
  useEffect(() => setPlayable(true), [src]);
  const audio = useRef<HTMLAudioElement>(null);
  const peaks = useWaveform(src, playable && typeof size === "number" && size > 0 && size <= WAVEFORM_MAX_BYTES);
  return (
    <div className="audio-player">
      {playable && peaks ? <Waveform peaks={peaks} audio={audio} /> : null}
      {playable ? (
        <audio ref={audio} className="audio-player__element" controls preload="metadata" src={src} onError={() => setPlayable(false)}>
          {t("Your browser cannot play this audio file.")}
        </audio>
      ) : (
        <div className="viewer-card">
          <h3>{t("Audio cannot be played directly")}</h3>
          <p>{t("The original content is available but could not be played in the browser.")}</p>
        </div>
      )}
    </div>
  );
}

type Frames = { status: "idle" | "running" | "done" | "failed"; urls: Array<string | null> };

/**
 * Stills from the original: a separate, muted <video> seeks to the times one after
 * another; each frame is kept as a JPEG blob URL and released again on change.
 */
function useClientFrames(src: string, duration: number | null): Frames {
  const [frames, setFrames] = useState<Frames>({ status: "idle", urls: [] });
  useEffect(() => {
    if (duration === null) return undefined;
    let alive = true;
    const urls: Array<string | null> = Array.from({ length: FILMSTRIP_FRAME_COUNT }, () => null);
    const video = document.createElement("video");
    video.muted = true;
    video.preload = "auto";
    video.playsInline = true;
    setFrames({ status: "running", urls: [...urls] });

    const seek = (seconds: number) =>
      new Promise<void>((resolve, reject) => {
        const timer = window.setTimeout(() => reject(new Error("timeout")), SEEK_TIMEOUT_MS);
        const done = (ok: boolean) => {
          window.clearTimeout(timer);
          video.removeEventListener("seeked", onSeeked);
          video.removeEventListener("error", onError);
          if (ok) resolve();
          else reject(new Error("error"));
        };
        const onSeeked = () => done(true);
        const onError = () => done(false);
        video.addEventListener("seeked", onSeeked);
        video.addEventListener("error", onError);
        video.currentTime = seconds;
      });
    const capture = () =>
      new Promise<string | null>((resolve) => {
        const w = video.videoWidth;
        const h = video.videoHeight;
        if (!w || !h) return resolve(null);
        const canvas = document.createElement("canvas");
        canvas.width = Math.min(FRAME_WIDTH, w);
        canvas.height = Math.round((canvas.width / w) * h);
        canvas.getContext("2d")?.drawImage(video, 0, 0, canvas.width, canvas.height);
        try {
          canvas.toBlob((blob) => resolve(blob ? URL.createObjectURL(blob) : null), "image/jpeg", 0.8);
        } catch {
          // Foreign origin (canvas „tainted“): no still.
          resolve(null);
        }
      });

    void (async () => {
      try {
        await new Promise<void>((resolve, reject) => {
          video.addEventListener("loadeddata", () => resolve(), { once: true });
          video.addEventListener("error", () => reject(new Error("error")), { once: true });
          video.src = src;
        });
        for (let index = 0; index < FILMSTRIP_FRAME_COUNT && alive; index += 1) {
          const seconds = filmstripFrameSeconds(video.duration || duration, index);
          if (seconds === null) break;
          await seek(seconds);
          const url = await capture();
          if (!alive) {
            if (url) URL.revokeObjectURL(url);
            break;
          }
          urls[index] = url;
          setFrames({ status: "running", urls: [...urls] });
        }
        if (alive) setFrames({ status: "done", urls: [...urls] });
      } catch {
        if (alive) setFrames({ status: urls.some(Boolean) ? "done" : "failed", urls: [...urls] });
      }
    })();

    return () => {
      alive = false;
      video.removeAttribute("src");
      video.load();
      urls.forEach((u) => u && URL.revokeObjectURL(u));
    };
  }, [src, duration]);
  return frames;
}

/** Stills from the case file (schema 9) as URLs, in frame order. */
function useStoredFrames(m: MediaRef, count: number): Frames {
  const [frames, setFrames] = useState<Frames>({ status: "idle", urls: [] });
  useEffect(() => {
    if (!count) return undefined;
    let alive = true;
    setFrames({ status: "running", urls: Array.from({ length: count }, () => null) });
    const pending = Array.from({ length: count }, (_, i) => api.frameUrl(m, i));
    void Promise.all(pending.map((p) => p.catch(() => null))).then((urls) => {
      if (alive) setFrames({ status: urls.some(Boolean) ? "done" : "failed", urls });
    });
    return () => {
      alive = false;
      // In the HTML export return the blob: URLs (only those that were actually delivered).
      pending.forEach((p, i) => void p.then(() => api.releaseThumb?.(m, i), () => undefined));
    };
  }, [m.sha256, count]);
  return frames;
}

/**
 * Video player with filmstrip. A click on a still moves the player to its position.
 * Stored stills carry their time from the run; stills extracted in the browser carry a
 * computed one (marked). Without a playable original the stored filmstrip remains
 * visible, just without seeking.
 */
export function VideoFilmstripPlayer({ m, src, missing }: { m: MediaRef; src: string | null; missing?: string }) {
  const stored = m.frames ?? [];
  const hasStored = stored.length > 0;
  const total = hasStored ? stored.length : FILMSTRIP_FRAME_COUNT;
  const [visibleFrames, setVisibleFrames] = useState(FILMSTRIP_DEFAULT_VISIBLE);
  const [playable, setPlayable] = useState(true);
  const [duration, setDuration] = useState<number | null>(null);
  const [activeFrame, setActiveFrame] = useState<number | null>(null);
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const pendingSeek = useRef<number | null>(null);
  const client = useClientFrames(src ?? "", !hasStored && src && playable ? duration : null);
  const saved = useStoredFrames(m, hasStored ? stored.length : 0);
  const frames = hasStored ? saved : client;

  useEffect(() => {
    setVisibleFrames(FILMSTRIP_DEFAULT_VISIBLE);
    setPlayable(true);
    setDuration(null);
    setActiveFrame(null);
    pendingSeek.current = null;
  }, [src, m.sha256]);

  const visibleCount = Math.min(Math.max(visibleFrames, 1), total);
  const playerActive = Boolean(src) && playable;
  /** Time (s) of the still: stored or computed from the duration. */
  const frameSeconds = (index: number) => (hasStored ? (stored[index] ?? 0) / 1000 : filmstripFrameSeconds(duration, index));

  const seekTo = (index: number) => {
    const video = videoRef.current;
    if (!video) return;
    const sekunden = frameSeconds(index);
    if (sekunden === null) {
      // No duration yet: seek as soon as the metadata is there.
      pendingSeek.current = index;
      if (video.readyState === 0) video.load();
      return;
    }
    pendingSeek.current = null;
    video.currentTime = sekunden;
    setActiveFrame(index);
  };

  const onLoadedMetadata = () => {
    const video = videoRef.current;
    if (!video) return;
    setDuration(Number.isFinite(video.duration) && video.duration > 0 ? video.duration : null);
    if (pendingSeek.current !== null && (hasStored || (Number.isFinite(video.duration) && video.duration > 0))) {
      const index = pendingSeek.current;
      pendingSeek.current = null;
      const sekunden = hasStored ? (stored[index] ?? 0) / 1000 : filmstripFrameSeconds(video.duration, index);
      if (sekunden !== null) {
        video.currentTime = sekunden;
        setActiveFrame(index);
      }
    }
  };

  // Active still: the last one whose time the playback position has reached.
  const onTimeUpdate = () => {
    const video = videoRef.current;
    if (!video) return;
    let aktiv: number | null = null;
    for (let index = 0; index < total; index += 1) {
      const sekunden = frameSeconds(index);
      if (sekunden !== null && sekunden <= video.currentTime + 0.05) aktiv = index;
    }
    setActiveFrame((current) => (current === aktiv ? current : aktiv));
  };

  // Length for the tenths of a second: player, otherwise the last stored still.
  const span = duration ?? (hasStored ? (stored[stored.length - 1] ?? 0) / 1000 : 0);
  const showStrip = hasStored ? frames.status !== "failed" : playerActive && duration !== null && frames.status !== "failed";

  return (
    <div className="video-filmstrip">
      {src && playable ? (
        <div className="video-player">
          <video
            key={src}
            ref={videoRef}
            className="asset-preview asset-preview--video"
            controls
            preload="metadata"
            src={src}
            onError={() => setPlayable(false)}
            onLoadedMetadata={onLoadedMetadata}
            onDurationChange={onLoadedMetadata}
            onTimeUpdate={onTimeUpdate}
            onSeeked={onTimeUpdate}
          />
        </div>
      ) : src ? (
        <div className="viewer-card">
          <h3>{t("Video cannot be played directly")}</h3>
          <p>{t("The original content is available but could not be played directly in the browser.")}</p>
        </div>
      ) : (
        <div className="viewer-card">
          <p>{missing ?? t("Original not available (neither in media store nor image)")}</p>
        </div>
      )}
      {showStrip ? (
        <>
          <div className="video-filmstrip__header">
            <div>
              <strong>{t("Filmstrip")}</strong>
              <span>
                {playerActive
                  ? t("{n} of {total} stills visible — click jumps to that position in the player", { n: visibleCount, total })
                  : t("{n} of {total} stills visible", { n: visibleCount, total })}
              </span>
            </div>
            <label className="video-filmstrip__slider">
              <span>{t("Count")}</span>
              <input type="range" min="1" max={String(total)} value={visibleCount} onInput={(event) => setVisibleFrames(Number((event.target as HTMLInputElement).value))} />
              <strong>{visibleCount}</strong>
            </label>
          </div>
          <div className="video-filmstrip__row">
            {Array.from({ length: visibleCount }, (_, index) => {
              const sekunden = frameSeconds(index);
              const position = sekunden !== null ? formatVideoPosition(sekunden, { tenths: span < FILMSTRIP_TENTHS_BELOW_SECONDS }) : null;
              const url = frames.urls[index];
              const picture = url ? (
                <img className="video-filmstrip__frame" src={url} alt={t("Video still {n}", { n: index + 1 })} />
              ) : (
                <div className="video-filmstrip__frame video-filmstrip__frame--error">{frames.status === "running" ? "…" : t("No preview")}</div>
              );
              return (
                <figure key={index} className={activeFrame === index ? "video-filmstrip__frame-card video-filmstrip__frame-card--active" : "video-filmstrip__frame-card"}>
                  {playerActive ? (
                    <button
                      type="button"
                      className="video-filmstrip__frame-button"
                      onClick={() => seekTo(index)}
                      title={position ? t("Jump to this position in the player ({position})", { position }) : t("Jump to this position in the player")}
                      aria-current={activeFrame === index ? "true" : undefined}
                    >
                      {picture}
                    </button>
                  ) : (
                    picture
                  )}
                  <figcaption>
                    {t("Frame {n}", { n: index + 1 })}
                    {position ? (
                      hasStored ? (
                        <span title={t("Position of the still in the video")}>{` · ${position}`}</span>
                      ) : (
                        <>
                          {" · "}
                          <span className="enriched enriched--bare" title={t("computed: position of the still in the video, from frame number and duration (evenly spaced, 8 % margin)")}>
                            <span className="enriched__mark" aria-hidden="true">
                              ✦
                            </span>
                            {position}
                          </span>
                        </>
                      )
                    ) : null}
                  </figcaption>
                </figure>
              );
            })}
          </div>
        </>
      ) : null}
    </div>
  );
}
