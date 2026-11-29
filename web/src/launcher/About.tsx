import { useEffect, useRef, useState } from "react";
import { apiRequest } from "../adapter/request";
import { Busy } from "../components/Busy";
import { formatCount } from "../format";
import { Icon } from "../icons";
import { t, useLang } from "../i18n";
import { useDialog } from "./useDialog";
import { DiagReportSection } from "./DiagReport";

// "About FLOW" (gear menu of every program): versions and the legal notices – licence, no
// warranty, the licences of third-party parts (GPLv3 §5(d): an interactive program shows them).

interface AboutInfo {
  versions: { program: string; engine: string; caseSchema: number; descriptionSchema: number };
  catalog: { path: string | null; version?: string; descriptions?: number; error?: string } | null;
  license: string;
}

/** The licence notice as the licence asks for it (its English wording is the binding one). */
/** Copyright notice and source of the program (AGPL-3.0 §5 d "Appropriate Legal Notices", §13
 *  source for users over a network). Not translated: a legal statement. */
const COPYRIGHT = "© 2026 FLOW contributors";
const SOURCE_URL = "https://github.com/FLOW-N6/FLOW";

const NOTICE = `FLOW – Copyright ${COPYRIGHT}

This program is free software: you can redistribute it and/or modify it under the terms of the GNU Affero General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version.

This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU Affero General Public License for more details.

You should have received a copy of the GNU Affero General Public License along with this program (file LICENSE). If not, see https://www.gnu.org/licenses/.`;

const openListeners = new Set<(open: boolean) => void>();

/** Opens the dialog (from a menu that closes itself right after). */
export function openAbout() {
  openListeners.forEach((f) => f(true));
}

/** Mounted once next to the help layer; shows the dialog while it is open. */
export function AboutHost() {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    openListeners.add(setOpen);
    return () => void openListeners.delete(setOpen);
  }, []);
  return open ? <AboutDialog onClose={() => setOpen(false)} /> : null;
}

/** Menu row "About FLOW …". */
export function AboutItem({ onOpen }: { onOpen?: () => void }) {
  return (
    <button
      type="button"
      role="menuitem"
      className="rail__user-item"
      onClick={() => {
        onOpen?.();
        openAbout();
      }}
    >
      <Icon name="info" />
      <span>{t("About FLOW …")}</span>
    </button>
  );
}

function catalogVersion(v: string): string {
  return v.startsWith("content:") ? t("Content {hash}", { hash: v.slice(8, 20) }) : v;
}

function AboutDialog({ onClose }: { onClose: () => void }) {
  useLang();
  const [info, setInfo] = useState<AboutInfo | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [third, setThird] = useState<string | null>(null);
  const [thirdErr, setThirdErr] = useState<string | null>(null);
  const dialog = useRef<HTMLDivElement>(null);
  useDialog(dialog, onClose);

  useEffect(() => {
    apiRequest<AboutInfo>("GET", "/api/launcher/about")
      .then(setInfo)
      .catch((e: Error) => setErr(e.message));
  }, []);

  /** The third-party texts are large: only fetched when the section is opened. */
  const loadThird = () => {
    if (third !== null) return;
    setThird("");
    apiRequest<{ text: string }>("GET", "/api/launcher/licenses")
      .then((r) => setThird(r.text))
      .catch(() => setThirdErr(t("The licences of third-party parts are in the file THIRD_PARTY_LICENSES next to the program.")));
  };

  const v = info?.versions;
  const cat = info?.catalog;
  return (
    <div className="wb-picker" role="presentation" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div ref={dialog} className="wb-picker__dialog hx3-portable hx3-about" role="dialog" aria-modal="true" aria-label={t("About FLOW")}>
        <header className="wb-picker__head">
          <h3>{t("About FLOW")}</h3>
          <button type="button" className="wb-source__close" aria-label={t("Close")} onClick={onClose}>
            ×
          </button>
        </header>
        <div className="hx3-portable__body">
          {err ? <p className="wb-error">{err}</p> : null}
          {!info && !err ? <Busy variant="block" /> : null}
          {v ? (
            <dl className="hx3-about__facts">
              <dt>FLOW</dt>
              <dd>{v.program}</dd>
              <dt>{t("Engine")}</dt>
              <dd>{v.engine}</dd>
              <dt>{t("Case file schema")}</dt>
              <dd>{v.caseSchema}</dd>
              <dt>{t("Description schema")}</dt>
              <dd>{v.descriptionSchema}</dd>
              <dt>{t("Catalog")}</dt>
              <dd title={cat?.path ?? undefined}>{cat?.version ? t("Catalog {version} · {n} description files", { version: catalogVersion(cat.version), n: formatCount(cat.descriptions ?? 0) }) : (cat?.error ?? "–")}</dd>
            </dl>
          ) : null}
          <p>{COPYRIGHT}</p>
          <p>{t("FLOW is free software under the GNU Affero General Public License, version 3 or later (AGPL-3.0-or-later).")}</p>
          <p>
            <strong>{t("FLOW comes with absolutely no warranty, to the extent permitted by law.")}</strong>
          </p>
          <p>
            {t("Source code")}:{" "}
            <a href={SOURCE_URL} target="_blank" rel="noopener noreferrer">
              {SOURCE_URL}
            </a>
          </p>
          <details>
            <summary>{t("Licence notice (English, binding)")}</summary>
            <pre className="hx3-about__text" lang="en">
              {NOTICE}
            </pre>
          </details>
          <DiagReportSection />
          <details onToggle={(e) => (e.currentTarget as HTMLDetailsElement).open && loadThird()}>
            <summary>{t("Licences of third-party parts")}</summary>
            {thirdErr ? <p className="reports-hint">{thirdErr}</p> : third ? <pre className="hx3-about__text" lang="en">{third}</pre> : <Busy variant="block" />}
          </details>
        </div>
      </div>
    </div>
  );
}
