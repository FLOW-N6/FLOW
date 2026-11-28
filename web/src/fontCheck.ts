// Missing fonts for the UI language (decision uiglobal F11, ADR 0068 addendum 2026-11-27). FLOW
// bundles no fonts: the UI and the PDF reports use the fonts installed on the computer. On a
// minimal Linux installation a script may have none (CJK, Thai, Indic), and every text in it shows
// as empty boxes. The UI then says so in one line instead of leaving the examiner with boxes.
//
// Check: each letter of the language's own name (as the language picker shows it) is drawn on a
// canvas in the UI font and compared with the drawing of a character no font has (the box,
// .notdef). Width first (cheap), the pixels only where the widths match.

/** Characters to check for a language: the letters of its native name (`label`, as the language
 *  picker shows it) outside the Latin script (marks left out: they have no width of their own).
 *  Latin-script languages need no check (the UI font covers them); empty then. */
export function scriptSample(label: string): string[] {
  return Array.from(new Set(Array.from(label).filter((c) => /\p{L}/u.test(c) && !/\p{Script=Latin}/u.test(c))));
}

/** A character no font has a glyph for: drawn as the box of the first font. */
const NOTDEF = ["\u{10FFFD}", "\u{0378}"];

type Draw = { width: number; pixels: string };

/** Draws `text` in `font` and returns its width and a fingerprint of its pixels. */
export type Painter = (text: string, font: string) => Draw | null;

/** Painter on an offscreen canvas; null where there is no 2D canvas (tests, very old browsers). */
export function canvasPainter(): Painter | null {
  let ctx: CanvasRenderingContext2D | null = null;
  try {
    const canvas = document.createElement("canvas");
    canvas.width = 48;
    canvas.height = 48;
    ctx = canvas.getContext("2d", { willReadFrequently: true });
  } catch {
    return null;
  }
  if (!ctx) return null;
  const c = ctx;
  return (text, font) => {
    c.clearRect(0, 0, 48, 48);
    c.font = font;
    c.textBaseline = "middle";
    c.fillStyle = "#000";
    c.fillText(text, 4, 24);
    const width = Math.round(c.measureText(text).width * 100) / 100;
    const data = c.getImageData(0, 0, 48, 48).data;
    // Alpha channel only: enough to tell two drawings apart.
    let pixels = "";
    for (let i = 3; i < data.length; i += 4) pixels += data[i]! > 127 ? "1" : "0";
    return { width, pixels };
  };
}

/** Letters of `sample` that are drawn as the box (.notdef) in `font`. */
export function missingGlyphs(sample: string[], font: string, paint: Painter): string[] {
  const boxes = NOTDEF.map((c) => paint(c, font)).filter((d): d is Draw => d !== null);
  if (!boxes.length) return [];
  return sample.filter((ch) => {
    const d = paint(ch, font);
    if (!d) return false;
    // An empty drawing is no glyph either (some systems draw nothing for a missing character).
    if (!d.pixels.includes("1")) return true;
    return boxes.some((b) => b.width === d.width && b.pixels === d.pixels);
  });
}

/** The font of the UI as the page has it (body). */
export function uiFont(): string {
  try {
    const family = getComputedStyle(document.body).fontFamily || "sans-serif";
    return `24px ${family}`;
  } catch {
    return "24px sans-serif";
  }
}

const results = new Map<string, string[]>();

/** Letters of the script of a language (its native name `label`) without a font on this computer
 *  (cached per language); an empty list where everything is covered or nothing can be checked. */
export function uncoveredForLang(label: string, paint: Painter | null = canvasPainter()): string[] {
  const hit = results.get(label);
  if (hit) return hit;
  const sample = scriptSample(label);
  const out = sample.length && paint ? missingGlyphs(sample, uiFont(), paint) : [];
  results.set(label, out);
  return out;
}
