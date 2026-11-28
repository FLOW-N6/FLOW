// Synthetic check of the binary plist reader of the file viewer against a plist written by an
// independent writer (Python's plistlib, bytes below), plus damaged input.
// Usage: npm run plist
import { isBplist, parseBplist, plistDateMs, type PlistNode } from "../src/components/viewers/plist/bplist.ts";

const fail = (m: string, ...x: unknown[]) => {
  console.error("FAIL", m, ...x);
  process.exit(1);
};
const eq = (a: unknown, b: unknown, m: string) => {
  if (JSON.stringify(a) !== JSON.stringify(b)) fail(m, a, b);
};

// plistlib.dumps({"name": "kite", "blob": b"\x00\x01\xff", "when": datetime(2020, 9, 13, 12, 26, 40),
//   "nested": {"a": [1, -2, 3.5, True, False], "big": 2**40, "neg": -(2**40), "u": "Grüsse ☃"},
//   "uid": UID(7)}, fmt=FMT_BINARY)
const SAMPLE =
  "YnBsaXN0MDDVAQIDBAUGBwgWF1RibG9iVG5hbWVWbmVzdGVkU3VpZFR3aGVuQwAB/1RraXRl1AkKCwwNExQVUWFTYmlnU25lZ1F1pQ4PEBESEAET//////////4jQAwAAAAAAAAJCBMAAAEAAAAAABP///8AAAAAAGgARwByAPwAcwBzAGUAICYDgAczQcKHI8AAAAAIExgdJCgtMTY/QUVJS1FTXGVmZ3B5iowAAAAAAAABAQAAAAAAAAAYAAAAAAAAAAAAAAAAAAAAlQ==";
const bytes = new Uint8Array(Buffer.from(SAMPLE, "base64"));
if (!isBplist(bytes)) fail("magic");
const root = parseBplist(bytes);
if (root.t !== "dict") fail("root type", root.t);
const get = (n: PlistNode, k: string): PlistNode => {
  if (n.t !== "dict") fail("not a dict", n);
  const hit = (n as { v: Array<[string, PlistNode]> }).v.find(([x]) => x === k);
  if (!hit) fail("missing key", k);
  return hit![1];
};
eq(get(root, "name"), { t: "string", v: "kite" }, "ASCII string");
const blob = get(root, "blob");
eq(blob.t === "data" ? Array.from(blob.v) : null, [0, 1, 255], "data");
const when = get(root, "when");
eq(when.t === "date" ? new Date(plistDateMs(when.v)).toISOString() : null, "2020-09-13T12:26:40.000Z", "date (UTC)");
eq(get(root, "uid"), { t: "uid", v: 7 }, "UID");
const nested = get(root, "nested");
eq(get(nested, "a"), { t: "array", v: [{ t: "int", v: 1 }, { t: "int", v: -2 }, { t: "real", v: 3.5 }, { t: "bool", v: true }, { t: "bool", v: false }] }, "array of scalars");
eq(get(nested, "big"), { t: "int", v: 2 ** 40 }, "8-byte integer");
eq(get(nested, "neg"), { t: "int", v: -(2 ** 40) }, "negative integer");
eq(get(nested, "u"), { t: "string", v: "Grüsse ☃" }, "UTF-16 string");

// Damaged input: an error, never a tree that looks complete.
const throws = (b: Uint8Array, m: string) => {
  try {
    parseBplist(b);
  } catch {
    return;
  }
  fail(`no error: ${m}`);
};
throws(bytes.subarray(0, bytes.length - 5), "cut trailer");
const badRef = bytes.slice();
badRef[badRef.length - 32 + 16 + 7] = 200; // top object beyond the table
throws(badRef, "top object out of range");
throws(new TextEncoder().encode("<?xml version=\"1.0\"?><plist/>"), "XML plist");
console.log("plist check ok");
