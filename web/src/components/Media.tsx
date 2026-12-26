import { memo, useEffect, useRef, useState, type ReactNode } from "react";
import { api, type MediaRef } from "../adapter";
import { formatBytes, shortHash } from "../format";
import { useThumb } from "../hooks";
import { useApp, useIsUnblurred } from "../state";
import { DownloadSmall, Svg } from "../icons";
import type { MenuEntry } from "./Toolbar";
import { t } from "../i18n";
import { HexView } from "./viewers/HexView";
import { ImageStage } from "./viewers/ImageStage";
import { AudioPlayer, VideoFilmstripPlayer } from "./viewers/MediaPlayers";
import { TextPreview } from "./viewers/TextPreview";
import { MailPreview } from "./viewers/mail/MailPreview";
import { DocxPreview, IworkPane } from "./viewers/lazy";
import { browserCanShowImage, mediaDownload, mediaDownloadName, mediaFileName, mediaKind, officeFlavor, type MediaKind } from "./viewers/media-kind";

/** Hash and path instead of content (blocked or not available). */
export function MediaPlaceholder({ m, reason }: { m: MediaRef; reason: string }) {
  return (
    <div className={m.blocked ? "wb-media-placeholder wb-media-placeholder--blocked" : "wb-media-placeholder"} title={`${reason}\nSHA-256 ${m.sha256}\n${m.path ?? ""}`}>
      {/* One calm sentence; hashes and path stand as fields below the medium (and in the tooltip). */}
      <KindIcon m={m} kind={mediaKind(m)} />
      <span className="wb-media-placeholder__text">
        <strong>{reason}</strong>
        <span>{mediaFileName(m) ?? m.path ?? t("Path unknown")}</span>
      </span>
    </div>
  );
}

let playing: { audio: HTMLAudioElement; stop: () => void } | null = null;

/** Play button of an audio file in a list; one file plays at a time. Without the original the button is off. */
export function PlayButton({ m }: { m: MediaRef | undefined }) {
  const [on, setOn] = useState(false);
  const url = m ? api.mediaUrl(m) : null;
  /** Audio started by this button: on unmount only that one stops, not one another button started since. */
  const mine = useRef<HTMLAudioElement | null>(null);
  useEffect(
    () => () => {
      if (playing && playing.audio === mine.current) playing.stop();
    },
    []
  );
  const toggle = () => {
    if (on) {
      playing?.stop();
      return;
    }
    playing?.stop();
    if (!url) return;
    const audio = new Audio(url);
    mine.current = audio;
    const stop = () => {
      audio.pause();
      setOn(false);
      if (playing?.audio === audio) playing = null;
    };
    audio.addEventListener("ended", stop);
    audio.addEventListener("error", stop);
    playing = { audio, stop };
    setOn(true);
    void audio.play().catch(stop);
  };
  const label = !url ? t("Original not available (neither in media store nor image)") : on ? t("Stop") : t("Play");
  return (
    <button
      type="button"
      className={on ? "play-button play-button--on" : "play-button"}
      disabled={!url}
      aria-label={label}
      title={label}
      onClick={(e) => {
        e.stopPropagation();
        toggle();
      }}
    >
      <svg viewBox="0 0 10 10" aria-hidden="true">{on ? <path d="M2 2h6v6H2z" /> : <path d="M2.5 1.2 8.6 5 2.5 8.800z" />}</svg>
    </button>
  );
}

/** Entry for the three-dot menu: media visible by default, blurred here for the session. */
export function useBlurMenuEntry(): MenuEntry {
  const { unblurAll, setUnblurAll } = useApp();
  return {
    kind: "item",
    label: t("Blur media"),
    checked: !unblurAll,
    title: t("Applies until FLOW Explore restarts; hash set matches stay blocked."),
    onSelect: () => setUnblurAll(!unblurAll)
  };
}

/** Reveal a single image or document or show it blurred again; only in the large view and only
 *  while media are shown blurred. */
export function EyeButton({ m, on, doc }: { m: MediaRef; on: boolean; doc?: boolean }) {
  const { unblurImage, unblurAll } = useApp();
  if (unblurAll && on) return null;
  const label = on ? t("Blur again") : doc ? t("Reveal this document") : t("Reveal this image");
  return (
    <button
      type="button"
      className="wb-unblur"
      title={label}
      aria-label={label}
      onClick={(e) => {
        e.stopPropagation();
        unblurImage(m, !on);
      }}
    >
      <Svg size={15} strokeWidth={2}>
        {on ? (
          <>
            <path d="M3 3l18 18" />
            <path d="M10.6 10.6a2 2 0 0 0 2.8 2.8" />
            <path d="M9.9 5.1A9.8 9.8 0 0 1 12 5c5 0 9 4.5 10 7-0.4 1-1.3 2.4-2.6 3.7M6.6 6.6C4.4 8 2.9 10.2 2 12c1 2.5 5 7 10 7 1.7 0 3.3-.5 4.6-1.3" />
          </>
        ) : (
          <>
            <path d="M2 12c1-2.5 5-7 10-7s9 4.5 10 7c-1 2.5-5 7-10 7S3 14.5 2 12Z" />
            <circle cx="12" cy="12" r="3" />
          </>
        )}
      </Svg>
      <span>{on ? t("Blur") : t("Reveal")}</span>
    </button>
  );
}

/** Type icon for tiles without thumbnail (gallery, attachments). */
function KindIcon({ m, kind }: { m: MediaRef; kind: MediaKind }) {
  const sheet = (
    <>
      <path d="M7 3.5h7l4 4V20a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 6 20V5A1.5 1.5 0 0 1 7.5 3.5Z" />
      <path d="M14 3.5V8h4" />
    </>
  );
  switch (kind) {
    case "image":
      return (
        <Svg>
          <rect x="3.5" y="5" width="17" height="14" rx="2" />
          <circle cx="9" cy="10" r="1.6" />
          <path d="m4 17 5-5 4 4 2.5-2.5L20 18" />
        </Svg>
      );
    case "video":
      return (
        <Svg>
          <rect x="3" y="6" width="13" height="12" rx="2" />
          <path d="m16 10.5 5-3v9l-5-3" />
        </Svg>
      );
    case "audio":
      return (
        <Svg>
          <path d="M9 18V6l11-2v12" />
          <circle cx="6.5" cy="18" r="2.5" />
          <circle cx="17.5" cy="16" r="2.5" />
        </Svg>
      );
    case "pdf":
      return (
        <Svg>
          {sheet}
          <path d="M9 13.5h1.5a1.25 1.25 0 0 0 0-2.5H9v5" />
          <path d="M13.5 11v5h1a2.5 2.5 0 0 0 0-5Z" />
        </Svg>
      );
    case "docx":
    case "iwork":
    case "office": {
      const flavor = officeFlavor(m);
      return (
        <Svg>
          {sheet}
          {flavor === "spreadsheet" ? (
            <>
              <path d="M9 12h6v6H9z" />
              <path d="M9 15h6M12 12v6" />
            </>
          ) : flavor === "presentation" ? (
            <>
              <rect x="9" y="12" width="6" height="4.5" rx="0.5" />
              <path d="M12 16.5V18" />
            </>
          ) : (
            <>
              <path d="M9 12h6" />
              <path d="M9 15h6" />
              <path d="M9 18h4" />
            </>
          )}
        </Svg>
      );
    }
    case "text":
      return (
        <Svg>
          {sheet}
          <path d="M9 13h6" />
          <path d="M9 17h4.5" />
        </Svg>
      );
    default:
      return <Svg>{sheet}</Svg>;
  }
}

/** Short label on the tile: file extension, otherwise the type. */
function kindLabel(m: MediaRef, kind: MediaKind): string {
  const ext = /\.([a-z0-9]{1,5})$/i.exec(mediaFileName(m) ?? "")?.[1];
  if (ext) return ext.toUpperCase();
  return { image: "IMG", video: "VIDEO", audio: "AUDIO", pdf: "PDF", docx: "DOCX", office: "OFFICE", iwork: "IWORK", mail: "MAIL", text: "TXT", other: "" }[kind] || (m.mime ?? t("File"));
}

/** Tile/thumbnail: visible by default (blurred only via the three-dot menu), hash-set hits
 *  blocked; without an image a type icon. No button on the tile. */
export const MediaThumb = memo(function MediaThumb({ m, title, className }: { m: MediaRef | undefined; title: string; className?: string }) {
  // `memo` and only the blur context: the gallery redraws on every scroll event; tiles
  // whose medium stays the same are then skipped.
  const isUnblurred = useIsUnblurred();
  const thumb = useThumb(m);
  if (!m) return <span className="media-gallery__placeholder-name">{title}</span>;
  const kind = mediaKind(m);
  // Tile without content: icon, file name and the reason. Hashes and path are in the tooltip and in
  // the detail area, not on the tile.
  const quiet = (reason: string, mod: string) => (
    <span className={["media-gallery__placeholder", `media-gallery__placeholder--${mod}`, className ?? ""].filter(Boolean).join(" ")} title={`${reason}\nSHA-256 ${m.sha256}${m.md5 ? `\nMD5 ${m.md5}` : ""}\n${m.path ?? ""}`}>
      <KindIcon m={m} kind={kind} />
      <span className="media-gallery__placeholder-name">{mediaFileName(m) ?? title}</span>
      <span className="media-gallery__placeholder-reason">{reason}</span>
    </span>
  );
  if (m.blocked) return quiet(t("Hash set match"), "blocked");
  const on = isUnblurred(m);
  // Original only for images the browser can show; HEIC & co. only via the thumbnail.
  const src = thumb ?? (kind === "image" && browserCanShowImage(m) ? api.mediaUrl(m) : null);
  if (!src) {
    if (kind === "image" && m.available === null) return quiet(t("Not available"), "missing");
    const label = kindLabel(m, kind);
    return (
      <span className={["media-gallery__placeholder", className ?? ""].filter(Boolean).join(" ")} title={`${m.mime ?? t("unknown")}\n${m.path ?? ""}`}>
        <KindIcon m={m} kind={kind} />
        <span className="media-gallery__placeholder-type">{label}</span>
        <span className="media-gallery__placeholder-name">{mediaFileName(m) ?? title}</span>
      </span>
    );
  }
  return (
    <span className={["wb-blurbox", on ? "" : "wb-blurbox--blurred", className ?? ""].filter(Boolean).join(" ")}>
      <img alt={title} decoding="async" loading="lazy" src={src} />
    </span>
  );
});

/** Download button for the original ("asset-link"). */
/**
 * PDF in the browser's built-in viewer. The plugin frame likes to grab keyboard focus after loading (e.g. the
 * password prompt of an encrypted PDF); then shortcuts (Ctrl+K) no longer reach the app.
 * If the frame holds focus shortly after loading, it goes back to the page — a click into the PDF
 * gives it back.
 */
function PdfFrame({ title, url }: { title: string; url: string }) {
  const ref = useRef<HTMLIFrameElement>(null);
  const onLoad = () => {
    let n = 0;
    const tick = () => {
      if (ref.current && document.activeElement === ref.current) {
        ref.current.blur();
        window.focus();
      }
      if (++n < 10) window.setTimeout(tick, 200);
    };
    tick();
  };
  return <iframe ref={ref} title={title} src={url} referrerPolicy="no-referrer" onLoad={onLoad} />;
}

function DownloadLink({ m, url }: { m: MediaRef; url: string }) {
  const dl = mediaDownload(m, api);
  return (
    <div className="asset-link-row">
      <a className="asset-link" href={dl?.href ?? url} download={dl?.name ?? mediaDownloadName(m)} title={t("Download original")}>
        <DownloadSmall />
        &nbsp;{t("Download original")}
      </a>
    </div>
  );
}

/** Thumbnail of a document or video; blurred only if chosen in the menu. */
function BlurredThumb({ m, thumb }: { m: MediaRef; thumb: string }) {
  const { isUnblurred } = useApp();
  const on = isUnblurred(m);
  return (
    <div className={on ? "wb-blurbox wb-blurbox--doc" : "wb-blurbox wb-blurbox--doc wb-blurbox--blurred"}>
      <img className="document-thumb" src={thumb} alt={t("Preview image")} />
      <EyeButton m={m} on={on} />
    </div>
  );
}

/** Fallback without browser preview: hint, thumbnail and download (or hash and path). */
function DocumentFallback({ m, url, thumb, reason }: { m: MediaRef; url: string | null; thumb: string | null; reason: string }) {
  const unavailable = t("Original not available (neither in media store nor image)");
  return (
    <div className="viewer-stack">
      {/* Without the original the placeholder says why; the same sentence is not repeated above it. */}
      {url || reason !== unavailable ? (
        <p className="office-pane__notice" role="status">
          {reason}
        </p>
      ) : null}
      {thumb ? <BlurredThumb m={m} thumb={thumb} /> : null}
      {url ? <DownloadLink m={m} url={url} /> : <MediaPlaceholder m={m} reason={unavailable} />}
    </div>
  );
}

/** Compact download of one medium's original (under every medium, whatever its kind); nothing
 *  when it is blocked or not available. */
export function MediaDownload({ m }: { m: MediaRef }) {
  const dl = mediaDownload(m, api);
  if (!dl) return null;
  return (
    <a className="st-btn st-btn--small" href={dl.href} download={dl.name} title={t("Download original")}>
      <DownloadSmall />
      &nbsp;{t("Download original")}
    </a>
  );
}

/** Image in the image stage (zoom, pan, rotate); blurred only if chosen in the menu. */
function ImageView({ m, url, thumb, children }: { m: MediaRef; url: string | null; thumb: string | null; children?: (src: string) => ReactNode }) {
  const { isUnblurred } = useApp();
  const [failed, setFailed] = useState(false);
  const [thumbFailed, setThumbFailed] = useState(false);
  /** The server refused the content (hash set match): the file list does not know that beforehand. */
  const [refused, setRefused] = useState(false);
  useEffect(() => {
    setFailed(false);
    setThumbFailed(false);
    setRefused(false);
  }, [m.sha256]);
  // An <img> does not tell why it stayed empty: ask once, only after a failure.
  useEffect(() => {
    if (!(failed || thumbFailed) || !url || api.mode !== "server") return;
    const ac = new AbortController();
    fetch(url, { headers: { Range: "bytes=0-0" }, signal: ac.signal })
      .then((r) => {
        void r.body?.cancel();
        if (r.status === 403) setRefused(true);
      })
      .catch(() => undefined);
    return () => ac.abort();
  }, [failed, thumbFailed, url]);
  const native = browserCanShowImage(m);
  // HEIC and other formats the browser cannot show: the thumbnail counts as the image.
  const src = native && !failed && url ? url : thumbFailed ? null : thumb;
  if (refused) return <MediaPlaceholder m={{ ...m, blocked: true }} reason={t("Hash set match: reveal blocked")} />;
  if (!src) {
    const reason = !native && url ? t("The browser cannot display {mime}, no thumbnail available", { mime: m.mime ?? t("Format") }) : m.available === null || failed ? t("Original not available (neither in media store nor image)") : (m.mime ?? t("File"));
    return <MediaPlaceholder m={m} reason={reason} />;
  }
  const on = isUnblurred(m);
  const note = src === thumb && src !== url ? (native ? t("Thumbnail (original not available)") : t("Thumbnail — the browser cannot display {mime}", { mime: m.mime ?? t("Format") })) : null;
  return (
    <div className={on ? "wb-blurbox wb-blurbox--stage" : "wb-blurbox wb-blurbox--stage wb-blurbox--blurred"}>
      {children ? (
        children(src)
      ) : (
        <ImageStage resetKey={`${m.sha256}:${src}`} label={mediaFileName(m) ?? t("Picture")} leading={note}>
          <img className="asset-preview asset-preview--image" src={src} alt={m.sha256} onError={() => (src === url ? setFailed(true) : setThumbFailed(true))} />
        </ImageStage>
      )}
      <EyeButton m={m} on={on} />
    </div>
  );
}

/**
 * Large view in the viewer by media type: image with zoom, video with filmstrip,
 * audio, PDF in the browser's built-in viewer, DOCX via docx-preview, mail files, text, otherwise hex. Hash-set hits
 * stay blocked; images, videos, thumbnails, PDF pages and the images in documents are visible
 * unless "blurred" is chosen in the menu.
 */
export function MediaStage({ m, children }: { m: MediaRef; children?: (src: string) => ReactNode }) {
  const { isUnblurred } = useApp();
  const url = api.mediaUrl(m);
  const thumb = useThumb(m);
  if (m.blocked) return <MediaPlaceholder m={m} reason={t("Hash set match: reveal blocked")} />;
  const kind = mediaKind(m);
  const unavailable = t("Original not available (neither in media store nor image)");

  switch (kind) {
    case "image":
      return <ImageView m={m} url={url} thumb={thumb} children={children} />;
    case "audio":
      if (!url) return <MediaPlaceholder m={m} reason={unavailable} />;
      // Cover/preview image is an image and follows the blur setting, hence not as `poster`.
      return (
        <div className="viewer-stack">
          {thumb ? <BlurredThumb m={m} thumb={thumb} /> : null}
          <AudioPlayer src={url} size={m.size} />
        </div>
      );
    case "video": {
      // Without the original: the stored filmstrip (schema 9), otherwise the preview image.
      if (!url && !m.frames?.length) return thumb ? <DocumentFallback m={m} url={null} thumb={thumb} reason={unavailable} /> : <MediaPlaceholder m={m} reason={unavailable} />;
      const on = isUnblurred(m);
      return (
        <div className={on ? "wb-blurbox wb-blurbox--video" : "wb-blurbox wb-blurbox--video wb-blurbox--blurred"}>
          <VideoFilmstripPlayer m={m} src={url} missing={unavailable} />
          <EyeButton m={m} on={on} />
        </div>
      );
    }
    case "pdf":
      if (!url) return <DocumentFallback m={m} url={null} thumb={thumb} reason={unavailable} />;
      // Browser's built-in PDF viewer in an iframe, without `sandbox` (Chrome does not show PDFs in
      // sandboxed frames). Secured by the server: `/media` answers with
      // `Content-Security-Policy: sandbox` and `nosniff`. In the HTML export these headers are missing and the
      // export CSP forbids frames — there thumbnail and download.
      if (api.mode === "export") return <DocumentFallback m={m} url={url} thumb={thumb} reason={t("PDF preview is not possible in the HTML export — download the original and open it separately.")} />;
      // The pages are pictures: the whole frame is blurred. Only the class changes, so that the
      // viewer keeps its page when the blur is switched.
      return (
        <div className="viewer-stack">
          <div className={isUnblurred(m) ? "wb-blurbox wb-blurbox--frame" : "wb-blurbox wb-blurbox--frame wb-blurbox--blurred"}>
            <div className="document-frame">
              <PdfFrame title={t("PDF preview")} url={url} />
            </div>
            <EyeButton m={m} on={isUnblurred(m)} doc />
          </div>
          <DownloadLink m={m} url={url} />
        </div>
      );
    case "docx":
      if (!url) return <DocumentFallback m={m} url={null} thumb={thumb} reason={unavailable} />;
      return (
        <div className="viewer-stack">
          <DocxPreview url={url} size={m.size} blurred={!isUnblurred(m)} eye={<EyeButton m={m} on={isUnblurred(m)} doc />} fallback={<DocumentFallback m={m} url={url} thumb={thumb} reason={mediaSummary(m)} />} />
          <DownloadLink m={m} url={url} />
        </div>
      );
    case "iwork":
      if (!url) return <DocumentFallback m={m} url={null} thumb={thumb} reason={unavailable} />;
      return (
        <div className="viewer-stack">
          {thumb ? <BlurredThumb m={m} thumb={thumb} /> : null}
          <IworkPane url={url} blurred={!isUnblurred(m)} eye={thumb ? null : <EyeButton m={m} on={isUnblurred(m)} doc />} />
          <DownloadLink m={m} url={url} />
        </div>
      );
    case "office":
      return <DocumentFallback m={m} url={url} thumb={thumb} reason={t("No browser preview for this format ({mime}).", { mime: m.mime ?? t("unknown") })} />;
    case "text":
      return url ? <TextPreview url={url} size={m.size} /> : <MediaPlaceholder m={m} reason={unavailable} />;
    case "mail":
      // The message read from the file itself; what is not a readable message is shown as hex.
      return url ? <MailPreview url={url} size={m.size} fallback={<HexView url={url} size={m.size} />} /> : <MediaPlaceholder m={m} reason={unavailable} />;
    default:
      if (!url) return <MediaPlaceholder m={m} reason={m.available === null ? unavailable : (m.mime ?? t("File"))} />;
      return (
        <div className="viewer-stack">
          {thumb ? <BlurredThumb m={m} thumb={thumb} /> : null}
          <HexView url={url} size={m.size} />
        </div>
      );
  }
}

/** How a medium's path was matched to its file (ADR 0012); null for embedded
 *  blobs and case files before schema 4. File name only is the weakest match. */
export function mediaMatch(m: MediaRef): string | null {
  switch (m.match) {
    case "exact":
      return t("matched by exact path");
    case "ancestor":
      return t("matched relative to the source file");
    case "name":
      return (m.candidates ?? 1) > 1 ? t("matched by file name ({n} candidates)", { n: m.candidates ?? 0 }) : t("matched by file name");
    default:
      return null;
  }
}

export function mediaSummary(m: MediaRef): string {
  const how = mediaMatch(m);
  return `${m.mime ?? t("unknown")} · ${formatBytes(m.size)} · SHA-256 ${shortHash(m.sha256)}${how ? ` · ${how}` : ""}`;
}
