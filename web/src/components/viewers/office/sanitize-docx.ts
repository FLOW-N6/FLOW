// Sanitizing the rendered DOCX HTML before display.
/**
 * Sanitizing the docx-preview output before it is shown as `srcdoc`.
 *
 * An exhibit is attacker material: docx-preview copies values from the
 * document (hyperlink targets, style values, font names, VML attributes) into HTML
 * and CSS. Display runs in `<iframe sandbox="">` anyway (no scripts,
 * no form submission, own origin) — this sanitizing additionally ensures
 * that nothing is loaded: an image beacon to a foreign host
 * would reveal that and when an investigator opened the document.
 *
 * Rules:
 *  - no script/iframe/object/embed/link/meta/base elements (plus other
 *    elements that can load resources or rewrite attributes),
 *  - no `on*` attributes,
 *  - `href` removed (only exception: SVG `<image>` with `data:image/…`),
 *  - images only as `data:image/…`,
 *  - in CSS no `@import` and no `url()` except `data:`,
 *  - no comment nodes and no `</style` in style text (`innerHTML` outputs
 *    both unescaped — otherwise a breakout when re-parsing).
 * `buildDocxSrcDoc` additionally sets a Content-Security-Policy that forbids
 * any loading — also via CSS notations a pattern overlooks.
 */

const FORBIDDEN_ELEMENTS = new Set([
  "script",
  "iframe",
  "frame",
  "frameset",
  "object",
  "embed",
  "applet",
  "link",
  "meta",
  "base",
  "form",
  "noscript",
  "template",
  "audio",
  "video",
  "source",
  "track",
  "picture",
  "portal",
  // SVG animations can set attributes (including href) after the fact.
  "set",
  "animate",
  "animatemotion",
  "animatetransform",
  "handler",
  "listener"
]);

/** Attributes that load a resource or navigate to a target. */
const URL_ATTRIBUTES = new Set([
  "srcset",
  "srcdoc",
  "action",
  "formaction",
  "poster",
  "background",
  "ping",
  "data",
  "codebase",
  "lowsrc",
  "dynsrc",
  "longdesc",
  "manifest",
  "cite",
  "usemap",
  "attributename"
]);

const DATA_IMAGE = /^data:image\//i;

function isDataImage(value: string): boolean {
  return DATA_IMAGE.test(value.trim());
}

/** `url(…)` with a target other than `data:` is neutralized, `@import` is dropped. */
export function sanitizeDocxCss(css: string): string {
  return css
    .replace(/@import\b[^;]*;?/gi, "")
    .replace(/url\(\s*(['"]?)([\s\S]*?)\1\s*\)/gi, (match, _quote: string, target: string) =>
      /^data:/i.test(target.trim()) ? match : "none"
    );
}

/**
 * Rules for ONE element (attributes, style text). Returns `true` if the
 * element is forbidden — the caller must remove it (it wants to advance
 * first while walking the tree).
 */
function sanitizeElement(element: Element): boolean {
  const name = element.localName.toLowerCase();
  if (FORBIDDEN_ELEMENTS.has(name)) return true;
  for (const attribute of Array.from(element.attributes)) {
    const attributeName = attribute.name.toLowerCase();
    const value = attribute.value;
    if (attributeName.startsWith("on")) {
      element.removeAttribute(attribute.name);
    } else if (attributeName === "href" || attributeName.endsWith(":href")) {
      if (!(name === "image" && isDataImage(value))) {
        element.removeAttribute(attribute.name);
      }
    } else if (attributeName === "src") {
      if (!(name === "img" && isDataImage(value))) {
        element.removeAttribute(attribute.name);
      }
    } else if (URL_ATTRIBUTES.has(attributeName)) {
      element.removeAttribute(attribute.name);
    } else if (/url\(|@import/i.test(value)) {
      // style="background:url(…)", fill="url(…)" etc.
      element.setAttribute(attribute.name, sanitizeDocxCss(value));
    }
  }
  if (name === "style") {
    // `<style>` is also output as raw text: a "</style>" in a
    // style value (font name) would end the element when re-parsing.
    element.textContent = sanitizeDocxCss(element.textContent ?? "").replace(/<\/(?=style)/gi, "<\\/");
  }
  return false;
}

/**
 * Sanitizes the rendered tree in place and returns its HTML.
 * Expects a node in a detached document
 * (`document.implementation.createHTMLDocument`) — there the browser loads
 * neither images nor styles, not even before sanitizing.
 */
export function sanitizeRenderedDocx(root: Element): string {
  // Comment nodes: docx-preview writes values from the document into them
  // ("comment #1 by <author> on <date>"). `innerHTML` outputs comment text
  // unescaped — an author "--><a href=…>" would break out of the comment when
  // re-parsing the srcdoc and stand as unchecked HTML in the document.
  const comments: Node[] = [];
  const walker = root.ownerDocument.createTreeWalker(root, 128 /* NodeFilter.SHOW_COMMENT */);
  while (walker.nextNode()) comments.push(walker.currentNode);
  for (const comment of comments) comment.parentNode?.removeChild(comment);

  for (const element of Array.from(root.querySelectorAll("*"))) {
    if (sanitizeElement(element)) element.remove();
  }
  return root.innerHTML;
}

/**
 * Complete document for `srcdoc`. The CSP allows only embedded
 * styles plus images and fonts as `data:` — no script, no request.
 */
export function buildDocxSrcDoc(sanitizedHtml: string): string {
  return [
    "<!doctype html>",
    '<html lang="de"><head><meta charset="utf-8">',
    `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; font-src data:; style-src 'unsafe-inline'">`,
    "<style>html,body{margin:0;padding:0;background:#808080}</style>",
    "</head><body>",
    sanitizedHtml,
    "</body></html>"
  ].join("");
}

/**
 * The document with its images blurred ("Blur media"); text stays readable. The clip keeps the blur
 * within the image, so that it does not run over the text next to it (a crop of the image itself
 * wins: it is set inline). A style in the head and no change of the images: the page has no scripts.
 */
export function blurDocxImages(srcDoc: string): string {
  // The first `</head>` is the one of `buildDocxSrcDoc`: nothing of the document stands before it.
  return srcDoc.replace("</head>", "<style>img,svg image{filter:blur(22px) saturate(.6)!important;clip-path:inset(0)}</style></head>");
}
