// Encoding of a text file for the preview: byte order mark, valid UTF-8, otherwise Windows-1252.
// No dependencies (checked by scripts/ui-check.ts).

export type DecodedText = { text: string; encoding: "UTF-8" | "UTF-16 LE" | "UTF-16 BE" | "Windows-1252"; /** No sign in the file: read as Windows-1252 because it is not valid UTF-8. */ guessed: boolean };

/** `cut`: more bytes follow; a character cut in half at the end is left out instead of shown as "�". */
export function decodeText(bytes: Uint8Array, cut: boolean): DecodedText {
  const opts = { stream: cut };
  if (bytes[0] === 0xff && bytes[1] === 0xfe) return { text: new TextDecoder("utf-16le").decode(bytes, opts), encoding: "UTF-16 LE", guessed: false };
  if (bytes[0] === 0xfe && bytes[1] === 0xff) return { text: new TextDecoder("utf-16be").decode(bytes, opts), encoding: "UTF-16 BE", guessed: false };
  try {
    return { text: new TextDecoder("utf-8", { fatal: true }).decode(bytes, opts), encoding: "UTF-8", guessed: false };
  } catch {
    // Marked as UTF-8 but damaged: shown as such, the damaged places as "�".
    if (bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) return { text: new TextDecoder("utf-8").decode(bytes, opts), encoding: "UTF-8", guessed: false };
    return { text: new TextDecoder("windows-1252").decode(bytes), encoding: "Windows-1252", guessed: true };
  }
}
