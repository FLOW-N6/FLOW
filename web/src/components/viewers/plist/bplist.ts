// Binary property list (`bplist00`) reader for the file viewer: the object table decoded into a
// typed tree. Read-only and bounded (object count, nesting); a damaged file gives an error, never
// a partial tree that looks complete. No dependency on the DOM (checked by scripts/plist-check.ts).

export type PlistNode =
  | { t: "null" }
  | { t: "bool"; v: boolean }
  /** Integers as text when they do not fit a JavaScript number exactly. */
  | { t: "int"; v: number | string }
  | { t: "real"; v: number }
  /** Seconds since 2001-01-01 00:00:00 UTC (Core Data / Cocoa reference date), as stored. */
  | { t: "date"; v: number }
  | { t: "data"; v: Uint8Array }
  | { t: "string"; v: string }
  | { t: "uid"; v: number }
  | { t: "array" | "set"; v: PlistNode[] }
  | { t: "dict"; v: Array<[string, PlistNode]> }
  /** An object reference that points back into its own ancestors (a cycle). */
  | { t: "cycle"; v: number };

/** Upper bounds against damaged or hostile files. */
const MAX_OBJECTS = 1_000_000;
const MAX_DEPTH = 256;
/** Objects may be shared: a few bytes can stand for billions of nodes ("billion laughs"). */
const MAX_NODES = 1_000_000;

/** Unix milliseconds of a plist date (seconds since 2001-01-01 UTC). */
export const plistDateMs = (seconds: number) => (seconds + 978_307_200) * 1000;

export function isBplist(bytes: Uint8Array): boolean {
  return bytes.length >= 8 && String.fromCharCode(...bytes.subarray(0, 8)) === "bplist00";
}

export function parseBplist(bytes: Uint8Array): PlistNode {
  if (!isBplist(bytes)) throw new Error("not a binary plist (bplist00)");
  if (bytes.length < 8 + 32) throw new Error("file too short for a binary plist");
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const trailer = bytes.length - 32;
  const offsetSize = bytes[trailer + 6]!;
  const refSize = bytes[trailer + 7]!;
  const count = uint(view, trailer + 8, 8);
  const top = uint(view, trailer + 16, 8);
  const tableAt = uint(view, trailer + 24, 8);
  if (offsetSize < 1 || offsetSize > 8 || refSize < 1 || refSize > 8) throw new Error("invalid trailer");
  if (count < 1 || count > MAX_OBJECTS || top >= count) throw new Error("invalid object count");
  if (tableAt < 8 || tableAt + count * offsetSize > trailer) throw new Error("offset table outside the file");
  const offsets: number[] = [];
  for (let i = 0; i < count; i++) {
    const o = uint(view, tableAt + i * offsetSize, offsetSize);
    if (o < 8 || o >= tableAt) throw new Error(`object ${i} outside the object area`);
    offsets.push(o);
  }

  let nodes = 0;
  const read = (ref: number, path: number[]): PlistNode => {
    if (ref >= count) throw new Error(`reference ${ref} beyond the object table`);
    if (++nodes > MAX_NODES) throw new Error(`more than ${MAX_NODES} values`);
    if (path.includes(ref)) return { t: "cycle", v: ref };
    if (path.length > MAX_DEPTH) throw new Error("nesting too deep");
    let at = offsets[ref]!;
    const marker = byte(at);
    const hi = marker >> 4;
    const lo = marker & 0x0f;
    at += 1;
    // Length of strings, data and collections: in the low nibble, or an integer object after it.
    const length = (): number => {
      if (lo !== 0x0f) return lo;
      const m = byte(at);
      if (m >> 4 !== 0x1) throw new Error("invalid length");
      const n = 1 << (m & 0x0f);
      const v = uint(view, at + 1, n);
      at += 1 + n;
      return v;
    };
    const need = (n: number) => {
      if (at + n > tableAt) throw new Error(`object ${ref} runs past the object area`);
    };
    const refs = (n: number): number[] => {
      need(n * refSize);
      const out: number[] = [];
      for (let i = 0; i < n; i++) out.push(uint(view, at + i * refSize, refSize));
      at += n * refSize;
      return out;
    };
    const inner = [...path, ref];
    switch (hi) {
      case 0x0:
        if (marker === 0x00) return { t: "null" };
        if (marker === 0x08) return { t: "bool", v: false };
        if (marker === 0x09) return { t: "bool", v: true };
        if (marker === 0x0f) return { t: "null" };
        break;
      case 0x1: {
        const n = 1 << lo;
        need(n);
        return { t: "int", v: int(view, at, n) };
      }
      case 0x2: {
        const n = 1 << lo;
        need(n);
        if (n === 4) return { t: "real", v: view.getFloat32(at) };
        if (n === 8) return { t: "real", v: view.getFloat64(at) };
        break;
      }
      case 0x3:
        if (marker === 0x33) {
          need(8);
          return { t: "date", v: view.getFloat64(at) };
        }
        break;
      case 0x4: {
        const n = length();
        need(n);
        return { t: "data", v: bytes.subarray(at, at + n) };
      }
      case 0x5: {
        const n = length();
        need(n);
        // In pieces: one call takes only so many arguments.
        let s = "";
        for (let i = 0; i < n; i += 8192) s += String.fromCharCode(...bytes.subarray(at + i, at + Math.min(n, i + 8192)));
        return { t: "string", v: s };
      }
      case 0x6: {
        const n = length();
        need(n * 2);
        let s = "";
        for (let i = 0; i < n; i++) s += String.fromCharCode(view.getUint16(at + i * 2));
        return { t: "string", v: s };
      }
      case 0x8:
        need(lo + 1);
        return { t: "uid", v: uint(view, at, lo + 1) };
      case 0xa:
      case 0xc: {
        const items = refs(length()).map((r) => read(r, inner));
        return { t: hi === 0xa ? "array" : "set", v: items };
      }
      case 0xd: {
        const n = length();
        const keys = refs(n);
        const values = refs(n);
        const out: Array<[string, PlistNode]> = [];
        for (let i = 0; i < n; i++) {
          const k = read(keys[i]!, inner);
          out.push([k.t === "string" ? k.v : `[${k.t}]`, read(values[i]!, inner)]);
        }
        return { t: "dict", v: out };
      }
    }
    throw new Error(`unknown object type 0x${marker.toString(16).padStart(2, "0")} at offset ${offsets[ref]}`);
  };

  function byte(at: number): number {
    if (at >= bytes.length) throw new Error("unexpected end of file");
    return bytes[at]!;
  }
  return read(top, []);
}

/** Unsigned big-endian integer of 1–8 bytes (exact up to 2^53). */
function uint(view: DataView, at: number, n: number): number {
  if (at + n > view.byteLength) throw new Error("unexpected end of file");
  let v = 0;
  for (let i = 0; i < n; i++) v = v * 256 + view.getUint8(at + i);
  return v;
}

/** Plist integer: 1, 2 and 4 bytes unsigned, 8 bytes signed, 16 bytes (the low 8 bytes, signed). */
function int(view: DataView, at: number, n: number): number | string {
  if (n <= 4) return uint(view, at, n);
  const off = n === 16 ? at + 8 : at;
  if (n !== 8 && n !== 16) throw new Error(`invalid integer size ${n}`);
  const b = view.getBigInt64(off);
  return b >= BigInt(Number.MIN_SAFE_INTEGER) && b <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(b) : b.toString();
}
