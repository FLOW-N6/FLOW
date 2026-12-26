// OneNote tab of the file viewer (ADR 0092): a section (`.one`) as its pages – title, times,
// authors, the text in page order, links, embedded files (with a link to them as files under
// `[onenote]/…`) and text only earlier versions still hold – or a table of contents (`.onetoc2`)
// as its sections. Read on the server (`/api/files/onenote`); what it cannot read falls back to
// the given viewer (hex).
import { useEffect, useState, type ReactNode } from "react";
import { api, type OneNoteDoc, type OneNoteFile, type OneNotePage, type OneNoteParagraph } from "../../../adapter";
import { formatBytes, formatTime } from "../../../format";
import { isAbort } from "../../../hooks";
import { t } from "../../../i18n";
import { useApp } from "../../../state";
import { Hl } from "../../Highlight";
import { Rows, Sec, type Row } from "../../DetailSections";
import { ViewerLoading } from "../ViewerStatus";

/** File names the OneNote tab is offered for. */
export const ONENOTE_EXTENSIONS = /\.(one|onetoc2)$/i;

type State = { phase: "loading" } | { phase: "ready"; doc: OneNoteDoc } | { phase: "fallback"; error: string };

const time = (v: number | null) => (v === null ? "–" : formatTime(v * 1000));

export function OneNotePreview({ path, fallback }: { path: string; fallback: ReactNode }) {
  const [state, setState] = useState<State>({ phase: "loading" });
  useEffect(() => {
    if (!api.oneNote) {
      setState({ phase: "fallback", error: "" });
      return;
    }
    const controller = new AbortController();
    setState({ phase: "loading" });
    api
      .oneNote(path, controller.signal)
      .then((doc) => !controller.signal.aborted && setState({ phase: "ready", doc }))
      .catch((e: unknown) => {
        if (controller.signal.aborted || isAbort(e)) return;
        setState({ phase: "fallback", error: e instanceof Error ? e.message : String(e) });
      });
    return () => controller.abort();
  }, [path]);

  if (state.phase === "loading") return <ViewerLoading label={t("Reading OneNote file …")} />;
  if (state.phase === "fallback")
    return (
      <div className="viewer-stack">
        {state.error ? (
          <p className="office-pane__notice" role="note">
            {t("Not readable as OneNote: {error}", { error: state.error })}
          </p>
        ) : null}
        {fallback}
      </div>
    );
  const { doc } = state;
  return (
    <div className="viewer-stack">
      <Facts doc={doc} />
      {doc.warnings.length ? (
        <p className="office-pane__notice" role="note">
          {doc.warnings.join(" · ")}
        </p>
      ) : null}
      {doc.kind === "toc" ? <Toc doc={doc} /> : <Pages doc={doc} path={path} />}
    </div>
  );
}

function Facts({ doc }: { doc: OneNoteDoc }) {
  const rows: Row[] = [
    { label: t("Type"), value: doc.kind === "toc" ? t("OneNote table of contents") : t("OneNote section") },
    { label: t("File identity"), value: <span className="st-mono">{doc.fileGuid}</span>, copy: doc.fileGuid },
    ...(doc.ancestorGuid ? [{ label: t("Notebook identity"), value: <span className="st-mono">{doc.ancestorGuid}</span>, copy: doc.ancestorGuid }] : []),
    { label: t("Write generation"), value: String(doc.generation), title: t("Counts up with every write of the file") },
    ...(doc.kind === "section" ? [{ label: t("Pages"), value: String(doc.pages.length) }] : []),
    ...(doc.encrypted ? [{ label: t("Encrypted"), value: t("Password-protected section: content not readable") }] : [])
  ];
  return <Rows rows={rows} />;
}

function Toc({ doc }: { doc: OneNoteDoc }) {
  if (!doc.sections.length) return <p className="reports-hint">{t("No sections listed.")}</p>;
  return (
    <Sec title={t("Sections of the notebook")} note={String(doc.sections.length)}>
      <ol className="st-attachments">
        {doc.sections.map((s, i) => (
          <li key={i}>
            <span className="st-nearby__row">
              <span className="st-nearby__text">
                <Hl text={s.name} />
              </span>
              <span className="st-mut">
                {s.current ? "" : `${t("only in an earlier version")} · `}
                {s.fileGuid ?? ""}
              </span>
            </span>
          </li>
        ))}
      </ol>
    </Sec>
  );
}

function Pages({ doc, path }: { doc: OneNoteDoc; path: string }) {
  const unreferenced = doc.files.map((f, i) => [f, i] as const).filter(([f]) => f.page === null);
  return (
    <>
      {doc.pages.length ? null : <p className="reports-hint">{t("No pages with content.")}</p>}
      {doc.pages.map((p) => (
        <Page key={p.number} p={p} doc={doc} path={path} />
      ))}
      {unreferenced.length ? (
        <Sec title={t("Embedded files no page references")} note={String(unreferenced.length)}>
          <Files files={unreferenced} doc={doc} path={path} />
        </Sec>
      ) : null}
      {doc.earlierTitles.length ? (
        <Sec title={t("Page titles only in earlier versions")} note={String(doc.earlierTitles.length)}>
          <ul className="st-attachments">
            {doc.earlierTitles.map((x, i) => (
              <li key={i}>
                <Hl text={x} />
              </li>
            ))}
          </ul>
        </Sec>
      ) : null}
    </>
  );
}

function Page({ p, doc, path }: { p: OneNotePage; doc: OneNoteDoc; path: string }) {
  const title = p.title ?? p.titleLines[0] ?? t("(untitled)");
  // Times not stored for the page itself are marked, never shown like stored ones.
  const derived = (source: string | null | undefined) => (source ? ` (${t("from paragraph changes")})` : "");
  const note = [
    `${t("Created")} ${time(p.created)}${derived(p.createdSource)}`,
    `${t("Changed")} ${time(p.modified)}${derived(p.modifiedSource)}`,
    ...(p.linked ? [] : [t("no longer listed in the section")])
  ].join(" · ");
  const files = p.files.map((i) => [doc.files[i], i] as const).filter(([f]) => !!f);
  return (
    <Sec title={`${(p.level ?? 1) > 1 ? "↳ " : ""}${p.number}. ${title}`} note={note}>
      {p.authors.length ? <p className="st-mut">{t("Authors: {names}", { names: p.authors.join(", ") })}</p> : null}
      {p.paragraphs.length ? <Paragraphs items={p.paragraphs} /> : <p className="st-mut">{t("No text on the page.")}</p>}
      {p.links.length ? (
        <p className="st-mut">
          {t("Links")}: {p.links.join(" · ")}
        </p>
      ) : null}
      {files.length ? <Files files={files} doc={doc} path={path} /> : null}
      {p.history.length ? (
        <details>
          <summary>{t("Text only in earlier versions ({n})", { n: String(p.history.length) })}</summary>
          <Paragraphs items={p.history} />
        </details>
      ) : null}
    </Sec>
  );
}

function Paragraphs({ items }: { items: OneNoteParagraph[] }) {
  return (
    <ul className="st-attachments">
      {items.map((x, i) => (
        <li key={i}>
          <span className="st-nearby__row">
            <span className="st-nearby__text" style={{ whiteSpace: "pre-wrap" }}>
              <Hl text={x.text} />
            </span>
            <span className="st-mut">{[x.author, x.modified !== null ? time(x.modified) : null].filter(Boolean).join(" · ")}</span>
          </span>
        </li>
      ))}
    </ul>
  );
}

function Files({ files, doc, path }: { files: ReadonlyArray<readonly [OneNoteFile, number]>; doc: OneNoteDoc; path: string }) {
  const { setFilesDir, setView } = useApp();
  return (
    <ul className="st-attachments">
      {files.map(([f, i]) => {
        const inner = doc.filePaths[i];
        const full = inner ? `[onenote]/${path.replace(/^\/+/, "")}/${inner}` : null;
        const where = f.storage === "external" ? t("stored next to the section") : f.storage === "missing" ? t("content not in the file") : formatBytes(f.size ?? 0);
        return (
          <li key={i}>
            <span className="st-nearby__row">
              <span className="st-nearby__text">
                {f.picture ? `${t("Picture")}: ` : ""}
                <Hl text={f.name ?? f.reference} />
              </span>
              <span className="st-mut">{where}</span>
              {full ? (
                <button
                  type="button"
                  className="st-link"
                  onClick={() => {
                    setFilesDir(full.split("/").slice(0, -1).join("/"));
                    setView("files");
                  }}
                >
                  {t("Show in file system")} →
                </button>
              ) : null}
            </span>
          </li>
        );
      })}
    </ul>
  );
}
