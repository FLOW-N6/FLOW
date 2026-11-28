// Warm-up of the relations (G11): hovering or focusing the Relations entry (rail, command
// palette) asks the server to build the facts of the current selection in the background, so the
// view opens without the multi-second first build. Once per selection and half minute.
import { api, type Query } from "../adapter";

let last = { key: "", at: 0 };

export function warmRelations(q: Query) {
  if (!api.warmRelations) return;
  const key = JSON.stringify(q);
  const now = Date.now();
  if (key === last.key && now - last.at < 30_000) return;
  last = { key, at: now };
  void api.warmRelations(q).catch(() => undefined);
}
