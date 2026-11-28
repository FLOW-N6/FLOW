import { useEffect, useState } from "react";
import { Icon } from "../icons";
import { Busy } from "../components/Busy";
import { formatCount, formatTime } from "../format";
import { t, tn } from "../i18n";
import { FilePicker } from "./FilePicker";
import { Frame } from "./Frame";
import { launcher, type LauncherStatus, type RecentCase } from "./api";
import { openCaseConfirmed } from "./IndexBuild";

/** Shorten `content:<sha256>` (without Git); Git commits stay as they are. */
function catalogVersion(v: string): string {
  return v.startsWith("content:") ? t("Content {hash}", { hash: v.slice(8, 20) }) : v;
}

function RecentList({ recent, onOpen, busy }: { recent: RecentCase[]; onOpen: (r: RecentCase) => void; busy: boolean }) {
  if (!recent.length) return <p className="reports-hint">{t("No cases opened yet.")}</p>;
  return (
    <ul className="reports-job-list">
      {recent.map((r) => (
        <li key={r.path} className="reports-job">
          <button type="button" className="wb-recent" disabled={!r.exists || busy} onClick={() => onOpen(r)} title={r.exists ? r.path : t("Not found: {path}", { path: r.path })}>
            <span className="wb-recent__icon" aria-hidden="true">
              <Icon name="case" size={18} />
            </span>
            <span className="wb-recent__main">
              <strong>{r.name}</strong>
              <span className="wb-recent__path">{r.path}</span>
              <span className="reports-job__meta">
                {r.exists ? null : t("not found · ")}
                {r.summary?.artifacts != null ? tn(r.summary.artifacts, "1 artifact · ", "{n} artifacts · ", { n: formatCount(r.summary.artifacts) }) : null}
                {t("last opened {time}", { time: formatTime(r.openedMs) })}
              </span>
            </span>
          </button>
        </li>
      ))}
    </ul>
  );
}

/** Entry of FLOW Explore without an opened case: recently opened cases or choose a case. */
export function ViewerStart({ onOpened }: { onOpened: () => void }) {
  const [st, setSt] = useState<LauncherStatus | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [picking, setPicking] = useState(false);

  useEffect(() => {
    launcher
      .status()
      .then(setSt)
      .catch((e: Error) => setErr(e.message));
  }, []);

  const open = async (path: string, img?: string | null) => {
    setErr(null);
    setBusy(true);
    try {
      // A rebuild of the case index (hours for large cases) only on confirmation.
      if (await openCaseConfirmed(path, img)) onOpened();
      else setBusy(false);
    } catch (e) {
      setErr((e as Error).message);
      setBusy(false);
    }
  };

  const cat = st?.catalog;
  return (
    <Frame title="FLOW Explore" sub={t("View cases – local, no network")}>
      <section className="reports-builder wb-launch__pane">
        <div className="reports-builder__scroll">
          <header className="reports-builder__head">
            <h3>{t("Open case")}</h3>
            <p>{t("Recently opened cases, or choose a case.db or case folder on this computer.")}</p>
          </header>
          <section className="reports-step">
            <div className="reports-step__head">
              <h4>{t("Cases")}</h4>
              <span className="reports-step__meta">{st?.recent.length ? st.recent.length : null}</span>
            </div>
            {/* While the list loads, a spinner: "No cases opened yet" would be wrong for a moment. */}
            {st ? <RecentList recent={st.recent} busy={busy} onOpen={(r) => void open(r.path, r.image)} /> : err ? null : <Busy variant="block" label={t("Loading cases")} />}
          </section>
          {err ? <p className="wb-error">{err}</p> : null}
          {cat?.version ? (
            <p className="reports-hint wb-launch__catalog" title={cat.path ?? undefined}>
              {t("Catalog {version} · {n} description files", { version: catalogVersion(cat.version), n: formatCount(cat.descriptions ?? 0) })}
            </p>
          ) : null}
        </div>
        <footer className="reports-builder__footer">
          <div className="reports-builder__summary" />
          <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={busy || !st} onClick={() => setPicking(true)}>
            {t("Open case …")}
          </button>
        </footer>
      </section>
      {picking ? (
        <FilePicker
          mode="case"
          roots={st?.roots ?? []}
          start={st?.recent[0]?.path ?? ""}
          onCancel={() => setPicking(false)}
          onPick={(p) => {
            setPicking(false);
            void open(p);
          }}
        />
      ) : null}
      {/* The server opens the case file (large cases: a few seconds); the same screen then stays until the viewer is ready. */}
      <Busy variant="page" active={busy} label={t("Opening case …")} />
    </Frame>
  );
}
