// Relations (ADR 0030): labels, icons and limits shared by canvas and viewer area.

import type { RelEdge, RelEntity, RelKind } from "../../adapter";
import { formatCount } from "../../format";
import { t } from "../../i18n";

/** Upper limit of visible entities: beyond it layout and drawing block the UI. */
export const MAX_VISIBLE = 600;
/** „Show more connections“: this many neighbours per step. */
export const NEIGHBOR_PAGE = 15;
export const NEIGHBOR_MANY = 100;

export type IconKey = "person" | "user" | "tel" | "mail" | "name" | "device" | "place";

/** Plain line drawings on a 24-unit grid; the colour comes from the design tokens. */
export const ICONS: Record<IconKey, string> = {
  person: "M12 11.5a3.8 3.8 0 1 0 0-7.6 3.8 3.8 0 0 0 0 7.6Z M4.8 20.2c.7-3.4 3.6-5.4 7.2-5.4s6.5 2 7.2 5.4",
  user: "M9.6 11a3.4 3.4 0 1 0 0-6.8 3.4 3.4 0 0 0 0 6.8Z M3.4 19.8c.6-3.1 3-4.9 6.2-4.9 1 0 1.9.2 2.7.5 M15.4 12.2h4.2a.9.9 0 0 1 .9.9v6.8a.9.9 0 0 1-.9.9h-4.2a.9.9 0 0 1-.9-.9v-6.8a.9.9 0 0 1 .9-.9Z M16.9 18.6h1.2",
  tel: "M6.8 3.8h2.9l1.3 3.9-2 1.4a10.4 10.4 0 0 0 5.2 5.2l1.4-2 3.9 1.3v2.9a1.9 1.9 0 0 1-2 1.9A14.6 14.6 0 0 1 4.9 5.8a1.9 1.9 0 0 1 1.9-2Z",
  mail: "M3.6 6.4h16.8v11.2H3.6z M3.9 6.9l8.1 5.9 8.1-5.9",
  name: "M4.2 12.3V5.2h7.1l8.5 8.5-7.1 7.1z M8.2 8.7h.01",
  device: "M8.2 3.2h7.6a1.6 1.6 0 0 1 1.6 1.6v14.4a1.6 1.6 0 0 1-1.6 1.6H8.2a1.6 1.6 0 0 1-1.6-1.6V4.8a1.6 1.6 0 0 1 1.6-1.6Z M10.9 17.9h2.2",
  place: "M12 20.8s-6.3-5.8-6.3-10.7a6.3 6.3 0 0 1 12.6 0c0 4.9-6.3 10.7-6.3 10.7Z M12 12.4a2.4 2.4 0 1 0 0-4.8 2.4 2.4 0 0 0 0 4.8Z"
};

export function iconOf(e: Pick<RelEntity, "type" | "subtype">): IconKey {
  if (e.type === "person") return e.subtype === "user" ? "user" : "person";
  if (e.type === "identifier") return e.subtype === "tel" ? "tel" : e.subtype === "mail" ? "mail" : "name";
  return e.type;
}

export function Icon({ name, size = 16 }: { name: IconKey; size?: number }) {
  return (
    <svg className={`rel-icon rel-icon--${name}`} viewBox="0 0 24 24" width={size} height={size} fill="none" stroke="currentColor" strokeWidth={1.7} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d={ICONS[name]} />
    </svg>
  );
}

export function typeLabel(e: Pick<RelEntity, "type" | "subtype">): string {
  if (e.type === "person") return e.subtype === "user" ? t("Device user") : t("Person");
  if (e.type === "device") return t("Device");
  if (e.type === "place") return t("Place");
  return e.subtype === "tel" ? t("Phone number") : e.subtype === "mail" ? t("Email") : t("Name (valid only in its app)");
}

const coords = (e: RelEntity) => (e.lat === null || e.lon === null ? "" : `${e.lat.toFixed(5)}, ${e.lon.toFixed(5)}`);

/** Label of an entity: own label, otherwise the name from the source, otherwise the identifier. */
export function titleOf(e: RelEntity, caseName: string): string {
  if (e.customLabel) return e.customLabel;
  if (e.label) return e.label;
  if (e.type === "person") return e.subtype === "user" ? t("Device user") : (e.members[0]?.label ?? t("Contact without name"));
  if (e.type === "device") return caseName || t("Device");
  if (e.type === "place") return coords(e);
  return e.id;
}

/** Second line: the user's device, identifier(s) of the person, name for the identifier. */
export function subtitleOf(e: RelEntity, caseName: string): string | null {
  if (e.type === "person") {
    if (e.subtype === "user") return e.label || e.customLabel ? t("User of {device}", { device: e.secondary || caseName || t("Device") }) : e.secondary || caseName || null;
    if (!e.label && !e.customLabel) return e.members.length > 1 ? t("{n} identifiers", { n: e.members.length }) : null;
    return e.members.length === 1 ? e.members[0]!.label : e.members.length > 1 ? t("{n} identifiers", { n: e.members.length }) : null;
  }
  if (e.type === "identifier") return e.secondary || (e.customLabel ? e.label : null);
  if (e.type === "place") return e.customLabel ? coords(e) : null;
  return e.customLabel && e.label ? e.label : null;
}

/** Readable form of a view identifier when the entity is not currently loaded. */
export function idLabel(id: string): string {
  if (id === "person:nutzer" || id.startsWith("person:nutzer:")) return t("Device user");
  if (id.startsWith("person:")) return idLabel(id.slice(7));
  if (id.startsWith("tel:") || id.startsWith("mail:")) return id.slice(id.indexOf(":") + 1);
  if (id.startsWith("name:")) return id.split(":").slice(2).join(":") || id;
  return id;
}

export const KIND_ORDER: RelKind[] = ["message", "call", "email", "uses", "place", "owns"];

export function kindLabel(k: RelKind): string {
  switch (k) {
    case "message":
      return t("Messages");
    case "call":
      return t("Calls");
    case "email":
      return t("E-mails");
    case "uses":
      return t("uses identifier");
    case "place":
      return t("Locations");
    default:
      return t("Device user");
  }
}

/** „Messages: 52 · Calls: 7“ */
export function edgeSummary(e: RelEdge): string {
  return KIND_ORDER.filter((k) => e.kinds[k])
    .map((k) => (k === "owns" ? kindLabel(k) : `${kindLabel(k)}: ${formatCount(e.kinds[k]!)}`))
    .join(" · ");
}

export const edgeKey = (a: string, b: string) => (a < b ? `${a}\u0000${b}` : `${b}\u0000${a}`);

/** Which slice of the neighbour list (ordered by volume) behind `visible` has room for `wanted` new ones. */
export function neighborWindow(visible: number, wanted: number): { limit: number; offset: number } {
  const end = Math.max(1, visible + wanted);
  const limit = Math.min(500, end);
  return { limit, offset: end - limit };
}
