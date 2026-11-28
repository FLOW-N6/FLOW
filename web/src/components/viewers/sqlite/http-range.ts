/**
 * Read function via HTTP range requests on the content route (original of the file).
 * Same pattern as `HexView`: 206 with `Content-Range`, on 200 slice it ourselves,
 * 416 = beyond the end of the file (empty result), otherwise `HttpRangeError`.
 */
import type { ReadRange } from "./sqlite-reader";
import { readAtMost } from "../fetch-bytes";

export class HttpRangeError extends Error {
  readonly status: number;

  constructor(status: number, message?: string) {
    super(message ?? `HTTP ${status}`);
    this.name = "HttpRangeError";
    this.status = status;
  }
}

export interface HttpRangeReader {
  read: ReadRange;
  /** Total size according to `Content-Range` or the complete response; `null` while unknown. */
  totalSize(): number | null;
}

/** If the server answers without range (200), at most this much is kept in memory. */
export const MAX_FULL_RESPONSE_BYTES = 32 * 1024 * 1024;

export function createHttpRangeReader(contentUrl: string): HttpRangeReader {
  let total: number | null = null;
  // Server without range support: keep the whole (small) file once instead of reloading it per page.
  let whole: Uint8Array | null = null;

  const read: ReadRange = async (offset, length, signal) => {
    signal?.throwIfAborted();
    if (length === 0) return new Uint8Array(0);
    if (whole) return whole.subarray(offset, offset + length);
    const response = await fetch(contentUrl, {
      headers: { Range: `bytes=${offset}-${offset + length - 1}` },
      credentials: "same-origin",
      signal
    });
    if (response.status === 416) {
      void response.body?.cancel().catch(() => undefined);
      return new Uint8Array(0);
    }
    if (!response.ok) {
      void response.body?.cancel().catch(() => undefined);
      throw new HttpRangeError(response.status);
    }
    if (response.status === 206) {
      const range = /\/(\d+)\s*$/.exec(response.headers.get("content-range") ?? "");
      if (range) total = Number(range[1]);
      return readAtMost(response, length);
    }
    // 200: the server returns the whole file. Never load large files in full.
    const declared = Number(response.headers.get("content-length") ?? Number.NaN);
    if (Number.isFinite(declared) && declared > MAX_FULL_RESPONSE_BYTES) {
      void response.body?.cancel().catch(() => undefined);
      throw new HttpRangeError(200, "The server does not return partial ranges; the file is too large to load in full.");
    }
    // Limit while reading even without Content-Length (or with a wrong value).
    const bytes = await readAtMost(response, MAX_FULL_RESPONSE_BYTES + 1);
    if (bytes.length > MAX_FULL_RESPONSE_BYTES) {
      throw new HttpRangeError(200, "The server does not return partial ranges; the file is too large to load in full.");
    }
    whole = bytes;
    total = bytes.length;
    return bytes.subarray(offset, offset + length);
  };

  return { read, totalSize: () => total };
}
