// Position of the selected record in a list that changes under it: a record tagged while a tag
// filter is on leaves the list, and the next one moves up into its place.

export type ListPosition = {
  /** Position of the record, -1 if unknown or no longer in the list. */
  index: number;
  /** Position to step to backwards and forwards, -1 for none. */
  prev: number;
  next: number;
  /** The record left the list: the position of the record that took its place (null: still there). */
  gap: number | null;
};

/**
 * `found`: position among the loaded rows (-1: not loaded or gone); `remembered`: where the record
 * stood in this same list (-1: unknown); `occupied`: is another record loaded at a position?
 */
export function listPosition(found: number, remembered: number, count: number, occupied: (index: number) => boolean): ListPosition {
  const at = found >= 0 ? found : remembered;
  if (at < 0) return { index: -1, prev: -1, next: -1, gap: null };
  if (found < 0 && (at >= count || occupied(at))) {
    const gap = Math.min(at, count);
    return { index: -1, prev: gap - 1, next: gap < count ? gap : -1, gap };
  }
  return { index: at, prev: at - 1, next: at + 1 < count ? at + 1 : -1, gap: null };
}
