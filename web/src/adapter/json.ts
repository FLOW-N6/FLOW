// Read JSON without rounding large integers.
//
// `JSON.parse` reads every number as a float: integers beyond ±2^53 are silently
// rounded. The case file regularly contains such values – raw values of time fields (WebKit
// microseconds since 1601, Cocoa nanoseconds) and 64-bit identifiers. The display would show a value that
// does not exist in the source. Such integers are therefore kept as decimal text; all
// other numbers stay numbers. The display works with text anyway.
//
// Needs the source text in the reviver (`context.source`, ES2025). Older browsers do not provide it;
// there the previous behaviour remains.

const INTEGER = /^-?\d+$/;

function exactIntegers(this: unknown, _key: string, value: unknown, context?: { source?: string }): unknown {
  if (typeof value === "number" && !Number.isSafeInteger(value) && typeof context?.source === "string" && INTEGER.test(context.source)) return context.source;
  return value;
}

/** A number token with 16 or more digits (after `:`, `[` or `,`): only those can exceed 2^53.
 *  A match inside a string only costs the slow path, never a wrong result. */
const LONG_NUMBER = /[:[,]\s*-?\d{16}/;

export function parseJson(text: string): unknown {
  // The reviver makes parsing 3–5 times slower (e.g. 370 instead of 70–130 ms for a
  // 3.5 MB `meta`); most responses contain no integer that could lose precision.
  if (!LONG_NUMBER.test(text)) return JSON.parse(text);
  return JSON.parse(text, exactIntegers as (this: unknown, key: string, value: unknown) => unknown);
}

/**
 * The fields of a record as an object. A damaged case file can hold NULL (→ `{}`) or text that is
 * not a JSON object; the server then sends that text, which is kept under `_raw` – iterating over a
 * string would show every character as a field.
 */
export function normData(d: unknown): Record<string, unknown> {
  if (d === null || d === undefined || d === "") return {};
  if (typeof d === "object" && !Array.isArray(d)) return d as Record<string, unknown>;
  return { _raw: typeof d === "string" ? d : JSON.stringify(d) };
}
