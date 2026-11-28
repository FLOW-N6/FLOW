// Preview of a mail file (`.eml`, `.emlx`): sender, recipients, subject, the text (or the HTML source or
// the header lines) and the attachment list, read from the file itself via `api.mediaUrl`. HTML is shown
// as source text only; nothing is loaded from the network. What cannot be read as a message falls back
// to the given viewer (hex).
import { useEffect, useState, type ReactNode } from "react";
import { formatBytes } from "../../../format";
import { t } from "../../../i18n";
import { MailView, Sec, mailRow } from "../../DetailSections";
import { fetchByteRange, isAbortError } from "../fetch-bytes";
import { ViewerLoading } from "../ViewerStatus";
import { MAIL_PREVIEW_MAX_BYTES, parseMail, type ParsedMail } from "./mail-parse";

type State = { phase: "loading" } | { phase: "ready"; mail: ParsedMail; shown: number; total: number | null } | { phase: "fallback" };

export function MailPreview({ url, size, fallback }: { url: string; size: number | null; fallback: ReactNode }) {
  const [state, setState] = useState<State>({ phase: "loading" });

  useEffect(() => {
    const controller = new AbortController();
    setState({ phase: "loading" });
    fetchByteRange(url, 0, MAIL_PREVIEW_MAX_BYTES, controller.signal)
      .then(({ bytes, total }) => {
        if (controller.signal.aborted) return;
        const mail = parseMail(bytes);
        const all = total ?? size;
        setState(mail ? { phase: "ready", mail, shown: bytes.length, total: all !== null && bytes.length < all ? all : null } : { phase: "fallback" });
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted || isAbortError(error)) return;
        setState({ phase: "fallback" });
      });
    return () => controller.abort();
  }, [url, size]);

  if (state.phase === "loading") return <ViewerLoading label={t("Loading text …")} />;
  if (state.phase === "fallback") return <>{fallback}</>;
  const { mail } = state;
  return (
    <div className="viewer-stack">
      {state.total !== null ? (
        <p className="office-pane__notice" role="note">
          {t("Truncated: showing the first {shown} of {total}.", { shown: formatBytes(state.shown), total: formatBytes(state.total) })}
        </p>
      ) : null}
      <MailView
        head={[
          ...mailRow(t("Subject"), mail.subject),
          ...mailRow(t("From"), mail.from),
          ...mailRow(t("To"), mail.to),
          ...mailRow("Cc", mail.cc),
          // The Date header as it stands in the file (sender's clock and zone), not converted.
          ...(mail.date ? [{ label: t("Time"), value: <span className="st-mono">{mail.date}</span>, copy: mail.date }] : [])
        ]}
        text={mail.text}
        html={mail.html}
        headers={mail.headers}
      />
      {mail.attachments.length ? (
        <Sec title={t("Attachments")} note={String(mail.attachments.length)}>
          <ul className="st-attachments">
            {mail.attachments.map((a, i) => (
              <li key={i}>
                <span className="st-nearby__row">
                  <span className="st-nearby__text">{a.name || a.type}</span>
                  <span className="st-mut">
                    {a.type} · {formatBytes(a.size)}
                  </span>
                </span>
              </li>
            ))}
          </ul>
        </Sec>
      ) : null}
    </div>
  );
}
