/**
 * Download of an address the server streams (CSV of a whole case: never held in memory). A link with
 * `download` instead of a navigation: when the server answers with an error, the page stays and the
 * browser reports the failed download; a navigation would replace the app with the error text. The
 * file name comes from the answer.
 */
export function streamDownload(url: string) {
  const a = document.createElement("a");
  a.href = url;
  a.download = "";
  a.click();
}
