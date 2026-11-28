// Location analyses below the map: stops, stays near a place, daily routes.
// Results are derived (computed from the locations of the selection), not from the source.

import { useEffect, useMemo, useState } from "react";
import type { GeoPoint } from "../adapter";
import { formatCount, formatTime, getZone } from "../format";
import { findMeetings, findStops, journal, MEETING_PAIRS_MAX, nearPlace, validTime, type Meeting, type Stop, type Visit } from "../geo";
import { useApp } from "../state";
import { t, tn } from "../i18n";

export type Place = { lat: number; lon: number; radius: number; label: string };
type Tab = "stops" | "place" | "days" | "meetings";

const minutes = (s: number) => (s >= 3600 ? `${Math.floor(s / 3600)} h ${Math.round((s % 3600) / 60)} min` : `${Math.round(s / 60)} min`);

export function GeoAnalysis({ points, trackPoints, sample, onPick, stops, setStops, place, setPlace, picking, setPicking }: {
  points: GeoPoint[];
  /** Positions of the device (`views.map.subject: device`, G2): stops, daily routes and
   *  meetings are built only from these; proximity to a place uses all points. */
  trackPoints: GeoPoint[];
  /** Truncated selection (G1): the points are every `every`-th of `total`. */
  sample: { total: number; every: number } | null;
  onPick: (ids: number[], lat: number, lon: number) => void;
  stops: Stop[] | null;
  setStops: (s: Stop[] | null) => void;
  place: Place | null;
  setPlace: (p: Place | null) => void;
  picking: boolean;
  setPicking: (b: boolean) => void;
}) {
  const { meta } = useApp();
  const [tab, setTab] = useState<Tab>("stops");
  const [minMin, setMinMin] = useState(10);
  const [radius, setRadius] = useState(100);
  const [maxKmh, setMaxKmh] = useState(5);
  const [gaps, setGaps] = useState(false);
  const [draft, setDraft] = useState<{ lat: number | string; lon: number | string; radius: number }>({ lat: place?.lat ?? "", lon: place?.lon ?? "", radius: place?.radius ?? 200 });
  // Place selected on the map: update the fields, otherwise "Find stays" would set the old
  // (empty) values and move the place.
  useEffect(() => {
    if (place) setDraft({ lat: place.lat, lon: place.lon, radius: place.radius });
  }, [place]);
  const titleOf = (id: string) => meta.descriptions.find((d) => d.id === id)?.title ?? id;
  const title = (id: string, source?: string) => (source ? `${source} · ${titleOf(id)}` : titleOf(id));
  const sources = useMemo(() => new Set(trackPoints.map((p) => p.source).filter(Boolean)), [trackPoints]);
  const [meetRadius, setMeetRadius] = useState(100);
  const [meetMinutes, setMeetMinutes] = useState(15);
  const [meetings, setMeetings] = useState<{ meetings: Meeting[]; capped: boolean } | null>(null);
  // Different selection (filter): do not keep hits of the old points (the map resets stops).
  useEffect(() => setMeetings(null), [trackPoints]);
  const timedCount = trackPoints.filter((p) => validTime(p.time)).length;
  const visits: Visit[] = useMemo(() => (place ? nearPlace(points, place) : []), [points, place]);
  const days = useMemo(() => (tab === "days" ? journal(trackPoints, getZone()) : []), [trackPoints, tab]);

  return (
    <section className="geo-analysis" aria-label={t("Analysis")}>
      <div className="geo-analysis__head">
        <div className="viewer-tab-bar" role="tablist">
          {(
            [
              ["stops", t("Stops")],
              ["place", t("Proximity to a place")],
              ["days", t("Daily routes")],
              ...(sources.size > 1 ? [["meetings", t("Meetings")]] : [])
            ] as Array<[Tab, string]>
          ).map(([k, l]) => (
            <button key={k} type="button" role="tab" aria-selected={tab === k} className={tab === k ? "viewer-tab viewer-tab--active" : "viewer-tab"} onClick={() => setTab(k)}>
              {l}
            </button>
          ))}
        </div>
        <span className="list-match__muted" title={t("Computed from the locations in the selection, not from the source. Stops, daily routes and meetings use positions of the device only, not locations shared by others, searches or saved places.")}>
          {t("derived · {n} device positions with time", { n: formatCount(timedCount) })}
          {sample ? ` · ${t("sample: every {k}th of {total} points", { k: sample.every, total: formatCount(sample.total) })}` : ""}
        </span>
      </div>
      {!trackPoints.length && points.length ? <p className="list-match__hint">{t("No positions of the device in the selection: stops, daily routes and meetings need locations the catalog marks as positions of the device.")}</p> : null}
      {tab === "stops" ? (
        <div className="geo-analysis__body">
          <form
            className="geo-analysis__form"
            onSubmit={(e) => {
              e.preventDefault();
              setStops(findStops(trackPoints, { minSeconds: minMin * 60, radius, maxKmh, gaps }));
            }}
          >
            <label>
              {t("Minimum duration (min)")}
              <input type="number" min={1} value={minMin} onChange={(e) => setMinMin(Number((e.target as HTMLInputElement).value) || 1)} />
            </label>
            <label>
              {t("Radius (m)")}
              <input type="number" min={5} value={radius} onChange={(e) => setRadius(Number((e.target as HTMLInputElement).value) || 5)} />
            </label>
            <label>
              {t("At most (km/h)")}
              <input type="number" min={1} value={maxKmh} onChange={(e) => setMaxKmh(Number((e.target as HTMLInputElement).value) || 1)} />
            </label>
            <label className="geo-analysis__check">
              <input type="checkbox" checked={gaps} onChange={(e) => setGaps(e.currentTarget.checked)} />
              {t("Gaps (periods without recording)")}
            </label>
            <button type="submit" className="ui-button ui-button--tonal ui-button--sm">
              {t("Find stops")}
            </button>
            {stops ? (
              <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setStops(null)}>
                {t("Hide")}
              </button>
            ) : null}
          </form>
          {stops ? (
            stops.length ? (
              <ul className="geo-analysis__list">
                {stops.map((s, i) => (
                  <li key={i}>
                    <button type="button" className="list-match__link" onClick={() => onPick(s.ids, s.lat, s.lon)}>
                      {s.kind === "slow" ? t("Stop") : t("Gap")} · {minutes(s.seconds)}
                    </button>
                    <span className="list-match__muted">
                      {" "}
                      · {formatTime(s.from)} – {formatTime(s.to)} · {title(s.descriptionId, s.source)} · {s.lat.toFixed(5)}, {s.lon.toFixed(5)}
                      {s.kind === "slow" ? ` · ${tn(s.count, "{n} point", "{n} points")}` : ""}
                    </span>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="list-match__hint">{t("No stops with these values.")}</p>
            )
          ) : (
            <p className="list-match__hint">{t("Dwelling: points stay within the radius and move slower than the maximum speed, for at least the minimum duration.")}</p>
          )}
        </div>
      ) : tab === "place" ? (
        <div className="geo-analysis__body">
          <form
            className="geo-analysis__form"
            onSubmit={(e) => {
              e.preventDefault();
              // Empty fields are not a coordinate (Number("") would be 0); allow decimal comma.
              const num = (v: number | string) => (String(v).trim() === "" ? NaN : Number(String(v).trim().replace(",", ".")));
              const lat = num(draft.lat);
              const lon = num(draft.lon);
              if (Number.isFinite(lat) && Number.isFinite(lon) && Math.abs(lat) <= 90 && Math.abs(lon) <= 180) setPlace({ lat, lon, radius: Number(draft.radius) || 200, label: t("Place") });
            }}
          >
            <label>
              {t("Latitude")}
              <input type="text" inputMode="decimal" value={String(draft.lat)} onChange={(e) => setDraft({ ...draft, lat: (e.target as HTMLInputElement).value })} />
            </label>
            <label>
              {t("Longitude")}
              <input type="text" inputMode="decimal" value={String(draft.lon)} onChange={(e) => setDraft({ ...draft, lon: (e.target as HTMLInputElement).value })} />
            </label>
            <label>
              {t("Radius (m)")}
              <input type="number" min={5} value={draft.radius} onChange={(e) => setDraft({ ...draft, radius: Number((e.target as HTMLInputElement).value) || 5 })} />
            </label>
            <button type="submit" className="ui-button ui-button--tonal ui-button--sm">
              {t("Find visits")}
            </button>
            <button type="button" className={picking ? "ui-button ui-button--primary ui-button--sm" : "ui-button ui-button--ghost ui-button--sm"} aria-pressed={picking} onClick={() => setPicking(!picking)}>
              {picking ? t("Click on the map …") : t("Pick place on map")}
            </button>
            {place ? (
              <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setPlace(null)}>
                {t("Remove place")}
              </button>
            ) : null}
          </form>
          {place ? (
            visits.length ? (
              <ul className="geo-analysis__list">
                {visits.map((v, i) => (
                  <li key={i}>
                    <button type="button" className="list-match__link" onClick={() => onPick(v.ids, place.lat, place.lon)}>
                      {formatTime(v.from)} – {formatTime(v.to)}
                    </button>
                    <span className="list-match__muted">
                      {" "}
                      · {minutes((v.to - v.from) / 1000)} · {tn(v.count, "{n} point", "{n} points")} · {t("up to {m} m", { m: Math.round(v.maxDistance) })} · {title(v.descriptionId, v.source)}
                    </span>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="list-match__hint">{t("No points within the radius.")}</p>
            )
          ) : (
            <p className="list-match__hint">{t("Enter coordinates or pick a place on the map; continuous visits within the radius are shown.")}</p>
          )}
        </div>
      ) : tab === "meetings" ? (
        <div className="geo-analysis__body">
          <form
            className="geo-analysis__form"
            onSubmit={(e) => {
              e.preventDefault();
              setMeetings(findMeetings(trackPoints, { radius: meetRadius, minutes: meetMinutes }));
            }}
          >
            <label>
              {t("Radius (m)")}
              <input type="number" min={5} value={meetRadius} onChange={(e) => setMeetRadius(Number((e.target as HTMLInputElement).value) || 5)} />
            </label>
            <label>
              {t("Time window (min)")}
              <input type="number" min={1} value={meetMinutes} onChange={(e) => setMeetMinutes(Number((e.target as HTMLInputElement).value) || 1)} />
            </label>
            <button type="submit" className="ui-button ui-button--tonal ui-button--sm">
              {t("Find meetings")}
            </button>
          </form>
          {meetings?.capped ? (
            <p className="list-match__hint" role="status">
              {t("Stopped after {n} point pairs: later meetings are missing. Narrow the time range or the radius.", { n: formatCount(MEETING_PAIRS_MAX) })}
            </p>
          ) : null}
          {meetings ? (
            meetings.meetings.length ? (
              <ul className="geo-analysis__list">
                {meetings.meetings.map((m, i) => (
                  <li key={i}>
                    <button type="button" className="list-match__link" onClick={() => onPick(m.ids, m.lat, m.lon)}>
                      {m.a} ↔ {m.b}
                    </button>
                    <span className="list-match__muted">
                      {" "}
                      · {formatTime(m.from)} – {formatTime(m.to)} · {t("{n} point pairs", { n: m.count })} · {t("from {m} m", { m: Math.round(m.minDistance) })}
                    </span>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="list-match__hint">{t("No meetings with these values.")}</p>
            )
          ) : (
            <p className="list-match__hint">{t("Meetings: points of two sources (devices) at most the radius and the time window apart. Derived, not proof of an encounter.")}</p>
          )}
        </div>
      ) : (
        <div className="geo-analysis__body">
          {days.length ? (
            <table className="geo-analysis__table">
              <thead>
                <tr>
                  <th>{t("Day")}</th>
                  <th>{t("Source")}</th>
                  <th>{t("First point")}</th>
                  <th>{t("Last point")}</th>
                  <th>{t("Points")}</th>
                  <th>{t("Distance")}</th>
                </tr>
              </thead>
              <tbody>
                {days.map((d) => (
                  <tr key={`${d.day}|${d.source ?? ""}|${d.descriptionId}`}>
                    <td>{d.day}</td>
                    <td>{title(d.descriptionId, d.source)}</td>
                    <td>{formatTime(d.first)}</td>
                    <td>{formatTime(d.last)}</td>
                    <td>{formatCount(d.count)}</td>
                    <td>{d.meters >= 1000 ? `${(d.meters / 1000).toFixed(1)} km` : `${d.meters} m`}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          ) : (
            <p className="list-match__hint">{t("No points with time.")}</p>
          )}
          <p className="list-match__hint">{t("Distance: straight line between consecutive points of the same source; days in the selected time zone.")}</p>
        </div>
      )}
    </section>
  );
}
