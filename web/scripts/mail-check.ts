// Synthetic check of the mail file reader (emlx frame, MIME parts, encodings) without real files.
// Usage: npm run mail
import { htmlToText, messageBytes, parseMail } from "../src/components/viewers/mail/mail-parse.ts";
const enc = new TextEncoder();
const eq = (a: unknown, b: unknown, m: string) => { if (JSON.stringify(a) !== JSON.stringify(b)) { console.error("FAIL", m, a, b); process.exit(1); } };
const b64 = (s: string) => Buffer.from(s, "utf8").toString("base64");

const msg = [
  "Received: from a by b; Wed, 17 Dec 2025 16:07:57 +0000",
  "From: =?UTF-8?Q?J=C3=BCrg_M=C3=BCller?= <j@example.org>",
  "To: a@example.org,",
  " b@example.org",
  "Subject: =?utf-8?B?" + b64("Grüsse aus ") + "?=",
  " =?utf-8?B?" + b64("Zürich") + "?=",
  "Date: Wed, 17 Dec 2025 16:07:53 +0000",
  "MIME-Version: 1.0",
  'Content-Type: multipart/mixed; boundary="outer"',
  "",
  "preamble",
  "--outer",
  'Content-Type: multipart/alternative; boundary="inner"',
  "",
  "--inner",
  "Content-Type: text/plain; charset=iso-8859-1",
  "Content-Transfer-Encoding: quoted-printable",
  "",
  "Gr=FCsse =",
  "und mehr",
  "--inner",
  "Content-Type: text/html; charset=utf-8",
  "Content-Transfer-Encoding: base64",
  "",
  b64("<html><head><style>p{}</style></head><body><p>Gr&uuml;sse &amp; <b>mehr</b></p><br>Zeile&#32;2</body></html>"),
  "--inner--",
  "--outer",
  "Content-Type: application/pdf",
  "Content-Disposition: attachment; filename*=UTF-8''Vertr%C3%A4ge.pdf",
  "Content-Transfer-Encoding: base64",
  "",
  b64("%PDF-1.4 x"),
  "--outer--",
  ""
].join("\r\n");

for (const [label, bytes] of [
  ["eml", enc.encode(msg)],
  ["emlx", enc.encode(`${enc.encode(msg).length}\n${msg}<?xml version="1.0"?><plist><dict><key>flags</key><integer>1</integer></dict></plist>`)]
] as const) {
  const m = parseMail(bytes)!;
  eq(m.from, "Jürg Müller <j@example.org>", `${label} from`);
  eq(m.to, "a@example.org, b@example.org", `${label} to`);
  eq(m.subject, "Grüsse aus Zürich", `${label} subject`);
  eq(m.date, "Wed, 17 Dec 2025 16:07:53 +0000", `${label} date`);
  eq(m.text, "Grüsse und mehr", `${label} text`);
  eq(m.html.includes("<b>mehr</b>"), true, `${label} html`);
  eq(m.attachments, [{ name: "Verträge.pdf", type: "application/pdf", size: 10 }], `${label} attachments`);
  eq(m.headers.includes("plist"), false, `${label} headers`);
}
eq(new TextDecoder().decode(messageBytes(enc.encode("5\nabcdeXYZ"))), "abcde", "emlx frame");
// HTML only: the text is derived from the source.
const htmlOnly = parseMail(enc.encode("Subject: x\nContent-Type: text/html\n\n<div>Hallo&nbsp;Welt</div><script>alert(1)</script><p>Zwei</p>"))!;
eq(htmlOnly.text, "Hallo Welt\nZwei", "html only");
eq(htmlToText("a<br/>b &lt;c&gt; &#x41;"), "a\nb <c> A", "htmlToText");
eq(htmlToText("a<!-- x --><style>p{}</style >b<SCRIPT>1</script>c<title>t</title>d"), "abcd", "htmlToText: comments and blocks");
eq(htmlToText("a<!-- x --!>b<!-- y -->c"), "abc", "htmlToText: comment ended by --!>");
eq(htmlToText("a <style> b <b>c</b> < d"), "a b c < d", "htmlToText: openings without an end keep the text");
// Openings without an end: in time with the length, not with its square.
for (const [what, piece] of [["comment", "<!--"], ["style", "<style>"], ["tag", "<"]] as const) {
  const started = Date.now();
  htmlToText(piece.repeat(200_000));
  eq(Date.now() - started < 2000, true, `htmlToText: many open ${what}`);
}
// No header lines: not a message.
eq(parseMail(new Uint8Array([0, 1, 2, 3, 10, 10, 5])), null, "binary");
eq(parseMail(enc.encode("just some text\nwithout headers")), null, "plain text");
console.log("mail-check ok");
