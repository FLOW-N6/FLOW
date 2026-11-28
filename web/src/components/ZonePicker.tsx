// Display time zone (ADR 0062, addendum 2026-11-27): any IANA zone from a searchable list; the
// default stays UTC. The case file always stores UTC; only the display and the date filters follow.
import { useEffect, useMemo, useState } from "react";
import { Icon } from "../icons";
import { canonicalZone, getZone, onZoneChange, setZone, zoneList, type Zone } from "../format";
import { t } from "../i18n";
import { saveSetting } from "../launcher/settings";

/** Applies a display zone everywhere: this page, its `localStorage` and the shared settings, so
 *  FLOW's case list and FLOW Explore show their times in the same zone. Returns the applied zone
 *  (the canonical name, or UTC for an unknown one). */
export function chooseZone(z: Zone): Zone {
  setZone(z);
  const applied = getZone();
  try {
    localStorage.setItem("flown6-zone", applied);
  } catch {
    // without storage it applies only to this session
  }
  saveSetting({ zone: applied });
  return applied;
}

/** The display zone; redraws the caller when it changes (pages without the case state, e.g. FLOW). */
export function useDisplayZone(): Zone {
  const [zone, setZoneState] = useState(getZone());
  useEffect(() => onZoneChange(setZoneState), []);
  return zone;
}

/** Settings row: a text field with the zone list as suggestions. A zone takes effect as soon as the
 *  field holds a known name (picked from the list or typed in full); anything else is reverted when
 *  the field is left. */
export function ZoneItem({ zone, onZone, id = "flown6-zones" }: { zone: string; onZone: (z: string) => void; id?: string }) {
  const zones = useMemo(zoneList, []);
  const [draft, setDraft] = useState(zone);
  useEffect(() => setDraft(zone), [zone]);
  const valid = canonicalZone(draft);
  const apply = () => {
    if (valid && valid !== zone) onZone(valid);
    else if (!valid) setDraft(zone);
  };
  return (
    <label className="rail__user-item rail__user-item--select" title={t("Time zone of all shown times and of the date filters. The case file stores UTC.")}>
      <Icon name="timeline" />
      <span>{t("Time zone")}</span>
      <input
        className="zone-input"
        list={id}
        value={draft}
        aria-label={t("Time zone")}
        aria-invalid={!valid}
        spellcheck={false}
        autoComplete="off"
        onChange={(e) => {
          const v = e.currentTarget.value;
          setDraft(v);
          const c = canonicalZone(v);
          // Picked from the list or typed in full: at once.
          if (c && c !== zone && zones.some((z) => z.toLowerCase() === v.trim().toLowerCase())) onZone(c);
        }}
        onBlur={apply}
        onKeyDown={(e) => {
          if (e.key === "Enter") apply();
        }}
      />
      <datalist id={id}>
        {zones.map((z) => (
          <option key={z} value={z} />
        ))}
      </datalist>
    </label>
  );
}

/** [`ZoneItem`] for the program pages (FLOW, FLOW Process, …): applies the zone directly. */
export function GlobalZoneItem() {
  const zone = useDisplayZone();
  return <ZoneItem zone={zone} onZone={(z) => void chooseZone(z)} />;
}
