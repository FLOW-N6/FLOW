// Media type from the MIME type of the catalog/backend: determines the viewer, gallery icon and whether the
// browser can display the original itself.
import type { MediaRef } from "../../adapter";
import { MAIL_EXTENSIONS } from "./mail/mail-parse";

export type MediaKind = "image" | "video" | "audio" | "pdf" | "docx" | "office" | "iwork" | "mail" | "text" | "other";

/** Image formats that common browsers display in <img>; not HEIC/HEIF, TIFF, RAW etc. */
const BROWSER_IMAGES = new Set(["image/jpeg", "image/jpg", "image/pjpeg", "image/png", "image/apng", "image/gif", "image/webp", "image/avif", "image/bmp", "image/x-ms-bmp", "image/svg+xml", "image/x-icon", "image/vnd.microsoft.icon"]);

const mimeOf = (m: MediaRef) => (m.mime ?? "").toLowerCase().split(";")[0]!.trim();

export function mediaKind(m: MediaRef): MediaKind {
  const mime = mimeOf(m);
  // Mail files (.eml, Apple Mail .emlx): the content has no magic bytes — an .emlx starts with a byte
  // count — so the type is empty or plain text and the file name decides.
  if (mime === "message/rfc822" || ((mime === "" || mime === "text/plain" || mime === "application/octet-stream") && MAIL_EXTENSIONS.test(m.path ?? ""))) return "mail";
  if (mime.startsWith("image/")) return "image";
  if (mime.startsWith("video/")) return "video";
  if (mime.startsWith("audio/")) return "audio";
  if (mime === "application/pdf") return "pdf";
  // iWork (Pages, Numbers, Keynote): package, media and text excerpt in a dedicated viewer.
  if (mime.startsWith("application/vnd.apple.") || mime.startsWith("application/x-iwork-")) return "iwork";
  // DOCX family (also template and macro-enabled): docx-preview reads the WordprocessingML package.
  if (mime.startsWith("application/vnd.openxmlformats-officedocument.wordprocessingml.") || mime === "application/vnd.ms-word.document.macroenabled.12" || mime === "application/vnd.ms-word.template.macroenabled.12") return "docx";
  if (
    mime.startsWith("application/vnd.openxmlformats-officedocument.") ||
    mime.startsWith("application/vnd.oasis.opendocument.") ||
    mime.startsWith("application/vnd.ms-") ||
    mime === "application/msword" ||
    mime === "application/rtf"
  )
    return "office";
  if (mime.startsWith("text/") || mime === "application/json" || mime === "application/xml") return "text";
  return "other";
}

/** Can the browser show the original image itself? */
export function browserCanShowImage(m: MediaRef): boolean {
  return BROWSER_IMAGES.has(mimeOf(m));
}

/** Subtype of an Office document for the icon: text, spreadsheet or presentation. */
export function officeFlavor(m: MediaRef): "document" | "spreadsheet" | "presentation" {
  const mime = mimeOf(m);
  if (/spreadsheet|excel|sheet|numbers/.test(mime)) return "spreadsheet";
  if (/presentation|powerpoint|keynote/.test(mime)) return "presentation";
  return "document";
}

/** Name of a downloaded original (decision D7b): the first 8 hex digits of its SHA-256, then the
 *  original file name (`086e8c2d_tides.pdf`): unique and traceable to its hash in an export
 *  folder, and it opens with the right program. Without a file name the full hash. */
export function mediaDownloadName(m: MediaRef): string {
  const name = mediaFileName(m);
  return name ? `${m.sha256.slice(0, 8)}_${name}` : m.sha256;
}

/** Link target and `download` name of an original; null when it cannot be served. */
export function mediaDownload(m: MediaRef, api: { mediaUrl(m: MediaRef): string | null; mediaDownloadUrl?(m: MediaRef, name: string): string | null }): { href: string; name: string } | null {
  if (m.blocked) return null;
  const name = mediaDownloadName(m);
  const href = api.mediaDownloadUrl ? api.mediaDownloadUrl(m, mediaFileName(m) ?? "") : api.mediaUrl(m);
  return href ? { href, name } : null;
}

/** File name from the path in the image (for tile and download). */
export function mediaFileName(m: MediaRef): string | null {
  const name = m.path?.split(/[\\/]/).pop();
  return name ? name : null;
}
