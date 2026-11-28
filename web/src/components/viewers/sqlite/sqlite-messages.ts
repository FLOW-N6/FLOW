// Messages of the SQLite reader in the language of the interface. The reader itself has no
// dependencies (it also runs in scripts) and throws English texts with `{name}` placeholders.
import { t } from "../../../i18n";
import { SqliteFormatError } from "./sqlite-reader";

/** Why an object cannot be shown as rows (`SqliteObject.unreadableReason`, `SQLITE_UNREADABLE_HINT`). */
export function sqliteReasonText(reason: string): string {
  switch (reason) {
    case "Views are stored queries and contain no rows of their own.":
      return t("Views are stored queries and contain no rows of their own.");
    case "Indexes are not displayed as rows.":
      return t("Indexes are not displayed as rows.");
    case "Triggers contain no rows.":
      return t("Triggers contain no rows.");
    case "cannot be displayed (WITHOUT ROWID / virtual table)":
      return t("cannot be displayed (WITHOUT ROWID / virtual table)");
    default:
      return reason;
  }
}

/** Display text of a reader error; unknown texts stay as they are. */
export function sqliteErrorText(e: SqliteFormatError): string {
  const p = { ...e.params };
  if (typeof p.reason === "string") p.reason = sqliteReasonText(p.reason);
  switch (e.template) {
    case "Damaged page: varint extends past the boundary.":
      return t("Damaged page: varint extends past the boundary.");
    case "Damaged page: varint not readable.":
      return t("Damaged page: varint not readable.");
    case "Damaged database: page pointer {page} lies outside the file ({pages} pages).":
      return t("Damaged database: page pointer {page} lies outside the file ({pages} pages).", p);
    case "Damaged database: page pointer {page} lies outside the file.":
      return t("Damaged database: page pointer {page} lies outside the file.", p);
    case "Read limit reached: too many pages in one step.":
      return t("Read limit reached: too many pages in one step.");
    case "File truncated: page {page} lies wholly or partly beyond the end of the file.":
      return t("File truncated: page {page} lies wholly or partly beyond the end of the file.", p);
    case "Damaged page {page}: cell count {cells} does not fit in the page.":
      return t("Damaged page {page}: cell count {cells} does not fit in the page.", p);
    case "Damaged page {page}: cell pointer {cell} points outside the page.":
      return t("Damaged page {page}: cell pointer {cell} points outside the page.", p);
    case "The file is empty.":
      return t("The file is empty.");
    case "Not an SQLite database (header „SQLite format 3“ missing).":
      return t("Not an SQLite database (header „SQLite format 3“ missing).");
    case "File truncated: the 100-byte header is incomplete.":
      return t("File truncated: the 100-byte header is incomplete.");
    case "Damaged header: invalid page size {size}.":
      return t("Damaged header: invalid page size {size}.", p);
    case "Damaged header: {n} reserved bytes per page is too many.":
      return t("Damaged header: {n} reserved bytes per page is too many.", p);
    case "Damaged header: unknown text encoding {code}.":
      return t("Damaged header: unknown text encoding {code}.", p);
    case "Table „{name}“ is not in the catalog.":
      return t("Table „{name}“ is not in the catalog.", p);
    case "„{name}“: {reason}":
      return t("„{name}“: {reason}", p);
    case "Invalid continuation cursor.":
      return t("Invalid continuation cursor.");
    case "Damaged table tree: cycle via page {page}.":
      return t("Damaged table tree: cycle via page {page}.", p);
    case "Page {page} is an index page, a table page was expected (WITHOUT ROWID table or damaged pointer).":
      return t("Page {page} is an index page, a table page was expected (WITHOUT ROWID table or damaged pointer).", p);
    case "Damaged table tree: page {page} has the unknown type 0x{type}.":
      return t("Damaged table tree: page {page} has the unknown type 0x{type}.", p);
    case "Damaged page {page}: cell {cell} extends past the page.":
      return t("Damaged page {page}: cell {cell} extends past the page.", p);
    case "Table tree deeper than {n} levels — probably damaged.":
      return t("Table tree deeper than {n} levels — probably damaged.", p);
    case "Read limit reached: too many leaf pages without rows.":
      return t("Read limit reached: too many leaf pages without rows.");
    case "Damaged record: impossible payload size {size}.":
      return t("Damaged record: impossible payload size {size}.", p);
    case "Damaged page {page}: record extends past the page.":
      return t("Damaged page {page}: record extends past the page.", p);
    case "Damaged record: overflow chain ends prematurely.":
      return t("Damaged record: overflow chain ends prematurely.");
    case "Damaged record: cycle in the overflow chain (page {page}).":
      return t("Damaged record: cycle in the overflow chain (page {page}).", p);
    case "Damaged record: header length does not match the payload.":
      return t("Damaged record: header length does not match the payload.");
    case "Damaged record: header exceeds the per-row read limit.":
      return t("Damaged record: header exceeds the per-row read limit.");
    case "Damaged record: invalid serial type.":
      return t("Damaged record: invalid serial type.");
    case "Damaged record: more than {n} values.":
      return t("Damaged record: more than {n} values.", p);
    case "Damaged record: reserved serial type {type}.":
      return t("Damaged record: reserved serial type {type}.", p);
    case "Damaged record: values extend past the payload.":
      return t("Damaged record: values extend past the payload.");
    default:
      return e.message;
  }
}
