// Synthetic check of the iWork reader (ZIP, Snappy, IWA objects, text) without real files.
// Usage: npm run iwork
import { snappyBlock, iwaDecompress, iwaObjects, iwaText, zipEntries, zipRead, isZip, IWORK_MAX_ENTRIES } from "../src/components/viewers/iwork/iwork.ts";
import { deflateRawSync } from "node:zlib";
const enc = new TextEncoder();
const eq = (a: unknown, b: unknown, m: string) => { if (JSON.stringify(a) !== JSON.stringify(b)) { console.error("FAIL", m, a, b); process.exit(1); } };
// Snappy: literal + overlapping copy
eq(new TextDecoder().decode(snappyBlock(new Uint8Array([9, 8, 97, 98, 99, 9, 3]))), "abcabcabc", "snappy");
// Protobuf helpers
const vint = (n: number) => { const o: number[] = []; while (n >= 128) { o.push((n & 127) | 128); n = Math.floor(n / 128); } o.push(n); return o; };
const ld = (no: number, b: number[]) => [...vint(no * 8 + 2), ...vint(b.length), ...b];
const vf = (no: number, v: number) => [...vint(no * 8), ...vint(v)];
const str = (s: string) => [...enc.encode(s)];
const storage = [...vf(1, 0), ...ld(3, str("Hallo Welt Zweite Zeile￼"))];
const entry = [...vf(1, 1), ...vf(2, 1), ...ld(3, str("Zelle A1"))];
const table = [...vf(1, 1), ...ld(3, entry)];
const obj = (id: number, type: number, payload: number[]) => { const info = [...vf(1, id), ...ld(2, [...vf(1, type), ...vf(3, payload.length)])]; return [...vint(info.length), ...info, ...payload]; };
const stream = [...obj(1, 2001, storage), ...obj(2, 6005, table), ...obj(3, 9999, [1, 2, 3])];
// Snappy: everything as one literal
const lit = (b: number[]) => { const n = b.length - 1; return n < 60 ? [n << 2, ...b] : [61 << 2, n & 255, n >> 8, ...b]; };
const block = [...vint(stream.length), ...lit(stream)];
const iwa = new Uint8Array([0, block.length & 255, (block.length >> 8) & 255, 0, ...block]);
const text = iwaText(iwaObjects(iwaDecompress(iwa)));
eq(text, { paragraphs: ["Hallo Welt\nZweite Zeile"], cells: ["Zelle A1"] }, "iwa text");
// ZIP with deflate and store
const files: Array<[string, Uint8Array, number]> = [["Index/Document.iwa", iwa, 8], ["preview.jpg", new Uint8Array([255, 216, 255, 217]), 0]];
const parts: number[] = []; const cd: number[] = [];
const le = (n: number, w: number) => Array.from({ length: w }, (_, i) => (n >>> (8 * i)) & 255);
for (const [name, data, method] of files) {
  const comp = method === 8 ? [...deflateRawSync(data)] : [...data]; const nb = str(name); const off = parts.length;
  parts.push(...le(0x04034b50, 4), 20, 0, 0, 0, ...le(method, 2), 0, 0, 0, 0, ...le(0, 4), ...le(comp.length, 4), ...le(data.length, 4), ...le(nb.length, 2), 0, 0, ...nb, ...comp);
  cd.push(...le(0x02014b50, 4), 20, 0, 20, 0, 0, 0, ...le(method, 2), 0, 0, 0, 0, ...le(0, 4), ...le(comp.length, 4), ...le(data.length, 4), ...le(nb.length, 2), 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, ...le(off, 4), ...nb);
}
const zip = new Uint8Array([...parts, ...cd, ...le(0x06054b50, 4), 0, 0, 0, 0, ...le(files.length, 2), ...le(files.length, 2), ...le(cd.length, 4), ...le(parts.length, 4), 0, 0]);
eq(isZip(zip), true, "isZip");
const es = zipEntries(zip);
eq(es.map((e) => [e.name, e.size]), [["Index/Document.iwa", iwa.length], ["preview.jpg", 4]], "entries");
const back = await zipRead(zip, es[0]!);
eq(iwaText(iwaObjects(iwaDecompress(back))).cells, ["Zelle A1"], "zip+iwa");
eq([...(await zipRead(zip, es[1]!))], [255, 216, 255, 217], "store");
// Crafted inputs: length fields from the file must not reserve memory.
const fails = async (f: () => unknown, want: RegExp, m: string) => { try { await f(); } catch (e) { if (want.test(String((e as Error).message))) return; console.error("FAIL", m, (e as Error).message); process.exit(1); } console.error("FAIL", m, "no error"); process.exit(1); };
// Snappy: 5 Bytes geben 1 GiB an.
await fails(() => snappyBlock(new Uint8Array([0x80, 0x80, 0x80, 0x80, 0x04])), /zu gross|too large/, "snappy 1 GiB");
// Shorter than stated: the result does not hold on to the reserved buffer.
eq(snappyBlock(new Uint8Array([100, 0, 65])).buffer.byteLength, 1, "snappy short");
// IWA: 1000 blocks of 8 bytes each claim 16 MiB each.
const fat = new Uint8Array(8000); for (let i = 0; i < 1000; i++) fat.set([0, 4, 0, 0, 0x80, 0x80, 0x80, 0x08], i * 8);
await fails(() => iwaDecompress(fat), /too_large/, "iwa budget");
// ZIP "stored": the directory says 4 bytes, the archive holds 1000; the limit applies to the real bytes.
const lie = new Array(1000).fill(7); const ln = str("a.jpg");
const lloc = [...le(0x04034b50, 4), 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, ...le(0, 4), ...le(1000, 4), ...le(4, 4), ...le(ln.length, 2), 0, 0, ...ln, ...lie];
const lcd = [...le(0x02014b50, 4), 20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, ...le(0, 4), ...le(1000, 4), ...le(4, 4), ...le(ln.length, 2), 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, ...le(0, 4), ...ln];
const lzip = new Uint8Array([...lloc, ...lcd, ...le(0x06054b50, 4), 0, 0, 0, 0, 1, 0, 1, 0, ...le(lcd.length, 4), ...le(lloc.length, 4), 0, 0]);
await fails(() => zipRead(lzip, zipEntries(lzip)[0]!, 100), /too_large/, "zip stored limit");
// More entries than allowed.
const many = new Uint8Array(4 + (IWORK_MAX_ENTRIES + 1) * 46 + 22);
for (let i = 0; i <= IWORK_MAX_ENTRIES; i++) many.set(le(0x02014b50, 4), 4 + i * 46);
many.set([...le(0x06054b50, 4), 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, ...le((IWORK_MAX_ENTRIES + 1) * 46, 4), ...le(4, 4), 0, 0], many.length - 22);
await fails(() => zipEntries(many), /mehr als|more than/, "zip entry limit");
console.log("ok");
