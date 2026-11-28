import type { ComponentChildren } from "preact";
import { useId } from "react";
import { t } from "../i18n";
import { useState } from "react";
import { FfmpegDialog, FfmpegPrompt } from "./Ffmpeg";
import { LOGO, SettingsMenu, useA1Skin } from "./Frame";
import { HelpButton } from "../help/HelpLayer";

// Shared building blocks of the tools (create disk image, new case, find new artifacts):
// numbered steps as cards on the left, the column „What happens“ with the start button on the right.
// The right column is the area's `reports-builder__footer`; `.tl` places it next to the steps.

/** A step as a card: number (or check mark when done), title, optional extra and buttons in the header. */
export function Step({ n, done, title, meta, tools, children }: { n?: number; done?: boolean; title: string; meta?: string; tools?: ComponentChildren; children: ComponentChildren }) {
  // The visible title also names the card's controls for screen readers.
  const id = useId();
  return (
    <section className="tl-step" role="group" aria-labelledby={id}>
      <header className="tl-step__head">
        {n !== undefined || done ? (
          <span className={done ? "tl-step__num tl-step__num--done" : "tl-step__num"} aria-hidden="true">
            {done ? "✓" : n}
          </span>
        ) : null}
        <h4 id={id}>{title}</h4>
        {meta ? <span className="tl-step__meta">{meta}</span> : null}
        {tools ? <span className="tl-step__tools">{tools}</span> : null}
      </header>
      <div className="tl-step__body">{children}</div>
    </section>
  );
}

export type SideRow = { label: string; value: ComponentChildren; mono?: boolean };

/** Content of the right column above status and start button: heading, value pairs, notes. */
export function Side({ title, rows, children }: { title: string; rows?: SideRow[]; children?: ComponentChildren }) {
  return (
    <div className="tl-side">
      <span className="tl-side__title">{title}</span>
      {rows?.length ? (
        <dl className="tl-side__rows">
          {rows.map((r) => (
            <div key={r.label}>
              <dt>{r.label}</dt>
              <dd className={r.mono ? "tl-mono" : undefined}>{r.value}</dd>
            </div>
          ))}
        </dl>
      ) : null}
      {children}
    </div>
  );
}

/** Frame of a tool as its own program: no header bar, only logo, name and settings. */
/** `ffmpeg`: the program can set up ffmpeg (FLOW Process, FLOW Acquire; ADR 0074). */
export function ToolFrame({ title, sub, children, ffmpeg = true }: { title: string; sub?: string; children: ComponentChildren; ffmpeg?: boolean }) {
  useA1Skin(title);
  const [ffmpegOpen, setFfmpegOpen] = useState(false);
  return (
    <div className="tl-frame">
      <header className="tl-frame__head">
        <span className="app-logo tl-logo" role="img" aria-label="FLOW" title="FLOW" style={{ ["--app-logo" as string]: LOGO }} />
        <h1>{title}</h1>
        {sub ? <span className="tl-frame__sub">{sub}</span> : null}
        <span className="tl-frame__gear">
          <HelpButton className="hx3-gear hx3-help" />
          <SettingsMenu title={title} className="hx3-gear" activeClass="hx3-gear--active" menuStyle={{ right: 16, top: 56 }} extra={ffmpeg ? [{ label: t("ffmpeg …"), onClick: () => setFfmpegOpen(true) }] : undefined} />
        </span>
      </header>
      <main className="tl-frame__main" aria-label={title}>
        {children}
      </main>
      {ffmpeg ? <FfmpegPrompt /> : null}
      {ffmpegOpen ? <FfmpegDialog onClose={() => setFfmpegOpen(false)} /> : null}
    </div>
  );
}

/** Heading of the right column, the same in all tools. */
export const sideTitle = () => t("What happens");
