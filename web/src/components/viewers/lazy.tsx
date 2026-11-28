// Heavy previews as separate chunks, loaded the first time such a file is opened (docx-preview with
// JSZip, the iWork reader, the SQLite reader): they are not part of every page load.
import { lazy, Suspense, type ComponentProps } from "react";
import { t } from "../../i18n";
import { ViewerLoading } from "./ViewerStatus";

const Docx = lazy(() => import("./office/DocxPreview").then((m) => ({ default: m.DocxPreview })));
const Sqlite = lazy(() => import("./sqlite/sqlite-pane").then((m) => ({ default: m.SqlitePane })));
const Iwork = lazy(() => import("./iwork/IworkPane").then((m) => ({ default: m.IworkPane })));

type DocxProps = ComponentProps<typeof import("./office/DocxPreview").DocxPreview>;
type SqliteProps = ComponentProps<typeof import("./sqlite/sqlite-pane").SqlitePane>;
type IworkProps = ComponentProps<typeof import("./iwork/IworkPane").IworkPane>;

export function DocxPreview(props: DocxProps) {
  return (
    <Suspense fallback={<ViewerLoading label={t("Loading …")} />}>
      <Docx {...props} />
    </Suspense>
  );
}

export function IworkPane(props: IworkProps) {
  return (
    <Suspense fallback={<ViewerLoading label={t("Loading …")} />}>
      <Iwork {...props} />
    </Suspense>
  );
}

export function SqlitePane(props: SqliteProps) {
  return (
    <Suspense fallback={<ViewerLoading label={t("Loading …")} />}>
      <Sqlite {...props} />
    </Suspense>
  );
}
