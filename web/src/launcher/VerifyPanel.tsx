// "Verify image" (IMG-5): re-verifies an image or logical container that already exists – after
// copying or transport – against its acquisition report, the hashes stored inside it and, for
// logical acquisitions, the hash list of every file. Runs as a job of FLOW Acquire (progress,
// log, cancel), like `flowN6 image verify`.

import { useState } from "react";
import { t } from "../i18n";
import { PathField } from "./PathField";
import { useLauncher, type VerifyOutcome } from "./api";
import { Side } from "./Tool";

export function VerifyPanel({ image, report, onImage, onReport, onBrowseImage, onBrowseReport, onStarted }: {
  image: string;
  report: string;
  onImage: (v: string) => void;
  onReport: (v: string) => void;
  onBrowseImage: () => void;
  onBrowseReport: () => void;
  onStarted: (id: number) => void;
}) {
  const launcher = useLauncher();
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const start = async () => {
    setErr(null);
    setBusy(true);
    try {
      const r = await launcher.imageVerify(image.trim(), report);
      onStarted(r.id);
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  return (
    <details className="wb-more im-live" data-testid="verify-image">
      <summary>
        {t("Verify an existing image")}
        <span className="reports-hint"> · {t("after copying or transport")}</span>
      </summary>
      <p className="reports-hint">{t("Reads the image or logical acquisition again and compares it with its acquisition report, the hashes stored inside it and – for logical acquisitions – the hash of every file. Missing, extra and changed files are named.")}</p>
      <PathField label={t("Image or logical acquisition (first file)")} value={image} placeholder={t("e.g. D:\\Case\\disk.E01 or …\\files.aff4")} onChange={onImage} onBrowse={onBrowseImage} />
      <PathField label={t("Acquisition report (optional)")} value={report} placeholder={t("Default: the report next to the image")} onChange={onReport} onBrowse={onBrowseReport} />
      {err ? <p className="wb-error">{err}</p> : null}
      <div className="im-row">
        <button type="button" className="ui-button ui-button--md wb-button-secondary" disabled={busy || !image.trim()} onClick={() => void start()}>
          {t("Verify image")}
        </button>
      </div>
    </details>
  );
}

/** Result of a re-verification in the job view: verdict, what was compared, what differs. */
export function VerifyResult({ v }: { v: VerifyOutcome }) {
  const lg = v.logical;
  const list = (title: string, items: string[] | undefined) =>
    items?.length ? (
      <details className="wb-more" open={items.length <= 20}>
        <summary>
          {title} ({items.length})
        </summary>
        <ul className="im-verify-list">
          {items.slice(0, 500).map((f) => (
            <li key={f}>
              <code>{f}</code>
            </li>
          ))}
        </ul>
      </details>
    ) : null;
  return (
    <>
      <div className="wb-tiles">
        <div className={v.ok ? "wb-tile" : "wb-tile wb-tile--warn"}>
          <strong>{v.ok ? t("OK") : v.compared.length ? t("Mismatch") : t("Not compared")}</strong>
          <span>{t("Verification")}</span>
        </div>
        {lg ? (
          <>
            <div className="wb-tile">
              <strong>{lg.files}</strong>
              <span>{t("files in the container")}</span>
            </div>
            <div className={lg.missing.length + lg.unlisted.length + lg.mismatched.length + lg.stored_mismatched.length ? "wb-tile wb-tile--warn" : "wb-tile"}>
              <strong>{lg.matched}</strong>
              <span>{t("files match")}</span>
            </div>
          </>
        ) : (
          <div className={v.damaged ? "wb-tile wb-tile--warn" : "wb-tile"}>
            <strong>{v.damaged ? t("damaged") : t("readable")}</strong>
            <span>{t("Image")}</span>
          </div>
        )}
      </div>
      <Side
        title={t("Compared")}
        rows={v.compared.map((c) => ({ label: c, value: v.mismatches.includes(c) || (c === "hash list" && !!lg && !v.ok) ? t("Mismatch") : t("OK") }))}
      />
      {!v.compared.length ? <p className="wb-error">{t("Nothing to compare: no acquisition report and no hashes stored in the image.")}</p> : null}
      <table className="wb-hits im-hashes">
        <tbody>
          {v.hashes.md5 ? (
            <tr>
              <td>MD5</td>
              <td>
                <code className="wb-select">{v.hashes.md5}</code>
              </td>
            </tr>
          ) : null}
          {v.hashes.sha1 ? (
            <tr>
              <td>SHA-1</td>
              <td>
                <code className="wb-select">{v.hashes.sha1}</code>
              </td>
            </tr>
          ) : null}
          <tr>
            <td>{lg ? t("SHA-256 (list of all files)") : "SHA-256"}</td>
            <td>
              <code className="wb-select">{v.hashes.sha256}</code>
            </td>
          </tr>
        </tbody>
      </table>
      {lg ? (
        <>
          {list(t("Missing in the container"), lg.missing)}
          {list(t("In the container but not in the hash list"), lg.unlisted)}
          {list(t("Content differs from the hash list"), lg.mismatched)}
          {list(t("Content differs from the hash stored in the container"), lg.stored_mismatched)}
          {list(t("Unreadable"), lg.unreadable)}
        </>
      ) : (
        list(t("Damage"), v.damage)
      )}
      {v.report ? <p className="reports-hint">{t("Report: {path}", { path: v.report })}</p> : null}
    </>
  );
}
