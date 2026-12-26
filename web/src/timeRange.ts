/** A time range already in the form of the server, `@from..to` (ms), as "Open in data" of one
 *  record sets it as column filter; null for anything else. */
export function rawRange(text: string): string | null {
  const v = text.trim();
  return /^@-?\d+\.\.-?\d+$/.test(v) ? v : null;
}
