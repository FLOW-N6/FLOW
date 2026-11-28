// Read the original bytes of a medium, always with an upper bound; shared by DOCX, text and hex. The source is exclusively `api.mediaUrl` (`/media/<sha256>.bin`
// with HTTP range, or `media/<sha256>.bin` in the export) — no server route of its own.

/** Load the whole file, but never more than `maxBytes` — otherwise `"too_large"`. */
export async function fetchBytesLimited(url: string, maxBytes: number, signal: AbortSignal): Promise<ArrayBuffer | "too_large"> {
  const response = await fetch(url, { credentials: "same-origin", signal });
  if (!response.ok) {
    await response.body?.cancel().catch(() => undefined);
    throw new Error(`HTTP ${response.status}`);
  }
  const declared = Number(response.headers.get("content-length"));
  if (Number.isFinite(declared) && declared > maxBytes) {
    await response.body?.cancel().catch(() => undefined);
    return "too_large";
  }
  const bytes = await readAtMost(response, maxBytes + 1);
  return bytes.byteLength > maxBytes ? "too_large" : (bytes.buffer as ArrayBuffer);
}

/**
 * Read bytes `[offset, offset + length)`. With HTTP range (server); if the other side answers with
 * the whole file (200, e.g. in the export), it is read as a stream up to the end of the slice and
 * then aborted — a large file is never loaded in full.
 */
export async function fetchByteRange(url: string, offset: number, length: number, signal: AbortSignal): Promise<{ bytes: Uint8Array; total: number | null }> {
  const response = await fetch(url, { headers: { Range: `bytes=${offset}-${offset + length - 1}` }, credentials: "same-origin", signal });
  if (response.status === 416) {
    await response.body?.cancel().catch(() => undefined);
    const range = /^bytes \*\/(\d+)$/.exec(response.headers.get("content-range") ?? "");
    return { bytes: new Uint8Array(0), total: range ? Number(range[1]) : null };
  }
  if (!response.ok) {
    await response.body?.cancel().catch(() => undefined);
    throw new Error(`HTTP ${response.status}`);
  }
  const range = /\/(\d+)$/.exec(response.headers.get("content-range") ?? "");
  if (response.status === 206) {
    return { bytes: await readAtMost(response, length), total: range ? Number(range[1]) : null };
  }
  const declared = Number(response.headers.get("content-length"));
  return { bytes: await readAtMost(response, length, offset), total: Number.isFinite(declared) && declared > 0 ? declared : null };
}

/** Reads at most `limit` bytes from `skip` out of the response stream and aborts afterwards; what lies
 *  before is read but not kept. */
export async function readAtMost(response: Response, limit: number, skip = 0): Promise<Uint8Array> {
  if (!response.body) {
    const buffer = new Uint8Array(await response.arrayBuffer());
    return buffer.slice(Math.min(skip, buffer.byteLength), Math.min(skip + limit, buffer.byteLength));
  }
  const reader = response.body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  let toSkip = skip;
  try {
    while (total < limit) {
      const { done, value } = await reader.read();
      if (done) break;
      const start = Math.min(toSkip, value.byteLength);
      toSkip -= start;
      if (start === value.byteLength) continue;
      // Do not keep a large last response in memory beyond its sub-range.
      const end = Math.min(value.byteLength, start + limit - total);
      const part = start === 0 && end === value.byteLength ? value : value.slice(start, end);
      chunks.push(part);
      total += part.byteLength;
    }
  } finally {
    await reader.cancel().catch(() => undefined);
    reader.releaseLock();
  }
  const out = new Uint8Array(Math.min(total, limit));
  let pos = 0;
  for (const chunk of chunks) {
    const part = chunk.subarray(0, Math.min(chunk.byteLength, out.byteLength - pos));
    out.set(part, pos);
    pos += part.byteLength;
    if (pos >= out.byteLength) break;
  }
  return out;
}

export { isAbort as isAbortError } from "../../hooks";
