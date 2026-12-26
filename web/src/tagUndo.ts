// What undoing a tag change reverts: only the assignments the change altered. Records that
// already had the tag (perhaps set by someone else) keep it.
import type { TagChanged } from "./adapter";

export type TagUndo = {
  targets: string[];
  tagId: number;
  on: boolean;
  duplicates?: boolean;
  /** Already undone (or being undone). */
  undone?: boolean;
};

/** The undo of a tag change on `targets`, null when it changed nothing. `changed` is missing when the
 *  server does not name it (an older one): then everything asked for counts as changed. */
export function tagUndo(targets: string[], tagId: number, on: boolean, duplicates: boolean | undefined, changed: TagChanged | undefined | null): TagUndo | null {
  if (!changed || changed.all) return { targets, tagId, on, duplicates };
  // The answer names the duplicates too: they must not be expanded to the whole group again.
  return changed.changed?.length ? { targets: changed.changed, tagId, on, duplicates: false } : null;
}
