// Direction and outcome of a call, read from what the source says. Two statements: an outgoing call
// can be missed or rejected too, and "rejected" is not "missed". No dependencies (scripts/ui-check.ts).

export type Direction = "incoming" | "outgoing" | "unknown";
export type CallOutcome = "missed" | "rejected";

type Data = Record<string, unknown>;

const words = (data: Data, names: string[]): string => names.map((n) => (typeof data[n] === "string" ? (data[n] as string).toLowerCase() : "")).join(" ");
const MISSED = /miss|unanswer|verpasst/;
const REJECTED = /reject|declin|abgelehnt/;
/** The kind of the call as the call log of the phone states it: "missed" and "rejected" are kinds of
 *  incoming calls there (CallLog.Calls.TYPE). */
const KIND = ["direction", "call_type"];
const RESULT = ["call_state", "call_result", "outcome"];

/** Direction from a direction word or the flags `outgoing`/`originated`. */
export function callDirection(data: Data): Direction {
  const all = words(data, [...KIND, ...RESULT]);
  const flag = typeof data.outgoing === "boolean" ? data.outgoing : typeof data.originated === "boolean" ? data.originated : null;
  if (/outgo|dial|ausgehend/.test(all) || flag === true) return "outgoing";
  if (/incom|receiv|eingehend/.test(all) || flag === false) return "incoming";
  const kind = words(data, KIND);
  return MISSED.test(kind) || REJECTED.test(kind) ? "incoming" : "unknown";
}

/** How the call ended, if the source says that nobody answered it; null otherwise. */
export function callOutcome(data: Data): CallOutcome | null {
  const all = words(data, [...KIND, ...RESULT]);
  if (REJECTED.test(all)) return "rejected";
  if (MISSED.test(all)) return "missed";
  return data.answered === false && callDirection(data) === "incoming" ? "missed" : null;
}
