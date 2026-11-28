// What the full-text search can find (decision R4, ADR 0067 addendum). The full text (FTS5,
// unicode61) indexes letters and digits only: a search of emoji or punctuation alone ("👍", "-",
// "@") has no word to look for. The server then adds no search clause at all
// (`query::fts_query` gives None), so such a search would show the unfiltered list as if it were
// the result. The viewer says so instead and does not count it as an active filter.

/** Words of a search as `query::fts_query` splits them: whitespace and control characters
 *  separate. */
export function searchWords(q: string): string[] {
  return q.split(/[\s\p{Cc}]+/u).filter(Boolean);
}

/** Whether a word has something the full text indexes: a letter or a digit (Rust
 *  `char::is_alphanumeric`: Alphabetic or Numeric). */
export function indexableWord(word: string): boolean {
  return /[\p{Alphabetic}\p{N}]/u.test(word);
}

/** Whether the search has at least one word the full text can find. An empty search is not
 *  "unsearchable" (there is no search). */
export function searchable(q: string): boolean {
  return searchWords(q).some(indexableWord);
}
