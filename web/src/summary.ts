import type { DescriptionInfo } from "./adapter/types";

/** Speaking key value – identical to `catalog::speaking_key` in Rust: not empty, not an opaque
 *  ID (digits, hex/UUID) and not a file path (without `://`, with `/` or `\`). */
export function speakingKey(s: string): boolean {
  const t = s.trim();
  if (!t) return false;
  const opaque = /^[0-9A-Fa-f\-_:{}]+$/.test(t);
  const path = !t.includes("://") && (t.includes("/") || t.includes("\\"));
  return !opaque && !path;
}

/** Summary of an artifact – identical to `catalog::summary` in Rust: one speaking
 *  key (the first), then the first non-empty string fields excluding the key field (three in total,
 *  declaration order), otherwise the first scalar values. */
export function summary(desc: DescriptionInfo | undefined, raw: Record<string, unknown>): string {
  // As in Rust: `data` without an object (damaged: NULL, text, number, list) → empty summary.
  const data: Record<string, unknown> = raw && typeof raw === "object" && !Array.isArray(raw) ? raw : {};
  const parts: string[] = [];
  for (const f of desc?.fields ?? []) {
    if (f.type !== "string" || !f.key) continue;
    const v = data[f.name];
    if (typeof v === "string" && speakingKey(v)) {
      parts.push(v.trim());
      break;
    }
  }
  for (const f of desc?.fields ?? []) {
    if (f.type !== "string" || f.key) continue;
    const v = data[f.name];
    if (typeof v === "string" && v.trim()) parts.push(v.trim());
    if (parts.length === 3) break;
  }
  if (!parts.length) {
    for (const v of Object.values(data)) {
      if (typeof v === "string" && v.trim()) parts.push(v.trim());
      else if (typeof v === "number" || typeof v === "boolean") parts.push(String(v));
      if (parts.length === 3) break;
    }
  }
  return clipSummary(parts.join(" · "));
}

/** Summary of a message for display: the text first, then who wrote it, then the plain summary
 *  `base` (at most three parts). The plain summary takes the first text fields in declaration order,
 *  which for many chat collections are direction, chat and IDs, so the message itself (and a search
 *  hit in it) would not be visible. `null` without a chat view or without text. */
export function chatSummary(desc: DescriptionInfo | undefined, raw: Record<string, unknown>, base: string): string | null {
  const chat = desc?.views?.chat;
  if (!chat || !raw || typeof raw !== "object") return null;
  const body = raw[chat.body];
  if (typeof body !== "string" || !body.trim()) return null;
  const parts: string[] = [];
  const add = (v: unknown) => {
    const x = typeof v === "string" ? v.trim() : "";
    if (x && !parts.includes(x) && parts.length < 3) parts.push(x);
  };
  add(body);
  add(raw[chat.sender]);
  for (const p of base ? base.split(" · ") : []) add(p);
  return clipSummary(parts.join(" · "));
}

/** At most 300 characters (not UTF-16 units) with "…", like the summary in Rust. */
export function clipSummary(joined: string): string {
  // Do not split huge texts into characters entirely: 300 characters fit into 600 UTF-16 units.
  if (joined.length <= 300) return joined;
  const head = [...joined.slice(0, 601)];
  return head.length > 300 || joined.length > 601 ? head.slice(0, 300).join("") + "…" : joined;
}
