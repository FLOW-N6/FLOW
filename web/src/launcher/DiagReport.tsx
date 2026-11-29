// "Report a problem" (ADR 0090 §7, ADR 0091 phase 8): the diagnostic report of this computer,
// shown in full. FLOW sends nothing; the user copies it, saves it, or opens a prefilled issue on
// GitHub and submits it there.
import { useState } from "react";
import { apiRequest } from "../adapter/request";
import { t } from "../i18n";
import { Busy } from "../components/Busy";

type Report = { text: string; issueUrl: string; events: number; withheld: number; truncated: boolean };

export function DiagReportSection() {
  const [report, setReport] = useState<Report | null>(null);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const create = () => {
    setBusy(true);
    setErr(null);
    apiRequest<Report>("GET", "/api/diag/report", undefined, { root: true })
      .then(setReport)
      .catch((e: Error) => setErr(e.message))
      .finally(() => setBusy(false));
  };

  const copy = () => {
    if (!report) return;
    void navigator.clipboard
      ?.writeText(report.text)
      .then(() => setCopied(true))
      .catch(() => setCopied(false));
  };

  const save = () => {
    if (!report) return;
    const url = URL.createObjectURL(new Blob([report.text], { type: "text/plain" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = "flow-diagnostic-report.txt";
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  };

  return (
    <details>
      <summary>{t("Report a problem")}</summary>
      <p>{t("The report contains only technical events (codes, versions, places in the program), no case data. It is shown here in full; FLOW sends nothing.")}</p>
      {!report ? (
        <button type="button" onClick={create} disabled={busy}>
          {t("Create report")}
        </button>
      ) : null}
      {busy ? <Busy variant="block" /> : null}
      {err ? <p className="wb-error">{err}</p> : null}
      {report ? (
        <>
          {report.withheld > 0 ? <p className="reports-hint">{t("{n} events withheld by the privacy check.", { n: report.withheld })}</p> : null}
          <pre className="hx3-about__text" lang="en">
            {report.text}
          </pre>
          <p>
            <button type="button" onClick={copy}>
              {copied ? t("Copied") : t("Copy")}
            </button>{" "}
            <button type="button" onClick={save}>
              {t("Save as file")}
            </button>{" "}
            <a href={report.issueUrl} target="_blank" rel="noopener noreferrer">
              {t("Open issue on GitHub")}
            </a>
          </p>
          {report.truncated ? <p className="reports-hint">{t("The report in the issue is shortened: attach the saved file.")}</p> : null}
        </>
      ) : null}
    </details>
  );
}
