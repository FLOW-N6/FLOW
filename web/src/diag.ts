// Errors of the user interface for the diagnostic log (ADR 0090, ADR 0091 phase 3).
//
// Only technical facts go to the local server (`POST /api/diag`, never further): the kind of the
// event, the class of the error from a fixed list, and the location in FLOW's own bundle (file
// name, line, column). Never the message, the stack text, the address of the page or any data
// shown: they may contain names, paths or contents of the evidence.

const KINDS = ["Error", "TypeError", "RangeError", "SyntaxError", "ReferenceError", "AbortError", "DOMException"] as const;
type Kind = (typeof KINDS)[number] | "other";

export type DiagReport = {
  event: "error" | "rejection" | "boundary";
  kind: Kind;
  file?: string;
  line?: number;
  col?: number;
};

function kindOf(e: unknown): Kind {
  const n = e instanceof Error || e instanceof DOMException ? e.name : "";
  return (KINDS as readonly string[]).includes(n) ? (n as Kind) : "other";
}

/** File name of FLOW's own bundle (`index-3f2a1b.js`), otherwise nothing. */
export function bundleFile(url: string | undefined): string | undefined {
  if (!url) return undefined;
  const name = url.split(/[\\/]/).pop() ?? "";
  return /^[A-Za-z0-9_.-]{1,80}\.(js|mjs)$/.test(name) ? name : undefined;
}

/** The first frame of a stack that lies in the bundle: file, line, column. */
export function firstFrame(stack: string | undefined): Pick<DiagReport, "file" | "line" | "col"> {
  if (!stack) return {};
  for (const m of stack.matchAll(/([^\s()@]+\.m?js):(\d+):(\d+)/g)) {
    const file = bundleFile(m[1]);
    if (file) return { file, line: Number(m[2]), col: Number(m[3]) };
  }
  return {};
}

export function reportOf(event: DiagReport["event"], e: unknown, file?: string, line?: number, col?: number): DiagReport {
  const frame = file ? { file: bundleFile(file), line, col } : firstFrame(e instanceof Error ? e.stack : undefined);
  return { event, kind: kindOf(e), ...frame };
}

let sent = 0;

/** Sends one report; at most 20 per page, failures are ignored (the log never blocks). */
export function send(r: DiagReport): void {
  if (sent >= 20) return;
  sent++;
  try {
    void fetch("/api/diag", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(r),
      keepalive: true,
    }).catch(() => undefined);
  } catch {
    // no server (exported HTML report): nothing to do
  }
}

/** Global handlers; call once at start, only when a FLOW server serves the page. */
export function installDiag(): void {
  window.addEventListener("error", (ev) => {
    // Resource errors (images, media) are not program errors.
    if (!(ev instanceof ErrorEvent)) return;
    send(reportOf("error", ev.error, ev.filename, ev.lineno, ev.colno));
  });
  window.addEventListener("unhandledrejection", (ev) => send(reportOf("rejection", ev.reason)));
}
