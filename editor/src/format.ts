// Formatted text out of a contenteditable: the content model's subset only
// (p h2 h3 h4 ul ol li blockquote strong em a br). The server sanitises again
// (admin::editor::sanitize); this keeps what the client sends, and what it compares, clean.

const BLOCK = new Set(["P", "DIV", "H1", "H2", "H3", "H4", "H5", "H6", "UL", "OL", "LI", "BLOCKQUOTE", "SECTION", "ARTICLE", "HEADER", "FOOTER", "TABLE", "TR", "TD", "TH", "PRE", "FIGURE", "FIGCAPTION"]);
const DROP = new Set(["SCRIPT", "STYLE", "TEMPLATE", "IMG", "SVG", "IFRAME", "OBJECT", "VIDEO", "AUDIO", "INPUT", "BUTTON", "SELECT", "TEXTAREA", "BL-UI"]);

/** An element, from any window: the canvas's nodes are not this window's `Element`s. */
const isEl = (n: Node | null | undefined): n is Element => !!n && n.nodeType === 1;

const esc = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

/** Tracked-change marks are not content: suggested words go, removed words stay. */
function skip(n: Node): boolean {
  if (!isEl(n)) return false;
  if (DROP.has(n.tagName)) return true;
  return n.tagName === "INS" && n.hasAttribute("data-bl-track");
}

function hasBlock(el: Element): boolean {
  for (const c of el.children) if (!skip(c) && (BLOCK.has(c.tagName) || hasBlock(c))) return true;
  return false;
}

const visible = (s: string) => s.replace(/<[^>]*>/g, "").trim() !== "";
const trimRun = (s: string) => s.trim().replace(/^(<br>\s*)+|(\s*<br>)+$/g, "").trim();

function inline(n: Node, inA = false): string {
  if (n.nodeType === Node.TEXT_NODE) return esc(n.textContent || "");
  if (!isEl(n) || skip(n)) return "";
  const kids = () => [...n.childNodes].map((c) => inline(c, inA || n.tagName === "A")).join("");
  const wrap = (t: string) => {
    const inner = kids();
    return visible(inner) ? `<${t}>${inner}</${t}>` : inner;
  };
  switch (n.tagName) {
    case "BR":
      return "<br>";
    case "B":
    case "STRONG":
      return wrap("strong");
    case "I":
    case "EM":
      return wrap("em");
    case "A": {
      const href = (n.getAttribute("href") || "").trim();
      const inner = kids();
      if (inA || !safeHref(href) || !visible(inner)) return inner;
      return `<a href="${href.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;")}">${inner}</a>`;
    }
    default:
      return kids();
  }
}

export function safeHref(href: string): boolean {
  const l = href.toLowerCase();
  return (
    ["https://", "http://", "mailto:", "tel:"].some((p) => l.startsWith(p) && l.length > p.length) ||
    (l.startsWith("/") && !l.startsWith("//")) ||
    l.startsWith("#")
  );
}

type Ctx = "top" | "quote" | "li";

function blocks(el: Element, ctx: Ctx): string {
  let out = "";
  let run = "";
  const flush = () => {
    if (visible(run)) out += ctx === "li" ? trimRun(run) : `<p>${trimRun(run)}</p>`;
    run = "";
  };
  for (const c of el.childNodes) {
    if (skip(c)) continue;
    if (isEl(c) && BLOCK.has(c.tagName)) {
      flush();
      out += block(c, ctx);
    } else if (isEl(c) && hasBlock(c)) {
      flush();
      out += blocks(c, ctx);
    } else run += inline(c);
  }
  flush();
  return out;
}

function block(el: Element, ctx: Ctx): string {
  const t = el.tagName;
  if (/^H[1-6]$/.test(t) && !hasBlock(el)) {
    const tag = t === "H1" || t === "H2" ? "h2" : t === "H3" ? "h3" : "h4";
    const inner = trimRun([...el.childNodes].map((c) => inline(c)).join(""));
    return visible(inner) ? `<${tag}>${inner}</${tag}>` : "";
  }
  if (t === "UL" || t === "OL") return list(el, t.toLowerCase());
  if (t === "LI") {
    const inner = blocks(el, "li");
    return visible(inner) ? `<ul><li>${inner}</li></ul>` : "";
  }
  if (t === "BLOCKQUOTE" && ctx === "top") {
    const inner = blocks(el, "quote");
    return inner ? `<blockquote>${inner}</blockquote>` : "";
  }
  if (hasBlock(el)) return blocks(el, ctx);
  const inner = trimRun([...el.childNodes].map((c) => inline(c)).join(""));
  return visible(inner) ? `<p>${inner}</p>` : "";
}

function list(el: Element, tag: string): string {
  let items = "";
  for (const c of el.childNodes) {
    if (skip(c)) continue;
    if (isEl(c) && c.tagName === "LI") {
      const inner = blocks(c, "li");
      if (visible(inner)) items += `<li>${inner}</li>`;
    } else if (isEl(c) && (c.tagName === "UL" || c.tagName === "OL")) {
      const nested = list(c, c.tagName.toLowerCase());
      if (nested) items += `<li>${nested}</li>`;
    } else {
      const inner = trimRun(inline(c));
      if (visible(inner)) items += `<li>${inner}</li>`;
    }
  }
  return items ? `<${tag}>${items}</${tag}>` : "";
}

/** The subset from an editable element's contents. */
export function toSubset(el: Element): string {
  return blocks(el, "top");
}

/** The subset from an HTML string (pasted content). */
export function htmlToSubset(doc: Document, html: string): string {
  const box = doc.createElement("div");
  // A detached template: nothing pasted runs or loads.
  const t = doc.createElement("template");
  t.innerHTML = html;
  box.append(t.content);
  return toSubset(box);
}

/** Plain text, one line, from an editable (tracked additions left out). */
export function plainText(el: Element): string {
  const clone = el.cloneNode(true) as Element;
  clone.querySelectorAll("ins[data-bl-track], bl-ui").forEach((n) => n.remove());
  return (clone.textContent || "").replace(/\s+/g, " ").trim();
}

/** Plain text with its line breaks (a step's title and what follows it, an address). */
export function plainLines(el: Element): string {
  const clone = el.cloneNode(true) as Element;
  clone.querySelectorAll("ins[data-bl-track], bl-ui").forEach((n) => n.remove());
  clone.querySelectorAll("br").forEach((n) => n.replaceWith("\n"));
  return (clone.textContent || "").split("\n").map((l) => l.replace(/\s+/g, " ").trim()).filter(Boolean).join("\n");
}

/** Plain text as paragraphs for formatted text typed in a box (blank line between). */
export function paragraphs(text: string): string {
  return text
    .split(/\n\s*\n/)
    .map((p) => p.trim())
    .filter(Boolean)
    .map((p) => `<p>${esc(p).replace(/\n/g, "<br>")}</p>`)
    .join("");
}

/** Formatted text back to plain paragraphs for a box. */
export function unparagraph(html: string): string {
  const t = document.createElement("template");
  t.innerHTML = html.replace(/<br\s*\/?>/g, "\n").replace(/<\/(p|h[2-4]|li|blockquote)>/g, "\n\n");
  return (t.content.textContent || "").replace(/\n{3,}/g, "\n\n").trim();
}
