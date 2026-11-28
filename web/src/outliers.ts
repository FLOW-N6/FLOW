// Far outliers of a histogram (one date of 1970 before years of data): shared by the viewer hooks,
// the timeline and the sql.js adapter; the server has the same rule (`histogram_outliers` in
// crates/flown6-view/src/api/artifacts.rs).
import type { Histogram } from "./adapter/types";

export type TrimmedHistogram = Histogram & { before?: number; after?: number };

/**
 * Far outliers at the edges of a histogram: a few records (at most 1 %) separated from the rest by an
 * empty stretch of at least a quarter of the time span, e.g. one date of 1970 before years of data.
 * Returns the range that holds the rest (half-open, ms) and how many records lie outside.
 */
export function histogramOutliers(h: Histogram): { from: number; to: number; before: number; after: number } | null {
  const n = h.counts.length;
  if (h.min === null || h.max === null || n < 8) return null;
  const total = h.counts.reduce((a, b) => a + b, 0);
  const gap = Math.ceil(n / 4);
  const few = total / 100;
  // Index of the first bar after an edge cluster and a long empty stretch; -1 if there is none.
  const cut = (counts: number[]) => {
    let sum = 0;
    let empty = 0;
    for (let i = 0; i < counts.length; i += 1) {
      if (counts[i] === 0) {
        empty += 1;
        continue;
      }
      if (sum > 0 && empty >= gap) return { at: i, sum };
      sum += counts[i];
      empty = 0;
      if (sum > few) return null;
    }
    return null;
  };
  const left = cut(h.counts);
  const right = cut([...h.counts].reverse());
  if (!left && !right) return null;
  const a = left ? left.at : 0;
  const b = right ? n - 1 - right.at : n - 1;
  if (a > b) return null;
  const span = Math.max(h.max - h.min, 1) + 1;
  return {
    from: left ? Math.floor(h.min + (a * span) / n) : h.min,
    to: right ? Math.ceil(h.min + ((b + 1) * span) / n) : h.max + 1,
    before: left?.sum ?? 0,
    after: right?.sum ?? 0
  };
}

/** `h` without far outliers: computed again for the range of the rest, at most three rounds
 *  (`load(from, to)`); `before`/`after` count the records left out. */
export function trimHistogram(h: Histogram, load: (from: number, to: number) => Histogram): TrimmedHistogram {
  let before = 0;
  let after = 0;
  for (let round = 0; round < 3; round += 1) {
    const cut = histogramOutliers(h);
    if (!cut) break;
    before += cut.before;
    after += cut.after;
    h = load(cut.from, cut.to);
  }
  return { ...h, before, after };
}
