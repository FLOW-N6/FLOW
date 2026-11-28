// Limits for ZIP archives (DOCX) before unpacking in the browser.
/**
 * Unpack limit for the DOCX browser preview (QS-18).
 *
 * A DOCX is a ZIP. Only the COMPRESSED size used to be limited; a
 * crafted document (high compression ratio, millions of paragraphs) was unpacked
 * by JSZip on the main thread without a limit — the tab freezes or dies, exactly
 * while reviewing suspicious documents.
 *
 * Two stages, both BEFORE `parseAsync`:
 *  1. Read the central directory: number of entries, sum and maximum of the
 *     declared uncompressed sizes. ZIP64, unknown methods and a
 *     broken directory count as „do not render“ as a precaution.
 *  2. The values in the directory come from the attacker and can lie.
 *     If the worst case (Deflate achieves at most ~1032:1) exceeds the
 *     limit, the entries are counted by STREAMING through `DecompressionStream`
 *     (asynchronously, aborting once exceeded) — never fully in memory.
 */

export const DOCX_UNPACKED_MAX_BYTES = 200 * 1024 * 1024;
export const DOCX_ENTRY_MAX_BYTES = 64 * 1024 * 1024;
export const DOCX_MAX_ENTRIES = 5000;
/** Upper bound of the Deflate compression ratio (RFC 1951: 258 bytes per ~2 bits). */
const DEFLATE_MAX_RATIO = 1032;

const SIG_EOCD = 0x06054b50;
const SIG_ZIP64_LOCATOR = 0x07064b50;
const SIG_CENTRAL = 0x02014b50;
const SIG_LOCAL = 0x04034b50;

export type ZipEntryInfo = {
  method: number;
  compressedSize: number;
  uncompressedSize: number;
  localHeaderOffset: number;
};

export type ZipBudgetVerdict =
  | { ok: true; entries: number; declaredBytes: number; verifiedBytes: number | null }
  | { ok: false; reason: "unpacked_too_large"; bytes: number; limit: number }
  | { ok: false; reason: "entry_too_large"; bytes: number; limit: number }
  | { ok: false; reason: "too_many_entries"; entries: number; limit: number }
  | { ok: false; reason: "suspicious"; detail: "zip64" | "kein-zip" | "verzeichnis-defekt" | "verfahren-unbekannt" };

export type ZipBudgetLimits = {
  maxTotalBytes?: number;
  maxEntryBytes?: number;
  maxEntries?: number;
};

/** Reads the central directory without unpacking anything. */
export function readZipCentralDirectory(
  bytes: ArrayBuffer,
  maxEntries = DOCX_MAX_ENTRIES
): { entries: ZipEntryInfo[]; truncated: boolean } | { error: "zip64" | "kein-zip" | "verzeichnis-defekt" } {
  const view = new DataView(bytes);
  const length = view.byteLength;
  if (length < 22) return { error: "kein-zip" };

  // Search the EOCD from the end (comment ≤ 65 535 bytes).
  let eocd = -1;
  const lowest = Math.max(0, length - 22 - 0xffff);
  for (let offset = length - 22; offset >= lowest; offset -= 1) {
    if (view.getUint32(offset, true) === SIG_EOCD) {
      eocd = offset;
      break;
    }
  }
  if (eocd < 0) return { error: "kein-zip" };
  if (eocd >= 20 && view.getUint32(eocd - 20, true) === SIG_ZIP64_LOCATOR) return { error: "zip64" };

  const declaredCount = view.getUint16(eocd + 10, true);
  const directorySize = view.getUint32(eocd + 12, true);
  const directoryOffset = view.getUint32(eocd + 16, true);
  if (declaredCount === 0xffff || directorySize === 0xffffffff || directoryOffset === 0xffffffff) {
    return { error: "zip64" };
  }
  if (directoryOffset + directorySize > eocd) return { error: "verzeichnis-defekt" };

  const entries: ZipEntryInfo[] = [];
  let offset = directoryOffset;
  const end = directoryOffset + directorySize;
  // Do not trust the declared count — walk the directory itself.
  while (offset + 46 <= end) {
    if (view.getUint32(offset, true) !== SIG_CENTRAL) return { error: "verzeichnis-defekt" };
    if (entries.length >= maxEntries) return { entries, truncated: true };
    const method = view.getUint16(offset + 10, true);
    const compressedSize = view.getUint32(offset + 20, true);
    const uncompressedSize = view.getUint32(offset + 24, true);
    const nameLength = view.getUint16(offset + 28, true);
    const extraLength = view.getUint16(offset + 30, true);
    const commentLength = view.getUint16(offset + 32, true);
    const localHeaderOffset = view.getUint32(offset + 42, true);
    if (compressedSize === 0xffffffff || uncompressedSize === 0xffffffff || localHeaderOffset === 0xffffffff) {
      return { error: "zip64" };
    }
    entries.push({ method, compressedSize, uncompressedSize, localHeaderOffset });
    offset += 46 + nameLength + extraLength + commentLength;
  }
  if (offset !== end) return { error: "verzeichnis-defekt" };
  return { entries, truncated: false };
}

type DecompressionCtor = new (format: "deflate-raw") => { readable: ReadableStream<Uint8Array>; writable: WritableStream<Uint8Array> };

function getDecompressionStream(): DecompressionCtor | null {
  const ctor = (globalThis as { DecompressionStream?: unknown }).DecompressionStream;
  return typeof ctor === "function" ? (ctor as DecompressionCtor) : null;
}

/** Counts the actually unpacked bytes of a Deflate entry; aborts as soon as `budget` is exceeded. */
async function countInflatedBytes(
  compressed: Uint8Array,
  budget: number,
  Decompression: DecompressionCtor,
  signal?: AbortSignal
): Promise<number> {
  const stream = new Decompression("deflate-raw");
  const writer = stream.writable.getWriter();
  // Write errors (broken stream) surface at the reader; do not throw twice here.
  void writer
    .write(compressed)
    .then(() => writer.close())
    .catch(() => undefined);
  const reader = stream.readable.getReader();
  let total = 0;
  try {
    for (;;) {
      if (signal?.aborted) throw new DOMException("Aborted", "AbortError");
      const { done, value } = await reader.read();
      if (done) break;
      total += value?.byteLength ?? 0;
      if (total > budget) break;
    }
  } finally {
    void reader.cancel().catch(() => undefined);
  }
  return total;
}

/**
 * Checks whether the archive may be unpacked within the limits. Throws only
 * on abort; a broken Deflate stream counts as „suspicious“.
 */
export async function checkZipBudget(
  bytes: ArrayBuffer,
  limits: ZipBudgetLimits = {},
  signal?: AbortSignal
): Promise<ZipBudgetVerdict> {
  const maxTotalBytes = limits.maxTotalBytes ?? DOCX_UNPACKED_MAX_BYTES;
  const maxEntryBytes = limits.maxEntryBytes ?? DOCX_ENTRY_MAX_BYTES;
  const maxEntries = limits.maxEntries ?? DOCX_MAX_ENTRIES;

  const directory = readZipCentralDirectory(bytes, maxEntries);
  if ("error" in directory) return { ok: false, reason: "suspicious", detail: directory.error };
  if (directory.truncated) return { ok: false, reason: "too_many_entries", entries: maxEntries + 1, limit: maxEntries };

  let declaredBytes = 0;
  let worstCaseBytes = 0;
  for (const entry of directory.entries) {
    if (entry.method !== 0 && entry.method !== 8) {
      return { ok: false, reason: "suspicious", detail: "verfahren-unbekannt" };
    }
    if (entry.uncompressedSize > maxEntryBytes) {
      return { ok: false, reason: "entry_too_large", bytes: entry.uncompressedSize, limit: maxEntryBytes };
    }
    declaredBytes += entry.uncompressedSize;
    worstCaseBytes += entry.method === 8 ? entry.compressedSize * DEFLATE_MAX_RATIO : entry.compressedSize;
  }
  if (declaredBytes > maxTotalBytes) {
    return { ok: false, reason: "unpacked_too_large", bytes: declaredBytes, limit: maxTotalBytes };
  }

  // Stage 2: do not trust the declared values if the worst case breaks the limit.
  const Decompression = getDecompressionStream();
  if (worstCaseBytes <= maxTotalBytes || !Decompression) {
    return { ok: true, entries: directory.entries.length, declaredBytes, verifiedBytes: null };
  }

  const view = new DataView(bytes);
  let verifiedBytes = 0;
  for (const entry of directory.entries) {
    if (entry.method !== 8) {
      verifiedBytes += entry.compressedSize;
      continue;
    }
    // Small entries cannot break the limit alone — but in sum; so count them all.
    const header = entry.localHeaderOffset;
    if (header + 30 > view.byteLength || view.getUint32(header, true) !== SIG_LOCAL) {
      return { ok: false, reason: "suspicious", detail: "verzeichnis-defekt" };
    }
    const dataStart = header + 30 + view.getUint16(header + 26, true) + view.getUint16(header + 28, true);
    if (dataStart + entry.compressedSize > view.byteLength) {
      return { ok: false, reason: "suspicious", detail: "verzeichnis-defekt" };
    }
    const remaining = Math.min(maxEntryBytes, maxTotalBytes - verifiedBytes);
    let inflated: number;
    try {
      inflated = await countInflatedBytes(
        new Uint8Array(bytes, dataStart, entry.compressedSize),
        remaining,
        Decompression,
        signal
      );
    } catch (error) {
      if (signal?.aborted) throw error;
      return { ok: false, reason: "suspicious", detail: "verzeichnis-defekt" };
    }
    if (inflated > maxEntryBytes) {
      return { ok: false, reason: "entry_too_large", bytes: inflated, limit: maxEntryBytes };
    }
    verifiedBytes += inflated;
    if (verifiedBytes > maxTotalBytes) {
      return { ok: false, reason: "unpacked_too_large", bytes: verifiedBytes, limit: maxTotalBytes };
    }
  }
  return { ok: true, entries: directory.entries.length, declaredBytes, verifiedBytes };
}
