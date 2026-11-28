// Read iWork documents (Pages, Numbers, Keynote) in the browser — read-only, without dependencies.
//
// An iWork document is a ZIP package: `Index/*.iwa` (object archives), `Data/*` (embedded
// media), `preview*.jpg`/`QuickLook/Thumbnail.jpg` and `Metadata/*`. IWA is a sequence of
// Snappy blocks (custom framing without checksum); inside are protobuf objects, each with an
// `ArchiveInfo` (identifier, message type, length) before the payload.
//
// Text: paragraphs are in type 2001 (text storage, field 3 = text), table cell values in type
// 6005 (data list, entries in field 3 with a string in field 3). The type numbers are not
// published but derived from the format — the text output is therefore a best-effort excerpt,
// not a page-faithful rendering. The older XML format (`index.xml[.gz]`) is read as
// plain text.

export type ZipEntry = { name: string; method: number; compressed: number; size: number; crc: number; localOffset: number };

const u16 = (b: Uint8Array, o: number) => b[o]! | (b[o + 1]! << 8);
const u32 = (b: Uint8Array, o: number) => (b[o]! | (b[o + 1]! << 8) | (b[o + 2]! << 16) | (b[o + 3]! << 24)) >>> 0;
const u64 = (b: Uint8Array, o: number) => u32(b, o) + u32(b, o + 4) * 2 ** 32;
const utf8 = new TextDecoder("utf-8", { fatal: false });

// The package is an exhibit and may be crafted: the number of entries and unpacked sizes are
// limited (model: `office/zip-budget.ts`). Real IWA blocks unpack to at most 64 KiB.
/** Maximum number of entries in the central directory; more counts as crafted. */
export const IWORK_MAX_ENTRIES = 50_000;
/** Maximum declared size of a Snappy block. */
const SNAPPY_MAX_BLOCK = 16 * 1024 * 1024;
/** Maximum unpacked size of an IWA file (sum of the declared block sizes). */
export const IWA_MAX_BYTES = 256 * 1024 * 1024;

/** Checks the signature `PK\x03\x04` at the start. */
export const isZip = (b: Uint8Array) => b.length >= 4 && b[0] === 0x50 && b[1] === 0x4b && b[2] === 3 && b[3] === 4;

/** Read the central directory of a ZIP (with ZIP64). */
export function zipEntries(b: Uint8Array): ZipEntry[] {
  let eocd = -1;
  for (let i = b.length - 22; i >= Math.max(0, b.length - 22 - 0xffff); i--) {
    if (u32(b, i) === 0x06054b50) {
      eocd = i;
      break;
    }
  }
  if (eocd < 0) throw new Error("ZIP: end of central directory missing");
  let count = u16(b, eocd + 10);
  let offset = u32(b, eocd + 16);
  if ((count === 0xffff || offset === 0xffffffff) && eocd >= 20 && u32(b, eocd - 20) === 0x07064b50) {
    const z = u64(b, eocd - 12);
    if (u32(b, z) === 0x06064b50) {
      count = u64(b, z + 32);
      offset = u64(b, z + 48);
    }
  }
  const out: ZipEntry[] = [];
  let p = offset;
  for (let i = 0; i < count && p + 46 <= b.length && u32(b, p) === 0x02014b50; i++) {
    if (out.length >= IWORK_MAX_ENTRIES) throw new Error(`ZIP: more than ${IWORK_MAX_ENTRIES} entries`);
    const nlen = u16(b, p + 28);
    const elen = u16(b, p + 30);
    const clen = u16(b, p + 32);
    let compressed = u32(b, p + 20);
    let size = u32(b, p + 24);
    let localOffset = u32(b, p + 42);
    const name = utf8.decode(b.subarray(p + 46, p + 46 + nlen));
    // ZIP64 extra field: only the values that are 0xffffffff in the header, in this order.
    for (let e = p + 46 + nlen; e + 4 <= p + 46 + nlen + elen; ) {
      const id = u16(b, e);
      const len = u16(b, e + 2);
      if (id === 1) {
        let q = e + 4;
        if (size === 0xffffffff) (size = u64(b, q)), (q += 8);
        if (compressed === 0xffffffff) (compressed = u64(b, q)), (q += 8);
        if (localOffset === 0xffffffff) localOffset = u64(b, q);
      }
      e += 4 + len;
    }
    out.push({ name, method: u16(b, p + 10), compressed, size, crc: u32(b, p + 16), localOffset });
    p += 46 + nlen + elen + clen;
  }
  return out;
}

async function inflate(data: Uint8Array, format: "deflate-raw" | "gzip", limit: number): Promise<Uint8Array> {
  const stream = new Blob([data as BlobPart]).stream().pipeThrough(new DecompressionStream(format));
  const reader = stream.getReader();
  const parts: Uint8Array[] = [];
  let total = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    parts.push(value);
    total += value.byteLength;
    if (total > limit) {
      await reader.cancel().catch(() => undefined);
      throw new Error("too_large");
    }
  }
  const out = new Uint8Array(total);
  let pos = 0;
  for (const part of parts) out.set(part, pos), (pos += part.byteLength);
  return out;
}

/** Content of an entry (stored or deflate), at most `limit` bytes. */
export async function zipRead(b: Uint8Array, e: ZipEntry, limit = 64 * 1024 * 1024): Promise<Uint8Array> {
  if (e.size > limit) throw new Error("too_large");
  const p = e.localOffset;
  if (u32(b, p) !== 0x04034b50) throw new Error("ZIP: local header missing");
  const start = p + 30 + u16(b, p + 26) + u16(b, p + 28);
  const data = b.subarray(start, start + e.compressed);
  if (e.method === 0) {
    // Stored: the limit applies to the real bytes, not the size in the directory.
    if (data.length > limit) throw new Error("too_large");
    return data;
  }
  if (e.method === 8) return inflate(data, "deflate-raw", limit);
  throw new Error(`ZIP: compression ${e.method} not supported`);
}

export const gunzip = (b: Uint8Array, limit = 64 * 1024 * 1024) => inflate(b, "gzip", limit);

/** Unpack a raw Snappy block (without framing); the declared length must not exceed `maxSize`. */
export function snappyBlock(src: Uint8Array, maxSize = SNAPPY_MAX_BLOCK): Uint8Array {
  let p = 0;
  let size = 0;
  for (let shift = 0; ; shift += 7) {
    const c = src[p++]!;
    size += (c & 0x7f) * 2 ** shift;
    if (c < 0x80) break;
    if (shift > 28) throw new Error("Snappy: invalid length");
  }
  // The length comes from the file: without a limit, a block of a few bytes would reserve gigabytes.
  if (size > maxSize) throw new Error("Snappy: block too large");
  const out = new Uint8Array(size);
  let o = 0;
  while (p < src.length) {
    const tag = src[p++]!;
    let len: number;
    let offset: number;
    switch (tag & 3) {
      case 0: {
        len = tag >> 2;
        if (len >= 60) {
          const n = len - 59;
          len = 0;
          for (let i = 0; i < n; i++) len |= src[p + i]! << (8 * i);
          p += n;
        }
        len += 1;
        if (p + len > src.length || o + len > size) throw new Error("Snappy: literal out of range");
        out.set(src.subarray(p, p + len), o);
        p += len;
        o += len;
        continue;
      }
      case 1:
        len = ((tag >> 2) & 7) + 4;
        offset = ((tag >> 5) << 8) | src[p++]!;
        break;
      case 2:
        len = (tag >> 2) + 1;
        offset = u16(src, p);
        p += 2;
        break;
      default:
        len = (tag >> 2) + 1;
        offset = u32(src, p);
        p += 4;
    }
    if (offset === 0 || offset > o || o + len > size) throw new Error("Snappy: copy out of range");
    for (let i = 0; i < len; i++, o++) out[o] = out[o - offset]!;
  }
  // Shorter than declared: copy, so the rest of the buffer does not stay attached to the result.
  return o === size ? out : out.slice(0, o);
}

/** Declared length of a Snappy block (varint at the start), without unpacking it. */
function snappyDeclared(src: Uint8Array): number {
  let size = 0;
  for (let p = 0, shift = 0; p < src.length && shift <= 35; p++, shift += 7) {
    size += (src[p]! & 0x7f) * 2 ** shift;
    if (src[p]! < 0x80) break;
  }
  return size;
}

/** IWA file: concatenate blocks `00 <length 3 bytes LE> <Snappy>`; unpacks at most `limit` bytes. */
export function iwaDecompress(b: Uint8Array, limit = IWA_MAX_BYTES): Uint8Array {
  const parts: Uint8Array[] = [];
  let total = 0;
  // The declared length is counted: it determines how much memory a block reserves.
  let declared = 0;
  for (let p = 0; p + 4 <= b.length; ) {
    const len = b[p + 1]! | (b[p + 2]! << 8) | (b[p + 3]! << 16);
    if (b[p] !== 0 || p + 4 + len > b.length) throw new Error("IWA: invalid block");
    const block = b.subarray(p + 4, p + 4 + len);
    declared += snappyDeclared(block);
    if (declared > limit) throw new Error("too_large");
    const part = snappyBlock(block);
    parts.push(part);
    total += part.byteLength;
    p += 4 + len;
  }
  const out = new Uint8Array(total);
  let pos = 0;
  for (const part of parts) out.set(part, pos), (pos += part.byteLength);
  return out;
}

type Field = { no: number; wire: number; value: number; bytes?: Uint8Array };

function varint(b: Uint8Array, p: number): [number, number] {
  let v = 0;
  for (let shift = 0; p < b.length; shift += 7) {
    const c = b[p++]!;
    if (shift < 53) v += (c & 0x7f) * 2 ** shift;
    if (c < 0x80) return [v, p];
  }
  throw new Error("Protobuf: truncated varint");
}

/** Fields of a protobuf message (top level only). */
export function fields(b: Uint8Array): Field[] {
  const out: Field[] = [];
  let p = 0;
  while (p < b.length) {
    const [key, q] = varint(b, p);
    p = q;
    const no = Math.floor(key / 8);
    const wire = key & 7;
    if (wire === 0) {
      const [v, r] = varint(b, p);
      out.push({ no, wire, value: v });
      p = r;
    } else if (wire === 2) {
      const [len, r] = varint(b, p);
      if (r + len > b.length) throw new Error("Protobuf: length out of range");
      out.push({ no, wire, value: len, bytes: b.subarray(r, r + len) });
      p = r + len;
    } else if (wire === 1) {
      out.push({ no, wire, value: 0 });
      p += 8;
    } else if (wire === 5) {
      out.push({ no, wire, value: 0 });
      p += 4;
    } else throw new Error("Protobuf: unknown wire type");
  }
  return out;
}

export type IwaObject = { id: number; type: number; payload: Uint8Array };

/** Objects of an unpacked IWA stream: `ArchiveInfo` (length as varint) followed by the messages. */
export function iwaObjects(b: Uint8Array): IwaObject[] {
  const out: IwaObject[] = [];
  let p = 0;
  while (p < b.length) {
    const [len, q] = varint(b, p);
    const info = fields(b.subarray(q, q + len));
    p = q + len;
    const id = info.find((f) => f.no === 1)?.value ?? 0;
    for (const mi of info.filter((f) => f.no === 2 && f.bytes)) {
      const m = fields(mi.bytes!);
      const type = m.find((f) => f.no === 1)?.value ?? 0;
      const length = m.find((f) => f.no === 3)?.value ?? 0;
      if (p + length > b.length) throw new Error("IWA: message out of range");
      out.push({ id, type, payload: b.subarray(p, p + length) });
      p += length;
    }
  }
  return out;
}

const TEXT_STORAGE = 2001;
const TABLE_DATA_LIST = 6005;

const clean = (s: string) =>
  s
    .replace(/\uFFFC/g, "")
    .replace(/[\u2028\u2029\u000b]/g, "\n")
    .replace(/[\u0000-\u0008\u000e-\u001f]/g, "")
    .trim();

export type IworkText = { paragraphs: string[]; cells: string[] };

/** Text from the objects: text storages (paragraphs) and strings of the table data lists. */
export function iwaText(objects: IwaObject[]): IworkText {
  const paragraphs: string[] = [];
  const cells: string[] = [];
  for (const o of objects) {
    try {
      if (o.type === TEXT_STORAGE) {
        for (const f of fields(o.payload)) if (f.no === 3 && f.bytes) {
          const s = clean(utf8.decode(f.bytes));
          if (s) paragraphs.push(s);
        }
      } else if (o.type === TABLE_DATA_LIST) {
        for (const f of fields(o.payload)) if (f.no === 3 && f.bytes) {
          const str = fields(f.bytes).find((g) => g.no === 3 && g.bytes);
          const s = str ? clean(utf8.decode(str.bytes!)) : "";
          if (s) cells.push(s);
        }
      }
    } catch {
      // Skip individual unreadable objects; the excerpt is best-effort anyway.
    }
  }
  return { paragraphs, cells };
}

/** Text from the older XML format: all text nodes, paragraphs as lines. */
export function xmlText(xml: string): string[] {
  const doc = new DOMParser().parseFromString(xml, "application/xml");
  const out: string[] = [];
  const paras = doc.getElementsByTagNameNS("*", "p");
  if (paras.length) {
    for (const p of Array.from(paras)) {
      const s = clean(p.textContent ?? "");
      if (s) out.push(s);
    }
  } else {
    const s = clean(doc.documentElement?.textContent ?? "");
    if (s) out.push(s);
  }
  return out;
}

const IMAGE_MIME: Record<string, string> = { jpg: "image/jpeg", jpeg: "image/jpeg", png: "image/png", gif: "image/gif", webp: "image/webp", bmp: "image/bmp", tif: "image/tiff", tiff: "image/tiff", heic: "image/heic", pdf: "application/pdf", mov: "video/quicktime", mp4: "video/mp4", m4a: "audio/mp4", mp3: "audio/mpeg" };

export function entryMime(name: string): string | null {
  const ext = /\.([a-z0-9]+)$/i.exec(name)?.[1]?.toLowerCase();
  return ext ? (IMAGE_MIME[ext] ?? null) : null;
}

export const IWORK_EXTENSIONS = /\.(pages|numbers|key)$/i;
