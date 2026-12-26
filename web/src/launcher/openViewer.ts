import { t } from "../i18n";
import { LauncherError, type Launcher } from "./api";

/** Opens a case in FLOW Explore. If the case index no longer matches (other program version,
 *  changed exhibit; 409), a rebuild replaces it and takes hours for large cases, so only on
 *  confirmation. `null`: declined. */
export async function openViewerConfirmed(l: Launcher, path: string, image: string | null | undefined, name: string) {
  try {
    return await l.openViewer(path, image);
  } catch (e) {
    if (!(e instanceof LauncherError && e.status === 409)) throw e;
    if (!window.confirm(t("{reason} Rebuild the case index of {name}? The case opens right away with the previous index, the new one is built in the background (large cases: hours) and FLOW Explore shows the progress. If a different program version caused this, open the case with the matching version instead.", { reason: e.message, name }))) return null;
    return await l.openViewer(path, image, true);
  }
}
