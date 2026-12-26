# 0055 – Web server logs and webshell indicators

Date: 2026-11-13 · Status: accepted · extends: 0051 (text logs), 0054

## Context

In a typical web server compromise (e.g. XAMPP on Windows Server with a vulnerable web app), the
attacker comes in via command injection and file upload, drops webshells and creates accounts. FLOW
had no description for web server logs (Apache/Nginx, IIS) and did not recognise webshells – the
central trace existed only as file content. FLOW could not read Apache times
(`10/Oct/2000:13:55:36 -0700`).

## Decision

- Time format **`clf`** (Common Log Format, with offset; without offset UTC).
- `windows/org.apache.httpd/access_log` (`**/logs/*access*`, e.g. XAMPP/WAMP) and
  `linux/org.apache.httpd/access_log` (`var/log/{apache2,httpd,nginx}/*access*`): Common/Combined Log
  Format – client, user, time, method, URL with query, protocol, status, size, referer,
  user agent. Lines without a valid request (`"-" 408`) are kept with their status.
- `windows/Microsoft.Windows.IIS/access_log` (`**/LogFiles/W3SVC*/*.log`): W3C format with the
  standard fields of IIS 7–10 (referer optional).
- `{windows,linux}/WebServer/webshell_indicators`: lines in PHP/ASP/ASPX/JSP/CFM files that
  execute commands or code directly from request parameters (`system($_GET…`, `eval(base64_decode(…`,
  `Process.Start(… Request…`, `Runtime.exec(request.getParameter…`, `eval(Request…`). Category
  "Hidden data".

## Consequences

- Attacks on web servers are in the timeline from the server's point of view; webshells appear with file and
  line, wherever they are.
- Intentionally vulnerable training apps and some admin tools produce hits – check the context.
- Not covered: Apache `error.log` (different time notation without zone), IIS logs with a custom
  field selection (`#Fields:` is not evaluated), POST contents (never logged), obfuscated webshells
  without the patterns named.

## Checked

- Unit test `clf` (round trip, offset). Synthetic logs (Apache, IIS with two field layouts) and
  scripts (PHP, ASPX) pass `flowN6 validate` with ground truth.
- Real image (Windows Server, XAMPP): requests from `access.log` plus remnants from MFT slack;
  client addresses and module calls are visible; among thousands of PHP files only the actual
  webshells are hit. Accounts appear via ADR 0053 (SAM).

## Addendum 2026-12-26: samples that virus scanners delete are stored encoded

Windows Defender deletes two of the synthetic web shell samples (`up.php`, `uploads/shell.php`) as
soon as they are checked out, so `flowN6 validate` failed on such a machine. They are now stored as
`<device path>.flown6-fixture.json` (`flown6_catalog::fixture`), like a malware sample in a
password-protected ZIP: a note says what the file is, the key is next to the data, and SHA-256 and
size of the content are checked. The two plain files are removed on purpose.

- Decoded **in memory only**, and only in fixture folders of a catalog: `flowN6 validate`
  (fixture run, PII scan, static check), `flowN6 sample` and tests. A run over evidence never
  decodes such a file; a folder of evidence cannot use the format to change what FLOW reads.
- `fixtures:` and the ground truth keep naming the device path. The same fixture in plain and in
  encoded form is an error; so is an encoded database, which SQLite could only read from disk.
- `catalog.zip` holds no fixtures at all (ADR 0093), encoded or not.
- The temporary case file of a fixture run holds the matched lines, as `truth.jsonl` in the
  repository does; the script file itself is never written.
- `tools/case-validate.sh` uses `flowN6 run`, which does not decode. It skips a description whose
  fixtures are all encoded, with a message; `flowN6 validate` checks its CASE export.
- `tools/encode_fixture.py` creates the files from git or stdin and shows them (`--show`).
