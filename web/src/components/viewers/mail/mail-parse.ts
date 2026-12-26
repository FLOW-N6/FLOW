// Reads a mail file (`.eml` = RFC 5322, `.emlx` = Apple Mail: "<byte count>\n" + message + plist) for the
// preview: header fields, the text, the HTML source and the attachment list. Pure functions on bytes;
// nothing is rendered as HTML and nothing is loaded. The parsed record of the engine stays authoritative —
// this is only what the viewer shows for the file itself.

export const MAIL_EXTENSIONS = /\.emlx?$/i;
/** At most this much of a mail file is read for the preview. */
export const MAIL_PREVIEW_MAX_BYTES = 8 * 1024 * 1024;
const MAX_DEPTH = 8;
const MAX_PARTS = 500;

export type MailAttachment = { name: string; type: string; size: number };
export type ParsedMail = {
  from: string;
  to: string;
  cc: string;
  subject: string;
  date: string;
  text: string;
  html: string;
  /** Header lines of the message as they stand in the file. */
  headers: string;
  attachments: MailAttachment[];
};

/** Bytes as a string with one character per byte (0–255), so offsets stay byte offsets. */
function binary(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i += 0x8000) out += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return out;
}

function toBytes(bin: string): Uint8Array {
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i) & 255;
  return out;
}

function decodeCharset(bin: string, charset: string): string {
  try {
    return new TextDecoder(charset || "utf-8").decode(toBytes(bin));
  } catch {
    // label the browser does not know
    return decodeGuess(bin);
  }
}

/** Text without a declared charset: UTF-8 when valid, otherwise Windows-1252. */
function decodeGuess(bin: string): string {
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(toBytes(bin));
  } catch {
    return new TextDecoder("windows-1252").decode(toBytes(bin));
  }
}

function base64(bin: string): string {
  const clean = bin.replace(/[^A-Za-z0-9+/]/g, "");
  try {
    return atob(clean.slice(0, clean.length - (clean.length % 4 === 1 ? 1 : 0)));
  } catch {
    return "";
  }
}

function quotedPrintable(bin: string, header = false): string {
  const s = header ? bin.replace(/_/g, " ") : bin.replace(/=[ \t]*\r?\n/g, "");
  return s.replace(/=([0-9A-Fa-f]{2})/g, (_, h: string) => String.fromCharCode(parseInt(h, 16)));
}

/** RFC 2047 encoded words (`=?utf-8?Q?…?=`) in a header value. */
function decodeWords(value: string): string {
  const joined = value.replace(/(\?=)\s+(=\?)/g, "$1$2");
  const decoded = joined.replace(/=\?([^?\s]+)\?([bBqQ])\?([^?]*)\?=/g, (_, cs: string, enc: string, data: string) =>
    decodeCharset(enc.toLowerCase() === "b" ? base64(data) : quotedPrintable(data, true), cs.split("*")[0]!.toLowerCase())
  );
  // Raw 8-bit header bytes: UTF-8 when valid.
  return /[\x80-\xff]/.test(decoded) && decoded === joined ? decodeGuess(decoded) : decoded;
}

type Headers = Map<string, string[]>;

/** Splits an entity into header block and body; header lines are unfolded. */
function splitEntity(bin: string): { raw: string; headers: Headers; body: string } {
  const m = /\r?\n\r?\n/.exec(bin);
  const startsEmpty = /^\r?\n/.exec(bin);
  const raw = startsEmpty ? "" : m ? bin.slice(0, m.index) : bin;
  const body = startsEmpty ? bin.slice(startsEmpty[0].length) : m ? bin.slice(m.index + m[0].length) : "";
  const headers: Headers = new Map();
  for (const line of raw.replace(/\r?\n[ \t]+/g, " ").split(/\r?\n/)) {
    const colon = line.indexOf(":");
    if (colon <= 0) continue;
    const name = line.slice(0, colon).trim().toLowerCase();
    const list = headers.get(name) ?? [];
    list.push(line.slice(colon + 1).trim());
    headers.set(name, list);
  }
  return { raw, headers, body };
}

/** `text/plain; charset="utf-8"; name=x` → value and parameters (RFC 2231 `name*=utf-8''…` included). */
function params(value: string): { value: string; params: Record<string, string> } {
  const out: Record<string, string> = {};
  const parts = value.match(/(?:[^;"]|"(?:[^"\\]|\\.)*")+/g) ?? [];
  const continued: Record<string, string[]> = {};
  for (const p of parts.slice(1)) {
    const eq = p.indexOf("=");
    if (eq < 0) continue;
    let key = p.slice(0, eq).trim().toLowerCase();
    let v = p.slice(eq + 1).trim();
    if (v.startsWith('"') && v.endsWith('"') && v.length >= 2) v = v.slice(1, -1).replace(/\\(.)/g, "$1");
    const ext = key.endsWith("*");
    if (ext) key = key.slice(0, -1);
    const seg = /^(.*)\*(\d+)$/.exec(key);
    if (ext) {
      const q = /^([^']*)'[^']*'(.*)$/.exec(v);
      const pct = (s: string) => s.replace(/%([0-9A-Fa-f]{2})/g, (_, h: string) => String.fromCharCode(parseInt(h, 16)));
      v = q ? decodeCharset(pct(q[2]!), q[1]!.toLowerCase()) : decodeGuess(pct(v));
    }
    if (seg) (continued[seg[1]!] ??= [])[Number(seg[2])] = v;
    else out[key] = v;
  }
  for (const [k, list] of Object.entries(continued)) out[k] ??= list.join("");
  return { value: (parts[0] ?? "").trim().toLowerCase(), params: out };
}

const first = (h: Headers, name: string) => h.get(name)?.[0] ?? "";

function transferDecode(body: string, encoding: string): string {
  const e = encoding.trim().toLowerCase();
  return e === "base64" ? base64(body) : e === "quoted-printable" ? quotedPrintable(body) : body;
}

const ENTITIES: Record<string, string> = { amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " ", zwnj: "", shy: "" };

/** Without the ranges from each match of `open` to the next match of `close(match)`. An opening
 *  without an end stays as text. Linear: once an end is missing it is not searched for again (a
 *  regular expression would scan to the end of the text from every opening). */
function without(html: string, open: RegExp, close: (m: RegExpExecArray) => RegExp): string {
  const missing = new Set<string>();
  let out = "";
  let from = 0;
  for (let m = open.exec(html); m; m = open.exec(html)) {
    const end = close(m);
    if (missing.has(end.source)) continue;
    end.lastIndex = open.lastIndex;
    if (!end.exec(html)) {
      missing.add(end.source);
      continue;
    }
    out += html.slice(from, m.index);
    from = open.lastIndex = end.lastIndex;
  }
  return out + html.slice(from);
}

/** Readable text from HTML source: no tags, no scripts/styles, block ends as line breaks. Never rendered. */
export function htmlToText(html: string): string {
  // Browsers and mail programs also end a comment at `--!>`; what follows is visible text.
  const visible = without(without(html, /<!--/g, () => /--!?>/g), /<(script|style|head|title)\b/gi, (m) => new RegExp(`</${m[1]!.toLowerCase()}\\s*>`, "gi"));
  const lines = visible
    .replace(/\s+/g, " ")
    .replace(/<br\s*\/?>/gi, "\n")
    .replace(/<\/(p|div|tr|li|h[1-6]|table|blockquote)\s*>/gi, "\n");
  return without(lines, /</g, () => />/g)
    .replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (all, e: string) => {
      if (e[0] !== "#") return ENTITIES[e.toLowerCase()] ?? all;
      const code = e[1]!.toLowerCase() === "x" ? parseInt(e.slice(2), 16) : parseInt(e.slice(1), 10);
      return code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : all;
    })
    .replace(/[ \t ​‌͏﻿]+/g, " ")
    .replace(/ ?\n ?/g, "\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

type Walk = { text: string[]; html: string[]; attachments: MailAttachment[]; parts: number };

function walk(bin: string, depth: number, w: Walk): void {
  if (++w.parts > MAX_PARTS) return;
  const { headers, body } = splitEntity(bin);
  const type = params(first(headers, "content-type") || "text/plain");
  const disposition = params(first(headers, "content-disposition"));
  const name = decodeWords(disposition.params.filename ?? type.params.name ?? "");
  if (type.value.startsWith("multipart/") && type.params.boundary && depth < MAX_DEPTH) {
    const delimiter = `--${type.params.boundary}`;
    const pieces = `\n${body}`.split(`\n${delimiter}`);
    for (const piece of pieces.slice(1)) {
      if (piece.startsWith("--")) break;
      const nl = piece.indexOf("\n");
      if (nl < 0) continue;
      walk(piece.slice(nl + 1).replace(/\r?\n$/, ""), depth + 1, w);
    }
    return;
  }
  const decoded = transferDecode(body, first(headers, "content-transfer-encoding"));
  const isAttachment = disposition.value === "attachment" || (name !== "" && !type.value.startsWith("text/"));
  if (type.value === "message/rfc822" && !isAttachment && depth < MAX_DEPTH) return walk(decoded, depth + 1, w);
  if (!isAttachment && (type.value === "text/plain" || type.value === "text/html")) {
    const charset = (type.params.charset ?? "").toLowerCase();
    const text = charset ? decodeCharset(decoded, charset) : decodeGuess(decoded);
    (type.value === "text/html" ? w.html : w.text).push(text);
    return;
  }
  w.attachments.push({ name, type: type.value, size: decoded.length });
}

/** The message inside an `.emlx` (after the byte-count line, without the plist); other files entirely. */
export function messageBytes(bytes: Uint8Array): Uint8Array {
  const head = binary(bytes.subarray(0, 24));
  const m = /^\s*(\d+)\s*\r?\n/.exec(head);
  if (!m) return bytes;
  const start = m[0].length;
  return bytes.subarray(start, Math.min(bytes.length, start + Number(m[1])));
}

/** Parses a mail file; null when the bytes do not look like a message (no header lines). */
export function parseMail(bytes: Uint8Array): ParsedMail | null {
  const bin = binary(messageBytes(bytes));
  const top = splitEntity(bin);
  if (!["from", "to", "subject", "date", "received", "message-id", "mime-version", "content-type"].some((h) => top.headers.has(h))) return null;
  const w: Walk = { text: [], html: [], attachments: [], parts: 0 };
  walk(bin, 0, w);
  const html = w.html.join("\n\n");
  const text = w.text.join("\n\n").replace(/\r\n/g, "\n").trim() || htmlToText(html);
  const h = (name: string) => decodeWords((top.headers.get(name) ?? []).join(", "));
  return {
    from: h("from"),
    to: h("to"),
    cc: h("cc"),
    subject: h("subject"),
    date: h("date"),
    text,
    html,
    headers: decodeGuess(top.raw).replace(/\r\n/g, "\n"),
    attachments: w.attachments
  };
}
