// One way to call the case API outside the data adapter (agent, AI services, verification,
// contributions, ffmpeg): JSON in, JSON out, the server's error text as the message.
import { ApiError } from "./types";
import { parseJson } from "./json";
import { ts } from "../i18n/server";
import { url as caseUrl } from "../base";

export type RequestOptions = {
  /** Body sent as is instead of `body` as JSON (e.g. an imported text file). */
  raw?: BodyInit;
  signal?: AbortSignal;
  /** The address belongs to the server, not to the case of this page (sign-in, list of cases). */
  root?: boolean;
  /** `false`: an ended session (401 `login`) is only reported, the page is not reloaded – for the
   *  request that decides whether the sign-in page is shown. */
  loginReload?: boolean;
};

/**
 * Request to the API of the open case. A failed answer throws [`ApiError`] with the server's
 * message (`{ error, code }` or plain text; fixed messages translated via `ts()`), its status and
 * code. An empty answer (204, 202 without body) gives `undefined`; numbers stay exact (`parseJson`).
 */
export async function apiRequest<T>(method: string, url: string, body?: unknown, opts: RequestOptions = {}): Promise<T> {
  const res = await fetch(opts.root ? url : caseUrl(url), {
    method,
    headers: body === undefined || opts.raw !== undefined ? undefined : { "Content-Type": "application/json" },
    body: opts.raw ?? (body === undefined ? undefined : JSON.stringify(body)),
    signal: opts.signal
  });
  const text = await res.text().catch(() => "");
  if (!res.ok) {
    let msg = text.trim() || `${res.status}`;
    let code: string | undefined;
    try {
      const j = JSON.parse(text) as { error?: string; code?: string };
      msg = j.error ?? `${res.status}`;
      code = j.code;
    } catch {
      // plain text or empty
    }
    // Case server (ADR 0079): the session ended. The page starts over with the sign-in.
    if (res.status === 401 && code === "login" && opts.loginReload !== false) window.location.reload();
    throw new ApiError(ts(msg), res.status, code);
  }
  return (text ? parseJson(text) : undefined) as T;
}
