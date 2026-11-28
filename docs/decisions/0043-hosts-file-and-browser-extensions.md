# 0043 – hosts file and browser extensions

Date: 2026-11-12 · Status: accepted · extends: 0039 (Windows traces)

## Context

Two gaps on Windows systems, both of which could be closed via the catalog without engine code:

- The **hosts file**: browser history can show that a user visited a site, but a mapping of that
  site's name to an internal IP in the hosts file is the **direct proof** that it was hosted locally
  or redirected. FLOW did not read the hosts file.
- For browser policy violation cases the list of **installed browser extensions** was missing – a
  standard artifact such cases often hinge on (forced, developer-unpacked or enterprise-policy
  installed extensions). FLOW read history, cookies, bookmarks, downloads and searches, but not the
  extensions.

## Decision

Two new descriptions, both with existing source kinds (no new reader):

### `windows/Microsoft.Windows.Network/hosts_file` (`kind: text`)

One row per entry of the hosts file (`**/drivers/etc/hosts`), comment lines (`#`) skipped. Columns
`ip` and `hosts` (all names on the line). The hosts file takes precedence over DNS; entries there are
a common sign of redirections (malware, blocked sites made reachable, a local alias for a self-hosted
service). Category `network`.

### `windows/com.google.Chrome/extensions` (`kind: json`)

One row per installed extension from `Secure Preferences` (`extensions.settings.*`, object wildcard
with `$key` as extension ID). Columns `name`, `version`, `state` (enabled/disabled/…), `location` and
`from_webstore`, `update_url`, `install_path`. `location` shows the origin: internal (1),
developer-unpacked (4), externally forced (6/7) or installed **by enterprise policy** (7/9) – exactly
what policy cases come down to. Category `apps`.

### Fixtures

Synthetic: a hosts file with a redirected update source and a `Secure Preferences` with one
developer-unpacked extension and one forced by policy (user quorvin, `example.invalid`, documentation
addresses).

## Consequences

- Windows images show hosts redirections and installed Chrome extensions as artifacts of their own.
- Compatible with the canonical data layer: categories `network` and `apps`.
- Edge and Brave use the same `Secure Preferences` schema; the extensions description can be cloned
  there unchanged if needed (not implemented yet). A hosts description for Linux/macOS (`etc/hosts`)
  would use the same template.

## Checked

- Both descriptions pass `flowN6 validate` (schema, fixture, ground truth, determinism, PII, CASE).
  Whole catalog: 464 descriptions green.
- Against a real Windows image: hosts file entries with their redirections, Chrome extensions with
  origin and Web Store flag. Compared by hand with the raw files (`Secure Preferences`, hosts).
- Not covered (deliberately): Edge/Brave/Opera extensions (same template, not cloned), Firefox
  extensions (`extensions.json`, different schema), the HMAC protection of `Secure Preferences` (a
  tampering check would be an extension of its own), the hosts file on Linux/macOS.
