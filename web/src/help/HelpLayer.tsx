// Help layer, mounted once per page: delayed tooltips that explain controls (replacing the native
// `title` tooltip while shown), and the help panel (F1 or the "?" buttons). Components do not need to
// know about it: a control is found by its label (`aria-label`, `title`, its text, or `data-help`
// with an explicit i18n key) and explained if `public/help/<code>.json` has a `tip:` entry for it.

import { useEffect, useRef, useState } from "react";
import type { ComponentChildren } from "preact";
import { machineTranslated, t } from "../i18n";
import { TOPICS, article, closeHelp, helpContext, openHelp, setTipsEnabled, tipFor, tipsEnabled, useHelp, usePanel } from ".";

const TARGET =
  "button, a[href], select, input, textarea, label, summary, th, [role=button], [role=tab], [role=menuitem], [role=menuitemradio], [role=switch], [role=checkbox], [role=option], [title], [data-help], .wb-field__label, legend";
const DELAY = 550;
const MAX_LABEL = 120;

type Tip = { x: number; y: number; below: boolean; title?: string; body?: string };

/** Candidate labels of a control, most specific first. */
function labels(el: Element, title: string | null): string[] {
  const out: string[] = [];
  const push = (s: string | null | undefined) => {
    const v = s?.replace(/\s+/g, " ").trim();
    if (v && v.length <= MAX_LABEL && !out.includes(v)) out.push(v);
  };
  push((el as HTMLElement).dataset?.help);
  push(el.getAttribute("aria-label"));
  push(title);
  if (el instanceof HTMLInputElement || el instanceof HTMLSelectElement || el instanceof HTMLTextAreaElement) {
    const id = el.id;
    if (id) push(document.querySelector(`label[for="${CSS.escape(id)}"]`)?.textContent);
    push(el.closest("label")?.textContent);
    push(el.getAttribute("placeholder"));
  } else push(el.textContent);
  // A label wrapping a control: also its first text node (e.g. "Language" before a <select>).
  const span = el.querySelector(":scope > span");
  if (span) push(span.textContent);
  // Finally the group the control belongs to: a field with a visible label, a labelled group or
  // radio group (segmented buttons). Their tip explains the whole setting.
  const labelled = el.closest("[aria-labelledby]");
  for (const id of labelled?.getAttribute("aria-labelledby")?.split(/\s+/) ?? []) push(document.getElementById(id)?.textContent);
  push(el.closest("[role=group], [role=radiogroup], fieldset")?.getAttribute("aria-label"));
  push(el.closest(".wb-field")?.querySelector(".wb-field__label")?.textContent);
  push(el.closest("fieldset")?.querySelector("legend")?.textContent);
  return out;
}

function Tooltip() {
  const [tip, setTip] = useState<Tip | null>(null);
  const timer = useRef(0);
  const current = useRef<{ el: Element; title: string | null } | null>(null);

  useEffect(() => {
    const restore = () => {
      const c = current.current;
      if (c?.title != null && !c.el.hasAttribute("title")) c.el.setAttribute("title", c.title);
      current.current = null;
    };
    const hide = () => {
      window.clearTimeout(timer.current);
      restore();
      setTip(null);
    };
    const over = (e: PointerEvent) => {
      if (!tipsEnabled() || e.pointerType === "touch") return;
      const raw = e.target as Element | null;
      if (!raw?.closest || raw.closest(".help-tip, .help-panel")) return;
      const el = raw.closest(TARGET);
      if (!el || el === current.current?.el) return;
      hide();
      const title = el.getAttribute("title");
      const cands = labels(el, title);
      let body: string | undefined;
      for (const c of cands) if ((body = tipFor(c))) break;
      if (!body && !title) return;
      // Suppress the native tooltip while ours is pending or shown.
      if (title != null) el.removeAttribute("title");
      current.current = { el, title };
      timer.current = window.setTimeout(() => {
        if (current.current?.el !== el || !el.isConnected) return;
        const r = el.getBoundingClientRect();
        const below = r.bottom + 120 < window.innerHeight;
        // The title is repeated only if it adds something to the visible label.
        const visible = el.textContent?.replace(/\s+/g, " ").trim();
        setTip({ x: r.left + r.width / 2, y: below ? r.bottom + 6 : r.top - 6, below, title: title && title !== visible ? title : undefined, body });
      }, DELAY);
    };
    const out = (e: PointerEvent) => {
      const c = current.current;
      if (c && !(e.relatedTarget instanceof Node && c.el.contains(e.relatedTarget))) hide();
    };
    document.addEventListener("pointerover", over, true);
    document.addEventListener("pointerout", out, true);
    window.addEventListener("pointerdown", hide, true);
    window.addEventListener("keydown", hide, true);
    window.addEventListener("scroll", hide, true);
    window.addEventListener("blur", hide);
    return () => {
      hide();
      document.removeEventListener("pointerover", over, true);
      document.removeEventListener("pointerout", out, true);
      window.removeEventListener("pointerdown", hide, true);
      window.removeEventListener("keydown", hide, true);
      window.removeEventListener("scroll", hide, true);
      window.removeEventListener("blur", hide);
    };
  }, []);

  const box = useRef<HTMLDivElement>(null);
  const [shift, setShift] = useState(0);
  useEffect(() => {
    const b = box.current?.getBoundingClientRect();
    if (!b) return setShift(0);
    const margin = 8;
    setShift(b.left < margin ? margin - b.left : b.right > window.innerWidth - margin ? window.innerWidth - margin - b.right : 0);
  }, [tip]);

  if (!tip) return null;
  return (
    <div
      ref={box}
      className="help-tip"
      role="tooltip"
      style={{ left: tip.x + shift, top: tip.y, transform: `translate(-50%, ${tip.below ? "0" : "-100%"})` }}
    >
      {tip.title ? <div className="help-tip__title">{tip.title}</div> : null}
      {tip.body ? <div className="help-tip__body">{tip.body}</div> : null}
    </div>
  );
}

/** Inline Markdown: **bold**, `code`, [text](help:topic). Builds elements, never HTML. */
function inline(s: string, go: (topic: string) => void): ComponentChildren[] {
  const out: ComponentChildren[] = [];
  const re = /\*\*(.+?)\*\*|`([^`]+)`|\[([^\]]+)\]\(help:([\w.]+)\)/g;
  let last = 0;
  for (const m of s.matchAll(re)) {
    if (m.index! > last) out.push(s.slice(last, m.index));
    if (m[1]) out.push(<strong>{m[1]}</strong>);
    else if (m[2]) out.push(<code dir="ltr">{m[2]}</code>);
    else {
      const topic = m[4]!;
      out.push(
        <a href={`#help-${topic}`} onClick={(e) => (e.preventDefault(), go(topic))}>
          {m[3]}
        </a>
      );
    }
    last = m.index! + m[0].length;
  }
  if (last < s.length) out.push(s.slice(last));
  return out;
}

/** Block Markdown of the articles: headings, paragraphs, lists, tables of shortcuts. */
function Article({ md, go }: { md: string; go: (topic: string) => void }) {
  const out: ComponentChildren[] = [];
  const lines = md.replace(/\r\n?/g, "\n").split("\n");
  let i = 0;
  while (i < lines.length) {
    const line = lines[i]!;
    const h = /^(#{2,4})\s+(.*)$/.exec(line);
    if (h) {
      out.push(h[1]!.length === 2 ? <h3>{inline(h[2]!, go)}</h3> : <h4>{inline(h[2]!, go)}</h4>);
      i++;
    } else if (/^\s*([-*]|\d+\.)\s+/.test(line)) {
      const ordered = /^\s*\d+\./.test(line);
      const items: string[] = [];
      while (i < lines.length && /^\s*([-*]|\d+\.)\s+/.test(lines[i]!)) items.push(lines[i++]!.replace(/^\s*([-*]|\d+\.)\s+/, ""));
      const lis = items.map((it) => <li>{inline(it, go)}</li>);
      out.push(ordered ? <ol>{lis}</ol> : <ul>{lis}</ul>);
    } else if (line.startsWith("|")) {
      const rows: string[][] = [];
      while (i < lines.length && lines[i]!.startsWith("|")) {
        const cells = lines[i++]!.split("|").slice(1, -1).map((c) => c.trim());
        if (!cells.every((c) => /^:?-+:?$/.test(c))) rows.push(cells);
      }
      out.push(
        <table>
          <tbody>
            {rows.map((r) => (
              <tr>{r.map((c) => <td>{inline(c, go)}</td>)}</tr>
            ))}
          </tbody>
        </table>
      );
    } else if (line.trim()) {
      const para: string[] = [];
      while (i < lines.length && lines[i]!.trim() && !/^(#{2,4}\s|\s*([-*]|\d+\.)\s|\|)/.test(lines[i]!)) para.push(lines[i++]!);
      out.push(<p>{inline(para.join(" "), go)}</p>);
    } else i++;
  }
  return <>{out}</>;
}

function Panel({ topic }: { topic: string }) {
  useHelp();
  const [tips, setTips] = useState(tipsEnabled());
  const [toc, setToc] = useState(false);
  const scroller = useRef<HTMLDivElement>(null);
  const heading = useRef<HTMLSpanElement>(null);
  const panel = useRef<HTMLElement>(null);
  const a = article(topic) ?? article("overview");
  // Opened (F1 or "?"): the keyboard and screen readers go to the panel; closed: back to
  // where they were.
  useEffect(() => {
    const back = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    heading.current?.focus({ preventScroll: true });
    return () => {
      const now = document.activeElement;
      if (back?.isConnected && (!now || now === document.body || panel.current?.contains(now))) back.focus({ preventScroll: true });
    };
  }, []);
  const go = (id: string) => {
    setToc(false);
    openHelp(id);
  };
  useEffect(() => {
    scroller.current?.scrollTo(0, 0);
  }, [topic]);
  return (
    <aside ref={panel} className="help-panel" aria-label={t("Help")}>
      <header className="help-panel__head">
        <button type="button" className="help-panel__toc-btn" aria-expanded={toc} onClick={() => setToc(!toc)}>
          {t("Contents")}
        </button>
        <span ref={heading} className="help-panel__title" role="heading" aria-level={2} tabIndex={-1}>
          {a?.title ?? t("Help")}
        </span>
        <button type="button" className="help-panel__close" aria-label={t("Close help")} onClick={closeHelp}>
          <span aria-hidden="true">×</span>
        </button>
      </header>
      <div ref={scroller} className="help-panel__body">
        {toc ? (
          <ul className="help-panel__toc">
            {TOPICS.map((tp) => {
              const title = article(tp.id)?.title;
              return title ? (
                <li className={tp.parent ? "help-panel__toc-sub" : undefined}>
                  <a href={`#help-${tp.id}`} aria-current={tp.id === topic ? "page" : undefined} onClick={(e) => (e.preventDefault(), go(tp.id))}>
                    {title}
                  </a>
                </li>
              ) : null;
            })}
          </ul>
        ) : a ? (
          <div className="help-panel__article">
            <Article md={a.body} go={go} />
          </div>
        ) : (
          <p className="help-panel__empty">{t("Loading help …")}</p>
        )}
      </div>
      <footer className="help-panel__foot">
        <label>
          <input
            type="checkbox"
            checked={tips}
            onChange={(e) => {
              setTipsEnabled(e.currentTarget.checked);
              setTips(e.currentTarget.checked);
            }}
          />
          {t("Explain controls on hover")}
        </label>
        {machineTranslated() ? <span className="help-panel__mt">{t("Machine-translated")}</span> : null}
      </footer>
    </aside>
  );
}

export function HelpLayer() {
  useHelp();
  const topic = usePanel();
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key === "F1") {
        e.preventDefault();
        if (topic) closeHelp();
        else openHelp(helpContext());
      } else if (e.key === "Escape" && topic && !(e.target as Element | null)?.closest?.("input, textarea, select, [role=dialog]")) closeHelp();
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [topic]);
  return (
    <>
      <Tooltip />
      {topic ? <Panel topic={topic} /> : null}
    </>
  );
}

/** The small "?" that opens the help for what is in front. */
export function HelpButton({ className }: { className?: string }) {
  const topic = usePanel();
  return (
    <button
      type="button"
      className={className ?? "help-button"}
      aria-label={t("Help (F1)")}
      title={t("Help (F1)")}
      aria-pressed={!!topic}
      onClick={() => (topic ? closeHelp() : openHelp())}
    >
      ?
    </button>
  );
}
