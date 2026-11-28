// Small, safe Markdown renderer for model answers: creates elements, never HTML from
// text. Links `record:<recordKey>` become evidence buttons; other links stay text (the answer
// should not load anything or open any page).

import type { ComponentChildren } from "preact";
import { t } from "../i18n";

type Block =
  | { kind: "p"; text: string }
  | { kind: "h"; level: number; text: string }
  | { kind: "ul" | "ol"; items: string[] }
  | { kind: "code"; text: string }
  | { kind: "quote"; text: string }
  | { kind: "hr" };

function blocks(src: string): Block[] {
  const lines = src.replace(/\r\n?/g, "\n").split("\n");
  const out: Block[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i]!;
    if (line.trim().startsWith("```")) {
      const buf: string[] = [];
      i += 1;
      while (i < lines.length && !lines[i]!.trim().startsWith("```")) buf.push(lines[i++]!);
      i += 1;
      out.push({ kind: "code", text: buf.join("\n") });
      continue;
    }
    const h = /^(#{1,6})\s+(.*)$/.exec(line);
    if (h) {
      out.push({ kind: "h", level: h[1]!.length, text: h[2]! });
      i += 1;
      continue;
    }
    if (/^\s*([-*_])\s*\1\s*\1[\s\-*_]*$/.test(line)) {
      out.push({ kind: "hr" });
      i += 1;
      continue;
    }
    if (/^\s*[-*+]\s+/.test(line) || /^\s*\d+[.)]\s+/.test(line)) {
      const ordered = /^\s*\d+[.)]\s+/.test(line);
      const items: string[] = [];
      while (i < lines.length && (ordered ? /^\s*\d+[.)]\s+/ : /^\s*[-*+]\s+/).test(lines[i]!)) {
        let item = lines[i]!.replace(ordered ? /^\s*\d+[.)]\s+/ : /^\s*[-*+]\s+/, "");
        i += 1;
        // Continuation lines (indented, no new bullet)
        while (i < lines.length && /^\s{2,}\S/.test(lines[i]!) && !/^\s*([-*+]|\d+[.)])\s+/.test(lines[i]!)) item += ` ${lines[i++]!.trim()}`;
        items.push(item);
      }
      out.push({ kind: ordered ? "ol" : "ul", items });
      continue;
    }
    if (line.startsWith(">")) {
      const buf: string[] = [];
      while (i < lines.length && lines[i]!.startsWith(">")) buf.push(lines[i++]!.replace(/^>\s?/, ""));
      out.push({ kind: "quote", text: buf.join(" ") });
      continue;
    }
    if (!line.trim()) {
      i += 1;
      continue;
    }
    const buf = [line];
    i += 1;
    while (i < lines.length && lines[i]!.trim() && !/^(#{1,6}\s|```|>|\s*[-*+]\s+|\s*\d+[.)]\s+)/.test(lines[i]!)) buf.push(lines[i++]!);
    out.push({ kind: "p", text: buf.join(" ") });
  }
  return out;
}

export type OnRecord = (recordKey: string) => void;

const INLINE = /(\[([^\]]+)\]\(([^)\s]+)\))|(`[^`]+`)|(\*\*[^*]+\*\*)|(\*[^*\s][^*]*\*)/g;

function inline(text: string, onRecord: OnRecord, cited: Map<string, number>, missing: Set<string>): ComponentChildren[] {
  const out: ComponentChildren[] = [];
  let last = 0;
  for (const m of text.matchAll(INLINE)) {
    const at = m.index ?? 0;
    if (at > last) out.push(text.slice(last, at));
    if (m[1]) {
      const label = m[2]!;
      const href = m[3]!;
      const rec = /^record:([0-9a-f]{32}(?:\.\d{1,10})?)$/.exec(href);
      if (rec) {
        const key = rec[1]!;
        if (!cited.has(key)) cited.set(key, cited.size + 1);
        out.push(
          <button type="button" className={missing.has(key) ? "agent-cite agent-cite--missing" : "agent-cite"} title={missing.has(key) ? t("Not in the case: record:{key}", { key }) : `record:${key}`} onClick={() => onRecord(key)}>
            {label}
            <sup>{cited.get(key)}</sup>
          </button>
        );
      } else {
        out.push(`${label} (${href})`);
      }
    } else if (m[4]) {
      out.push(<code>{m[4].slice(1, -1)}</code>);
    } else if (m[5]) {
      out.push(<strong>{inline(m[5].slice(2, -2), onRecord, cited, missing)}</strong>);
    } else if (m[6]) {
      out.push(<em>{m[6].slice(1, -1)}</em>);
    }
    last = at + m[0].length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

/** `missing`: cited keys that do not exist in the case (made up by the model). */
export function Markdown({ text, onRecord, missing = new Set() }: { text: string; onRecord: OnRecord; missing?: Set<string> }) {
  const cited = new Map<string, number>();
  return (
    <div className="agent-md">
      {blocks(text).map((b, i) => {
        switch (b.kind) {
          case "h": {
            const H = `h${Math.min(6, b.level + 2)}` as "h3";
            return <H key={i}>{inline(b.text, onRecord, cited, missing)}</H>;
          }
          case "ul":
            return (
              <ul key={i}>
                {b.items.map((it, j) => (
                  <li key={j}>{inline(it, onRecord, cited, missing)}</li>
                ))}
              </ul>
            );
          case "ol":
            return (
              <ol key={i}>
                {b.items.map((it, j) => (
                  <li key={j}>{inline(it, onRecord, cited, missing)}</li>
                ))}
              </ol>
            );
          case "code":
            return (
              <pre key={i} className="agent-md__code">
                <code>{b.text}</code>
              </pre>
            );
          case "quote":
            return <blockquote key={i}>{inline(b.text, onRecord, cited, missing)}</blockquote>;
          case "hr":
            return <hr key={i} />;
          default:
            return <p key={i}>{inline(b.text, onRecord, cited, missing)}</p>;
        }
      })}
    </div>
  );
}
