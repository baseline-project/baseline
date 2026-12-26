// The canvas: the page as visitors see it, in a same-origin iframe drawn by the site's own
// template. This module reaches into it: section wrappers become focusable, the selected one
// gets its outline, its black bar and its foot, and its text becomes editable in place.
//
// Editing chrome lives in <bl-ui> elements with a shadow root that links the admin stylesheet,
// so the theme's CSS never reaches the chrome and the chrome's never reaches the theme. The
// only rules added to the page itself are scoped to [data-bl-*] attributes and bl-ui.

import { announce, h, icon, plural, roving } from "./dom";
import { htmlToSubset, paragraphs, plainLines, plainText, toSubset } from "./format";
import { HEAD, S, data, dirty, fieldsOf, label, section, typeOf, uuid, valuesOf, type Checks, type Problem, type Values } from "./model";
import { edited, flush, hooks } from "./save";
import { lines, tableNote } from "./table";

export let doc: Document;
let frame: HTMLIFrameElement;

/** Other modules listen: the rail redraws its rows and settings on these. */
export const events = new EventTarget();
const emit = (name: string, detail?: unknown) => events.dispatchEvent(new CustomEvent(name, { detail }));

const pto = (() => {
  const d = document.createElement("div");
  try {
    d.contentEditable = "plaintext-only";
  } catch {
    return false;
  }
  return d.contentEditable === "plaintext-only";
})();

// --- Setup --------------------------------------------------------------------------------

export function init(onReady: () => void) {
  frame = document.getElementById("ie-frame") as HTMLIFrameElement;
  const go = () => {
    if (doc === frame.contentDocument) return;
    doc = frame.contentDocument!;
    setup();
    onReady();
  };
  const d = frame.contentDocument;
  if (d && d.readyState === "complete" && d.body?.childElementCount) go();
  else frame.addEventListener("load", go, { once: true });
}

// The editing chrome keeps the admin's light look on any page, so it carries its own ground: the
// foot is white (shadowHost), and every line it draws on the page (the selected section's border,
// focus rings, the drop line) has a white edge under it, so it shows on a site's dark mode too.
const CANVAS_CSS = (font: string) => `
@font-face{font-family:"Schibsted Grotesk";font-style:normal;font-weight:400 900;font-display:swap;src:url("${font}") format("woff2")}
bl-ui{display:block}
[data-section]{position:relative;scroll-margin-top:96px}
[data-section]:not([data-bl-selected]):not([data-bl-busy]):hover{outline:2px dashed #9a9a9a;outline-offset:6px;cursor:pointer}
[data-section]:focus-visible{outline:3px solid #0039a6;outline-offset:6px;box-shadow:0 0 0 9px #fff}
[data-bl-selected],[data-bl-busy]{border:2px solid #000;box-shadow:0 0 0 2px #fff;margin-inline:calc(var(--bl-inset,20px) * -1);padding:0 calc(var(--bl-inset,20px) - 2px) 16px}
[data-bl-selected]>bl-ui[data-part=bar],[data-bl-busy]>bl-ui[data-part=busy]{margin:0 calc((var(--bl-inset,20px) - 2px) * -1) 16px}
[data-bl-selected]>bl-ui[data-part=foot]{margin:16px calc((var(--bl-inset,20px) - 2px) * -1) -16px}
[data-bl-selected]:focus-visible{outline:3px solid #0039a6;outline-offset:3px;box-shadow:0 0 0 6px #fff}
[data-bl-selected] [contenteditable]{outline:none;cursor:text}
[data-bl-selected] [contenteditable]:focus{outline:2px solid #0039a6;outline-offset:4px;box-shadow:0 0 0 6px #fff}
[data-bl-selected] li[contenteditable]:focus{outline-offset:1px;box-shadow:0 0 0 3px #fff}
[data-bl-placeholder]:empty::before{content:attr(data-bl-placeholder);color:#595959}
del[data-bl-track]{text-decoration:line-through 2px}
ins[data-bl-track]{text-decoration:underline 2px;text-underline-offset:3px;font-weight:700}
[data-bl-lift]{opacity:.5}
html[data-bl-dragging] bl-ui[data-part=add]{visibility:hidden}
[data-bl-drop]::after{content:"";position:absolute;left:calc(var(--bl-inset,20px) * -1);right:calc(var(--bl-inset,20px) * -1);height:4px;background:#000;box-shadow:0 0 0 2px #fff;pointer-events:none;z-index:6}
[data-bl-drop=before]::after{top:-12px}
[data-bl-drop=after]::after{bottom:-12px}
html[data-bl-dragging],html[data-bl-dragging] *{cursor:grabbing!important;user-select:none;-webkit-user-select:none}
[data-bl-empty-image],[data-bl-empty-table]{display:flex;flex-direction:column;align-items:center;justify-content:center;gap:8px;min-height:180px;background:#dcdfe3;color:#3d3d3d;font:15px/1.4 "Schibsted Grotesk",system-ui,sans-serif}
`;

function setup() {
  try {
    doc.execCommand("defaultParagraphSeparator", false, "p");
  } catch {
    /* older engines */
  }
  const style = doc.createElement("style");
  style.id = "bl-editor";
  style.textContent = CANVAS_CSS(data.font);
  doc.head.append(style);
  // The iframe is as tall as its page, so the admin page scrolls, not the frame.
  new ResizeObserver(fit).observe(doc.body);
  fit();
  for (const w of wrappers()) prepare(w);
  for (const s of S.suggestions) originals.set(s.id, JSON.stringify(section(s.section)?.values ?? {}));
  for (const w of wrappers()) track(w);
  drawMarks();
  drawAdd();

  doc.addEventListener("mousedown", onMouseDown, true);
  doc.addEventListener("click", onClick, true);
  doc.addEventListener("focusin", onFocusIn);
  doc.addEventListener("keydown", onKey);
  doc.addEventListener("input", onInput);
  doc.addEventListener("paste", onPaste);
  // A form on the page (a search box, a Form section) does not send from the editor: it would
  // take the page being edited away.
  doc.addEventListener("submit", (e) => e.preventDefault(), true);
  doc.addEventListener("selectionchange", () => updatePressed());
  hooks.sync = sync;
  hooks.applyChecks = applyChecks;
  hooks.applyHtml = applyHtml;
}

/** The iframe is as tall as its page (open menus included), so the admin page scrolls. */
export function fit() {
  if (!doc) return;
  let h = doc.documentElement.scrollHeight;
  for (const pop of doc.querySelectorAll("bl-ui[data-part=add]")) {
    const p = pop.shadowRoot?.querySelector<HTMLElement>(".ie-add-pop:not([hidden])");
    if (p) h = Math.max(h, p.getBoundingClientRect().bottom + doc.documentElement.scrollTop + 24);
  }
  frame.style.height = h + "px";
}

export function wrappers(): HTMLElement[] {
  return [...doc.querySelectorAll<HTMLElement>("[data-section]")];
}

export function wrapperOf(id: string): HTMLElement | null {
  return doc.querySelector<HTMLElement>(`[data-section="${CSS.escape(id)}"]`);
}

/** Makes a wrapper a keyboard stop with a name. */
function prepare(w: HTMLElement) {
  const id = w.dataset.section!;
  w.tabIndex = 0;
  w.setAttribute("role", "group");
  w.setAttribute("aria-label", `${label(id)} section`);
  w.setAttribute("aria-roledescription", "editable section");
  w.id = `s-${id}`;
  if (typeOf(id) === "image" && !w.querySelector("img, picture, [data-bl-empty-image]")) emptyImage(w);
  if (typeOf(id) === "details" && !fieldsOf(id).some((f) => f.name !== "heading") && !w.querySelector("section, [data-bl-empty-table]")) {
    const first = S.sections.find((s) => s.type === "details")?.id === id;
    w.append(h(doc, "div", { "data-bl-empty-table": true }, first ? "Nothing to show yet. The page's own fields, like a date or a place, show here once they are filled in." : "A page shows its details once, in the first Details section."));
  }
  if (typeOf(id) === "table" && fieldsOf(id).some((f) => f.name === "rows") && !w.querySelector("table, [data-bl-empty-table]")) {
    const box = h(doc, "div", { "data-bl-empty-table": true }, icon(doc, "table"), "Copy the cells in your spreadsheet and paste them here, or in Rows in the section settings.");
    const note = w.querySelector(".table-note");
    if (note) note.before(box);
    else w.querySelector("section")?.append(box);
  }
}

/** An Image section without a file always shows where the image goes (the theme draws nothing,
 *  or the caption alone). Editor-only: the server draws the section again after editing. */
function emptyImage(w: HTMLElement) {
  const id = String(section(w.dataset.section!)?.values.image ?? "");
  const box = h(doc, "div", { "data-bl-empty-image": true }, icon(doc, "image"), id && !data.media[id] ? "This image was deleted. Choose another." : "No image chosen yet");
  const fig = w.querySelector("figure");
  if (fig) fig.prepend(box);
  else w.append(h(doc, "figure", { class: "image", "data-bl-new": true }, box, h(doc, "figcaption", {})));
}

// --- Tracked changes (C08) ------------------------------------------------------------------

const originals = new Map<string, string>();

/** The element a field is drawn in, for tracked changes and in-place editing. */
function fieldEl(w: HTMLElement, type: string, field: string): HTMLElement | null {
  const q = (s: string) => w.querySelector<HTMLElement>(s);
  if (type === "page_head") return field === "title" ? q("h1") : field === "summary" ? q(".summary") : null;
  if (type === "disclosure") return field === "heading" ? q("summary") : field === "body" ? q(".text") : null;
  if (field === "heading") return q("h2");
  if (type === "text" && field === "body") return q(".text");
  if (type === "steps" && field === "steps") return q("ol");
  if (type === "image" && field === "caption") return q("figcaption");
  if (type === "table" && (field === "intro" || field === "note")) return q(`.table-${field}`);
  if (type === "contact" && field === "name") return q("p > strong");
  if (type === "callout" && field === "message") return q("[data-bl-field=message]");
  return q(`.field-${CSS.escape(field)}`);
}

/** Draws pending suggestions on a section as tracked changes. */
function track(w: HTMLElement) {
  const id = w.dataset.section!;
  for (const s of S.suggestions) {
    if (s.section !== id) continue;
    if (originals.get(s.id) !== JSON.stringify(section(id)?.values ?? {})) continue; // edited since
    for (const [field, t] of Object.entries(s.tracked)) {
      const el = fieldEl(w, typeOf(id), field);
      if (!el) continue;
      if (Array.isArray(t)) {
        const items = [...el.querySelectorAll(":scope > li")];
        t.forEach((html, i) => {
          const li = items[i] ?? el.appendChild(doc.createElement("li"));
          li.innerHTML = html;
        });
      } else el.innerHTML = t;
    }
  }
}

// --- Selection -------------------------------------------------------------------------------

interface Editable {
  el: HTMLElement;
  field: string;
  /** `lines`: plain text that may have line breaks. */
  kind: "plain" | "formatted" | "steps" | "lines";
}

let eds: Editable[] = [];
/** Whether the selected section was typed in (or formatted, or had steps added). */
let touched = false;
let snapshot = "";
let before = "";
let lastFormatted: HTMLElement | null = null;
let savedRange: Range | null = null;

function onClick(e: MouseEvent) {
  const t = e.target as Element;
  const a = t.closest("a");
  // Links in the page don't navigate while editing, and a fold-out opens by being selected.
  if ((a || t.closest("summary")) && !t.closest("bl-ui")) e.preventDefault();
  const w = t.closest<HTMLElement>("[data-section]");
  if (!w || t.closest("bl-ui")) return;
  if (w.dataset.section !== S.selected) select(w.dataset.section!);
}

/** Selecting a section adds its bar, which moves the text down: so the caret's place is
 *  read at mousedown, before anything moves, and put back once the text is editable. */
function onMouseDown(e: MouseEvent) {
  if (e.button !== 0) return;
  const t = e.target as Element;
  if (t.closest("bl-ui")) return;
  const w = t.closest<HTMLElement>("[data-section]");
  if (!w || w.dataset.section === S.selected) return;
  const r = (doc as any).caretRangeFromPoint?.(e.clientX, e.clientY) as Range | null;
  e.preventDefault(); // the wrapper would take focus and swallow the first key
  select(w.dataset.section!);
  const node = r?.startContainer;
  const el = node ? ((node.nodeType === 1 ? node : node.parentElement) as HTMLElement | null) : null;
  const ed = el?.closest<HTMLElement>("[contenteditable]:not([contenteditable=false])");
  if (ed && r) {
    ed.focus();
    const sel = doc.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(r);
  } else w.focus();
}

function onFocusIn(e: FocusEvent) {
  const t = e.target as HTMLElement;
  const w = t.closest<HTMLElement>("[data-section]");
  if (t.isContentEditable && t.closest("[data-bl-selected]") && eds.some((x) => x.el === t && x.kind === "formatted")) lastFormatted = t;
  if (w && w.dataset.section !== S.selected && t !== w && !t.closest("bl-ui")) select(w.dataset.section!);
}

export function selected(): HTMLElement | null {
  return S.selected ? wrapperOf(S.selected) : null;
}

/** Busy sections (someone else is editing them): name, or undefined. */
export const busy = new Map<string, string>();

export function select(id: string | null, focus: "none" | "wrapper" | "edit" = "none") {
  if (id === S.selected) {
    if (id && focus !== "none") focusIn(id, focus);
    return;
  }
  deselect();
  if (!id) return;
  const w = wrapperOf(id);
  if (!w) return;
  S.selected = id;
  touched = false;
  before = JSON.stringify(valuesOf(id));
  clearMarks(w);
  snapshot = w.innerHTML;
  w.dataset.blSelected = "";
  inset(w);
  if (!busy.has(id)) eds = makeEditables(id, w);
  w.prepend(bar(id));
  drawFoot();
  drawAdd();
  emit("select", id);
  announce(`${label(id)} section selected.${busy.has(id) ? ` ${busy.get(id)} is editing it.` : eds.length ? " Type to edit." : ""}`);
  focusIn(id, focus);
}

function focusIn(id: string, how: "none" | "wrapper" | "edit") {
  const w = wrapperOf(id);
  if (!w || how === "none") return;
  if (how === "edit" && eds[0]) {
    // The field that needs filling in first (a new section's steps, text…), else the first.
    const required = (f: string) => fieldsOf(id).some((x) => x.name === f && x.required);
    const empty = (e: Editable) => !plainText(e.el);
    const main = eds.find((e) => required(e.field) && empty(e)) ?? eds[0];
    const el = main.kind === "steps" ? main.el.querySelector<HTMLElement>("li") ?? main.el : main.el;
    el.focus();
    caretEnd(el);
  } else w.focus();
}

function caretEnd(el: HTMLElement) {
  const r = doc.createRange();
  r.selectNodeContents(el);
  r.collapse(false);
  const s = doc.getSelection()!;
  s.removeAllRanges();
  s.addRange(r);
}

/** Lines the outline 20px outside the text, or less where the page has no room (phone). */
function inset(w: HTMLElement) {
  const left = w.getBoundingClientRect().left;
  w.style.setProperty("--bl-inset", `${Math.max(8, Math.min(20, left - 4))}px`);
}

export function deselect() {
  const id = S.selected;
  if (!id) return;
  const w = wrapperOf(id);
  sync();
  S.selected = null;
  if (w) {
    stripEditing(w);
    delete w.dataset.blSelected;
    w.style.removeProperty("--bl-inset");
    const now = JSON.stringify(valuesOf(id));
    if (now === before) {
      w.innerHTML = snapshot; // exactly as the theme drew it
    } else if (id === HEAD || typeOf(id) === "page_head") {
      w.innerHTML = headHtml();
    } else {
      // Drawn again by the server with the next save, so the page is the theme's own markup.
      S.rerender.add(id);
      edited();
    }
  }
  eds = [];
  lastFormatted = null;
  drawMarks();
  drawAdd();
  emit("select", null);
}

/** Takes the chrome and every editing attribute off a section. */
function stripEditing(w: HTMLElement) {
  w.querySelectorAll(":scope > bl-ui").forEach((n) => n.remove());
  w.querySelectorAll("[contenteditable], [data-bl-placeholder]").forEach((n) => {
    for (const a of ["contenteditable", "data-bl-placeholder", "role", "aria-label", "aria-multiline", "spellcheck"]) n.removeAttribute(a);
  });
}

/** The page head as content::render draws it (title and summary are the item's). */
function headHtml(): string {
  const esc = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  const summary = String(S.values.summary ?? "");
  return `<header class="page-head">\n<h1>${esc(String(S.values.title ?? ""))}</h1>\n${summary ? `<div class="summary">${summary}</div>\n` : ""}</header>\n`;
}

// --- Editing in place -------------------------------------------------------------------

function editable(el: HTMLElement, kind: "plain" | "formatted", placeholder: string) {
  el.contentEditable = kind === "plain" && pto ? "plaintext-only" : "true";
  el.dataset.blPlaceholder = placeholder;
  el.setAttribute("aria-label", placeholder.replace(/^Add (a |an )?/, "").replace(/^./, (c) => c.toUpperCase()));
  el.setAttribute("aria-multiline", kind === "formatted" ? "true" : "false");
  el.setAttribute("role", "textbox");
  el.spellcheck = true;
  el.querySelectorAll("ins[data-bl-track]").forEach((i) => i.setAttribute("contenteditable", "false"));
}

function makeEditables(id: string, w: HTMLElement): Editable[] {
  const out: Editable[] = [];
  const type = typeOf(id);
  const fields = fieldsOf(id);
  const has = (n: string) => fields.some((f) => f.name === n);
  const plain = (el: HTMLElement | null, field: string, ph: string) => {
    if (!el) return;
    editable(el, "plain", ph);
    out.push({ el, field, kind: "plain" });
  };
  const fmt = (el: HTMLElement | null, field: string, ph: string) => {
    if (!el) return;
    editable(el, "formatted", ph);
    out.push({ el, field, kind: "formatted" });
  };
  const make = (tag: string, cls: string, where: (el: HTMLElement) => void) => {
    const el = h(doc, tag, cls ? { class: cls, "data-bl-new": true } : { "data-bl-new": true });
    where(el);
    return el;
  };
  switch (type) {
    case "page_head": {
      const head = w.querySelector<HTMLElement>("header") ?? w;
      plain(w.querySelector("h1"), "title", "Add a title");
      if (has("summary")) {
        const s = w.querySelector<HTMLElement>(".summary") ?? make("div", "summary", (el) => head.append(el));
        fmt(s, "summary", "Add a summary");
      }
      break;
    }
    case "text":
      fmt(w.querySelector(".text") ?? make("div", "text", (el) => w.append(el)), "body", "Start typing");
      break;
    case "steps": {
      const box = w.querySelector<HTMLElement>("section") ?? w;
      const ol = box.querySelector<HTMLElement>("ol") ?? make("ol", "", (el) => box.append(el));
      if (has("heading")) plain(box.querySelector("h2") ?? make("h2", "", (el) => box.insertBefore(el, ol)), "heading", "Add a heading");
      if (!ol.querySelector("li")) ol.append(doc.createElement("li"));
      for (const li of ol.querySelectorAll<HTMLElement>(":scope > li")) stepItem(li);
      out.push({ el: ol, field: "steps", kind: "steps" });
      break;
    }
    case "callout": {
      const aside = w.querySelector<HTMLElement>("aside") ?? w;
      plain(aside.querySelector("h2"), "heading", "Add a heading");
      let msg = aside.querySelector<HTMLElement>("[data-bl-field=message]");
      if (!msg) {
        msg = h(doc, "div", { "data-bl-field": "message" });
        const hasLink = !!section(id)?.values.link;
        const kids = [...aside.childNodes].filter((n) => {
          if (n.nodeType !== 1) return n.textContent?.trim();
          if (!(n as HTMLElement).matches) return false;
          if ((n as HTMLElement).matches("p.tone, h2")) return false;
          if (hasLink && n === aside.lastElementChild && (n as HTMLElement).matches("p") && (n as HTMLElement).querySelector("a")) return false;
          return true;
        });
        const h2 = aside.querySelector("h2");
        if (h2) h2.after(msg);
        else aside.append(msg);
        msg.append(...kids);
      }
      fmt(msg, "message", "Add the message");
      break;
    }
    case "image": {
      const fig = w.querySelector<HTMLElement>("figure") ?? (emptyImage(w), w.querySelector<HTMLElement>("figure")!);
      plain(fig.querySelector("figcaption") ?? make("figcaption", "", (el) => fig.append(el)), "caption", "Add a caption");
      break;
    }
    case "table": {
      const box = w.querySelector<HTMLElement>("section") ?? w;
      const h2 = box.querySelector<HTMLElement>("h2") ?? make("h2", "", (el) => box.prepend(el));
      plain(h2, "heading", "Add a heading");
      if (has("intro")) plain(box.querySelector(".table-intro") ?? make("p", "table-intro", (el) => h2.after(el)), "intro", "Add an introduction");
      if (has("note")) fmt(box.querySelector(".table-note") ?? make("div", "table-note", (el) => box.append(el)), "note", "Add a note under the table");
      break;
    }
    case "disclosure": {
      const d = w.querySelector<HTMLDetailsElement>("details");
      if (!d) break;
      d.open = true; // its text is there to edit; how visitors find it is a setting
      const sum = d.querySelector<HTMLElement>("summary") ?? make("summary", "", (el) => d.prepend(el));
      // The words in an element of their own: in the summary itself a space would fold it.
      const words = h(doc, "span", {}, ...sum.childNodes);
      sum.append(words);
      plain(words, "heading", "Add the words people click");
      fmt(d.querySelector(".text") ?? make("div", "text", (el) => d.append(el)), "body", "Add the text it opens");
      break;
    }
    case "details":
    case "search_box": {
      const box = w.querySelector<HTMLElement>("section");
      if (box) plain(box.querySelector("h2") ?? make("h2", "", (el) => box.prepend(el)), "heading", "Add a heading");
      break;
    }
    case "contact": {
      const h2 = w.querySelector<HTMLElement>("h2");
      if (h2 && has("heading")) {
        // The theme's own word is not the section's heading: it shows where one would go.
        const own = section(id)?.values.heading;
        const word = h2.textContent || "Contact";
        if (!own) h2.textContent = "";
        plain(h2, "heading", word);
      }
      plain(w.querySelector("p > strong"), "name", "Add a name");
      // Email, phone and hours on the page too: "Email: " stays the theme's words, the value
      // after it is typed in place.
      const box = w.querySelector<HTMLElement>("section") ?? w;
      const ul = box.querySelector<HTMLElement>("ul") ?? make("ul", "", (el) => box.append(el));
      for (const [field, word] of [["address", "Address"], ["email", "Email"], ["phone", "Phone"], ["hours", "Hours"]] as const) {
        if (!has(field)) continue;
        let li = [...ul.querySelectorAll<HTMLElement>(":scope > li")].find((x) => (x.textContent || "").startsWith(`${word}:`));
        if (!li) {
          li = h(doc, "li", { "data-bl-new": true }, `${word}: `);
          ul.append(li);
        }
        let el = li.querySelector<HTMLElement>("a, [data-bl-value]");
        if (!el) {
          // The text after "Hours: " into its own element, to edit it alone.
          const rest = plainLines(li).slice(word.length + 1).trim();
          li.textContent = `${word}: `;
          el = h(doc, "span", { "data-bl-value": true }, ...withBreaks(rest));
          li.append(el);
        }
        if (field === "address") {
          editable(el, "plain", "Add an address");
          el.setAttribute("aria-multiline", "true");
          out.push({ el, field, kind: "lines" });
        } else plain(el, field, `Add ${field === "hours" ? "opening hours" : `a ${field === "email" ? "email address" : "phone number"}`}`);
      }
      break;
    }
    default:
      if (has("heading")) plain(w.querySelector("h2"), "heading", "Add a heading");
      for (const f of fields) {
        if (f.many || f.name === "heading") continue;
        const el = w.querySelector<HTMLElement>(`.field-${CSS.escape(f.name)}`);
        if (f.kind === "text") plain(el, f.name, `Add ${f.label.toLowerCase()}`);
        if (f.kind === "formatted") fmt(el, f.name, `Add ${f.label.toLowerCase()}`);
      }
  }
  return out;
}

/** Text with line breaks, as nodes. */
const withBreaks = (text: string): Node[] => text.split("\n").flatMap((l, i) => (i ? [doc.createElement("br"), doc.createTextNode(l)] : [doc.createTextNode(l)]));

function stepItem(li: HTMLElement) {
  // A step's title is its first line: on the page it runs on, here the break shows.
  const title = li.querySelector(":scope > .step-title");
  if (title && !title.nextElementSibling?.matches("br")) title.after(doc.createElement("br"));
  editable(li, "plain", "Add a step");
  li.setAttribute("aria-label", "Step");
  li.setAttribute("aria-multiline", "true");
}

/** A line break where the caret is: in a step, what is above it becomes the step's title. */
function lineBreak() {
  const sel = doc.getSelection()!;
  const inside = (n: Node | null) => !!n && eds.some((e) => (e.kind === "steps" || e.kind === "lines") && e.el.contains(n));
  if (!inside(sel.anchorNode) || !(doc.activeElement as HTMLElement | null)?.isContentEditable) {
    // From the menu on a phone the text has lost the focus: put it back where it was.
    if (!savedRange || !inside(savedRange.startContainer)) return;
    const at = savedRange.startContainer;
    const r = savedRange;
    ((at.nodeType === 1 ? at : at.parentElement) as HTMLElement).closest<HTMLElement>("[contenteditable]")?.focus();
    sel.removeAllRanges();
    sel.addRange(r);
  }
  doc.execCommand("insertLineBreak");
  touched = true;
  edited();
}

/** Reads the selected section's editable text into the model. */
export function sync() {
  const id = S.selected;
  // Untouched text is left alone: reading it back could differ by a space and make a
  // suggestion on it look stale.
  if (!id || !eds.length || !touched) return;
  const vals: Values = valuesOf(id);
  for (const e of eds) {
    let v: unknown;
    if (e.kind === "plain") v = plainText(e.el);
    else if (e.kind === "formatted") v = toSubset(e.el);
    else if (e.kind === "lines") v = plainLines(e.el);
    else v = [...e.el.querySelectorAll(":scope > li")].map((li) => plainLines(li)).filter(Boolean);
    if ((v === "" || (Array.isArray(v) && !v.length)) && !fieldsOf(id).find((f) => f.name === e.field)?.required) delete vals[e.field];
    else vals[e.field] = v;
  }
  if (typeOf(id) === "page_head") document.querySelectorAll(".ie-band [aria-current=page]").forEach((n) => (n.textContent = String(S.values.title || "Untitled")));
}

function onInput(e: Event) {
  const t = e.target as HTMLElement;
  // Not a field of a form on the page: its text is nobody's edit.
  if (!t.closest?.("[data-bl-selected]") || t.closest("bl-ui") || !t.isContentEditable) return;
  touched = true;
  edited();
}

/** Cells pasted anywhere on a selected Table section are its rows: a spreadsheet copies them
 *  with tabs between. */
function pasteRows(e: ClipboardEvent, t: HTMLElement): boolean {
  const id = S.selected;
  const text = e.clipboardData?.getData("text/plain") ?? "";
  if (!id || busy.has(id) || typeOf(id) !== "table" || !text.includes("\t") || !fieldsOf(id).some((f) => f.name === "rows")) return false;
  if (t.closest?.("bl-ui")) return false;
  const vals = section(id)?.values;
  if (!vals) return false;
  e.preventDefault();
  sync();
  vals.rows = lines(text);
  S.rerender.add(id);
  pasted = id;
  edited();
  emit("select", id); // the rail's box shows them too
  flush();
  announce(`Rows pasted. ${tableNote(vals.rows)}.`);
  return true;
}

/** The section whose rows were just pasted on the page: drawn again even with the caret in it. */
let pasted: string | null = null;

function onPaste(e: ClipboardEvent) {
  const t = e.target as HTMLElement;
  if (pasteRows(e, t)) return;
  const host = (t.nodeType === 1 ? t : t.parentElement)?.closest<HTMLElement>("[contenteditable]");
  if (!host || !host.closest("[data-bl-selected]")) return;
  e.preventDefault();
  const cd = e.clipboardData!;
  const ed = eds.find((x) => x.el === host || (x.kind === "steps" && x.el.contains(host)));
  if (ed?.kind === "formatted") {
    const html = cd.getData("text/html") || paragraphs(cd.getData("text/plain"));
    doc.execCommand("insertHTML", false, htmlToSubset(doc, html));
  } else {
    doc.execCommand("insertText", false, cd.getData("text/plain").replace(/\s+/g, " "));
  }
}

function onKey(e: KeyboardEvent) {
  const t = e.target as HTMLElement;
  if (t.closest?.("bl-ui")) return;
  const w = t.closest?.<HTMLElement>("[data-section]");
  if (!w) return;
  const id = w.dataset.section!;
  if (t === w && (e.key === "Enter" || e.key === " ")) {
    e.preventDefault();
    select(id, "edit");
    if (S.selected === id && !eds.length) w.querySelector<HTMLElement>("bl-ui")?.shadowRoot?.querySelector<HTMLElement>("button")?.focus();
    return;
  }
  if (e.key === "Escape" && S.selected === id) {
    e.preventDefault();
    deselect();
    w.focus();
    return;
  }
  if (!t.isContentEditable) return;
  if (e.key === " " && t.closest("summary")) {
    // In a summary the browser takes a space as a click on it.
    e.preventDefault();
    doc.execCommand("insertText", false, " ");
    return;
  }
  const mod = e.metaKey || e.ctrlKey;
  if (mod && e.key.toLowerCase() === "k") {
    e.preventDefault();
    openLink();
    return;
  }
  if (mod && e.key.toLowerCase() === "s") {
    e.preventDefault();
    flush();
    return;
  }
  if (e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
    e.preventDefault();
    move(id, e.key === "ArrowUp" ? -1 : 1);
    return;
  }
  const li = t.closest("li");
  const ed = eds.find((x) => x.el === t);
  if (li && eds.some((x) => x.kind === "steps" && x.el.contains(li))) {
    if (e.key === "Enter" && e.shiftKey) {
      e.preventDefault();
      lineBreak();
    } else if (e.key === "Enter") {
      e.preventDefault();
      const next = doc.createElement("li");
      li.after(next);
      stepItem(next);
      next.focus();
      touched = true;
      edited();
    } else if (e.key === "Backspace" && !plainText(li) && li.parentElement!.children.length > 1) {
      e.preventDefault();
      const prev = (li.previousElementSibling ?? li.nextElementSibling) as HTMLElement;
      li.remove();
      prev.focus();
      caretEnd(prev);
      touched = true;
      edited();
    }
    return;
  }
  if (ed?.kind === "plain" && e.key === "Enter") e.preventDefault(); // one line
  if (ed?.kind === "lines" && e.key === "Enter") {
    e.preventDefault();
    lineBreak();
  }
}

// --- The black bar (rule 8) -------------------------------------------------------------------

function shadowHost(part: string): [HTMLElement, ShadowRoot] {
  const el = doc.createElement("bl-ui");
  el.dataset.part = part;
  const root = el.attachShadow({ mode: "open" });
  root.append(
    h(doc, "link", { rel: "stylesheet", href: data.css }),
    h(doc, "style", {}, ":host{all:initial;display:block;color:#000;font:16px/1.5 \"Schibsted Grotesk\",system-ui,sans-serif;--border:2px solid #000;--rule:4px solid #000;--divider:1px solid #d9d9d9;--target:2.75rem;--control:3rem}:host([data-part=foot]){background:#fff}"),
  );
  return [el, root];
}

function button(cls: string, labelText: string, content: Node | string, on: (e: MouseEvent) => void, keepSelection = false) {
  const b = h(doc, "button", { class: cls, type: "button", "aria-label": typeof content === "string" && content === labelText ? null : labelText }, content);
  if (keepSelection) b.addEventListener("mousedown", (e) => e.preventDefault());
  b.addEventListener("click", on);
  return b;
}

function bar(id: string): HTMLElement {
  const [host, root] = shadowHost("bar");
  const name = label(id);
  const tb = h(doc, "div", { class: "ie-bar", role: "toolbar", "aria-label": `${name} section` });
  const who = busy.get(id);
  if (id !== HEAD && !who) {
    // Pointer only: Move up and Move down (and the Sections list) are the keyboard path.
    const grip = h(doc, "span", { class: "ie-bar-grip", "aria-hidden": "true" }, icon(doc, "grip-vertical"));
    grip.addEventListener("pointerdown", (e) => dragSection(e, id));
    tb.append(grip);
  }
  tb.append(h(doc, "span", { class: "ie-bar-name" }, name));
  if (who) {
    tb.append(h(doc, "span", { class: "ie-bar-busy" }, icon(doc, "users"), `${who} is editing`));
    root.append(tb);
    return host;
  }
  // The count only: the foot of the section names each problem.
  const nProblems = S.checks.items.filter((p) => p.section === id).length;
  if (nProblems) tb.append(h(doc, "span", { class: "ie-bar-problem" }, h(doc, "span", { class: "mark mark-triangle mark-white-tri", "aria-hidden": "true" }), plural(nProblems, "problem", "problems")));
  const rich = eds.some((e) => e.kind === "formatted");
  if (rich) {
    tb.append(h(doc, "span", { class: "ie-bar-sep", "aria-hidden": "true" }));
    const style = h(doc, "select", { class: "ie-style ie-wide-tool", id: "ie-style", "aria-label": "Text style" },
      ...STYLES.map(([tag, text]) => h(doc, "option", { value: tag }, text))) as HTMLSelectElement;
    style.addEventListener("change", () => block(style.value));
    tb.append(
      style,
      button("ie-tool ie-tool-b", "Bold", h(doc, "b", {}, "B"), () => format("bold"), true),
      button("ie-tool ie-tool-i", "Italic", h(doc, "i", {}, "I"), () => format("italic"), true),
      button("ie-tool ie-tool-link ie-wide-tool", "Link", "Link", () => openLink(), true),
      button("ie-tool ie-tool-list ie-wide-tool", "List", "List", () => format("insertUnorderedList"), true),
    );
  }
  const breaks = eds.some((e) => e.kind === "steps" || e.kind === "lines");
  // Shift and Enter does it too; a phone's keyboard has neither together.
  if (breaks) {
    tb.append(
      h(doc, "span", { class: "ie-bar-sep", "aria-hidden": "true" }),
      button("ie-tool ie-tool-list ie-wide-tool", "Line break", "Line break", () => lineBreak(), true),
    );
  }
  tb.append(h(doc, "span", { class: "ie-bar-space" }));
  const i = S.sections.findIndex((s) => s.id === id);
  const first = i <= 0;
  const last = i < 0 || i === S.sections.length - 1;
  const up = button("ie-tool ie-tool-icon", `Move ${name} up`, icon(doc, "arrow-up"), () => move(id, -1));
  const down = button("ie-tool ie-tool-icon", `Move ${name} down`, icon(doc, "arrow-down"), () => move(id, 1));
  if (first) up.setAttribute("aria-disabled", "true");
  if (last) down.setAttribute("aria-disabled", "true");
  tb.append(up, down);
  if (id !== HEAD) {
    tb.append(
      button("ie-tool ie-tool-icon ie-wide", `Duplicate ${name}`, icon(doc, "copy"), () => duplicate(id)),
      button("ie-tool ie-tool-icon ie-wide", `Delete ${name}`, icon(doc, "trash-2"), () => remove(id)),
    );
  }
  // On a phone the bar keeps B, I and the arrows; the rest is under "…" (C05-C08_375).
  const items: HTMLElement[] = [];
  const row = (text: string, on: () => void, cls = "menu-row", keep = true) =>
    button(cls, text, h(doc, "span", { class: "menu-row-label" }, text), () => {
      close();
      on();
    }, keep);
  if (rich) {
    for (const [tag, text] of STYLES) {
      const r = row(text, () => block(tag));
      r.dataset.block = tag;
      items.push(r);
    }
    items.push(row("Link", () => openLink()), row("List", () => format("insertUnorderedList")));
  }
  if (breaks) items.push(row("Line break", () => lineBreak()));
  if (id !== HEAD) items.push(row("Duplicate", () => duplicate(id), "menu-row", false), row("Delete", () => remove(id), "menu-row danger", false));
  let close = () => {};
  if (items.length) {
    const menu = h(doc, "div", { class: "ie-more menu-box", hidden: true, role: "group", "aria-label": `More for ${name}` }, ...items);
    const more = button("ie-tool ie-tool-icon ie-narrow", `More for ${name}`, icon(doc, "ellipsis"), () => {
      const open = menu.hidden;
      menu.hidden = !open;
      more.setAttribute("aria-expanded", String(open));
      if (open) menu.querySelector<HTMLElement>("button")?.focus();
    }, true);
    close = () => {
      menu.hidden = true;
      more.setAttribute("aria-expanded", "false");
    };
    more.setAttribute("aria-expanded", "false");
    more.setAttribute("aria-haspopup", "true");
    menu.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        close();
        more.focus();
      }
    });
    tb.append(more);
    root.append(tb, menu);
  } else root.append(tb);
  root.append(linkBox());
  roving(tb, "button, select");
  return host;
}

/** The text styles of formatted text (content::html allows p, h2, h3, h4). */
const STYLES: [string, string][] = [
  ["p", "Paragraph"],
  ["h2", "Heading 2"],
  ["h3", "Heading 3"],
  ["h4", "Heading 4"],
];

/** Makes the block the caret is in a paragraph or a heading. */
function block(tag: string) {
  const el = lastFormatted ?? eds.find((e) => e.kind === "formatted")?.el;
  if (!el) return;
  restore(el);
  doc.execCommand("formatBlock", false, `<${tag}>`);
  touched = true;
  edited();
  updatePressed();
  announce(tag === "p" ? "Paragraph." : `Heading level ${tag.slice(1)}.`);
}

/** C16's "Fix" for a heading that skips a level: the heading becomes the level it should be. */
export function fixHeading(id: string, level: number, words: string): boolean {
  select(id, "none");
  const host = eds.find((e) => e.kind === "formatted");
  if (!host) return false;
  const heads = [...host.el.querySelectorAll<HTMLElement>("h1, h2, h3, h4, h5, h6")];
  const norm = (t: string) => t.replace(/\s+/g, " ").trim();
  const old = heads.find((x) => norm(x.textContent || "") === norm(words)) ?? heads.find((x) => Number(x.tagName[1]) > level);
  if (!old) return false;
  const tag = `h${Math.min(4, Math.max(2, level))}`;
  const n = doc.createElement(tag);
  n.append(...old.childNodes);
  old.replaceWith(n);
  touched = true;
  edited();
  flush();
  announce(`"${norm(n.textContent || "")}" is a level ${tag.slice(1)} heading now.`);
  return true;
}

function format(cmd: string) {
  const el = lastFormatted ?? eds.find((e) => e.kind === "formatted")?.el;
  if (!el) return;
  restore(el);
  doc.execCommand(cmd, false);
  touched = true;
  edited();
  updatePressed();
}

/** Puts focus and the selection back in the text before a toolbar command. */
function restore(el: HTMLElement) {
  const sel = doc.getSelection()!;
  if (!el.contains(sel.anchorNode)) {
    el.focus();
    if (savedRange && el.contains(savedRange.startContainer)) {
      sel.removeAllRanges();
      sel.addRange(savedRange);
    } else caretEnd(el);
  }
}

function updatePressed() {
  const sel = doc.getSelection();
  if (sel && sel.rangeCount && sel.anchorNode && eds.some((e) => e.kind !== "plain" && e.el.contains(sel.anchorNode))) {
    savedRange = sel.getRangeAt(0).cloneRange();
  }
  const root = selected()?.querySelector("bl-ui[data-part=bar]")?.shadowRoot;
  if (!root) return;
  // Pressed when the caret is inside that markup, not when text merely looks bold (a heading).
  const node = sel?.anchorNode;
  const inside = (tags: string[]) => {
    for (let n: Node | null = node ?? null; n && n.nodeType !== 9; n = n.parentNode) {
      const t = (n as Element).tagName;
      if (t && tags.includes(t)) return true;
      if ((n as HTMLElement).isContentEditable === false || (n as HTMLElement).contentEditable === "true") break;
    }
    return false;
  };
  const set = (cls: string, tags: string[]) => root.querySelector(cls)?.setAttribute("aria-pressed", String(inside(tags)));
  set(".ie-tool-b", ["STRONG", "B"]);
  set(".ie-tool-i", ["EM", "I"]);
  set(".ie-tool-list", ["UL"]);
  let cur = "p";
  for (let n: Node | null = node ?? null; n && n.nodeType !== 9; n = n.parentNode) {
    const t = (n as Element).tagName;
    if (t && ["P", "H2", "H3", "H4"].includes(t)) {
      cur = t.toLowerCase();
      break;
    }
    if ((n as HTMLElement).contentEditable === "true") break;
  }
  const st = root.querySelector<HTMLSelectElement>(".ie-style");
  if (st && st.value !== cur && root.activeElement !== st) st.value = cur;
  for (const r of root.querySelectorAll<HTMLElement>("[data-block]")) r.setAttribute("aria-pressed", String(r.dataset.block === cur));
}

function linkBox(): HTMLElement {
  const box = h(doc, "form", { class: "ie-linkbox", hidden: true });
  const input = h(doc, "input", { class: "inp", id: "ie-link-url", type: "text", inputmode: "url", autocomplete: "off", placeholder: "https://… or /a-page" }) as HTMLInputElement;
  const err = h(doc, "p", { class: "ie-linkbox-err", id: "ie-link-err", hidden: true });
  input.setAttribute("aria-describedby", "ie-link-err");
  box.append(
    h(doc, "label", { for: "ie-link-url", class: "ie-linkbox-label" }, "Link address"),
    input,
    h(doc, "button", { class: "btn btn-s btn-white", type: "submit" }, h(doc, "span", { class: "btn-label" }, "Apply")),
    button("btn btn-s btn-white btn-outline", "Remove link", h(doc, "span", { class: "btn-label" }, "Remove link"), () => {
      closeLink();
      format("unlink");
    }),
    button("btn btn-s btn-white btn-outline", "Cancel", h(doc, "span", { class: "btn-label" }, "Cancel"), () => closeLink()),
    err,
  );
  box.addEventListener("submit", (e) => {
    e.preventDefault();
    const url = input.value.trim();
    if (!/^(https?:\/\/.+|mailto:.+|tel:.+|\/(?!\/).*|#.*)$/i.test(url)) {
      err.textContent = "Start the address with https://, mailto:, tel: or / for a page on this site.";
      err.hidden = false;
      input.setAttribute("aria-invalid", "true");
      input.focus();
      return;
    }
    closeLink();
    format2("createLink", url);
  });
  box.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      e.preventDefault();
      closeLink();
    }
  });
  return box;
}

function format2(cmd: string, value: string) {
  const el = lastFormatted ?? eds.find((e) => e.kind === "formatted")?.el;
  if (!el) return;
  restore(el);
  doc.execCommand(cmd, false, value);
  touched = true;
  edited();
}

function linkRoot() {
  return selected()?.querySelector("bl-ui[data-part=bar]")?.shadowRoot ?? null;
}

function openLink() {
  updatePressed();
  const root = linkRoot();
  const box = root?.querySelector<HTMLFormElement>(".ie-linkbox");
  if (!box) return;
  const a = doc.getSelection()?.anchorNode?.parentElement?.closest("a");
  const input = box.querySelector("input")!;
  input.value = a?.getAttribute("href") ?? "";
  box.hidden = false;
  input.focus();
}

function closeLink() {
  const box = linkRoot()?.querySelector<HTMLFormElement>(".ie-linkbox");
  if (!box) return;
  box.hidden = true;
  const el = lastFormatted ?? eds.find((e) => e.kind === "formatted")?.el;
  if (el) restore(el);
}

// --- Moving, duplicating, deleting, adding --------------------------------------------------

function reorderDom() {
  const ws = wrappers();
  const last = ws[ws.length - 1];
  if (!last) return;
  let anchor: Node | null = last.nextSibling;
  while (anchor && anchor.nodeType === 1 && (anchor as HTMLElement).tagName === "BL-UI") anchor = anchor.nextSibling;
  const parent = last.parentNode!;
  for (const s of S.sections) {
    const w = wrapperOf(s.id);
    if (w) parent.insertBefore(w, anchor);
  }
}

export function move(id: string, by: number) {
  const i = S.sections.findIndex((s) => s.id === id);
  const j = i + by;
  if (i < 0 || j < 0 || j >= S.sections.length) {
    announce(by < 0 ? `${label(id)} is already first.` : `${label(id)} is already last.`);
    return;
  }
  sync();
  const [s] = S.sections.splice(i, 1);
  S.sections.splice(j, 0, s);
  reorderDom();
  redrawBar();
  drawAdd();
  edited();
  emit("sections");
  wrapperOf(id)?.scrollIntoView({ block: "nearest" });
  moved(`${label(id)} moved to ${j + 1} of ${S.sections.length}.`);
}

/** Drags the selected section by the grip in its bar. Nothing moves while dragging: the section
 *  dims in place and a 4px black line shows where it will land, on the page and in the rail's
 *  Sections list; on release it moves there (moveTo says so). Escape puts it back. Nothing
 *  glides, so there is no motion to reduce, and nothing covers the page. */
function dragSection(e: PointerEvent, id: string) {
  if (e.button !== 0) return;
  e.preventDefault();
  const grip = e.currentTarget as HTMLElement;
  grip.setPointerCapture(e.pointerId);
  const w = wrapperOf(id);
  if (!w) return;
  const from = S.sections.findIndex((s) => s.id === id);
  let y = e.clientY;
  let to = from;
  let raf = 0;
  w.setAttribute("data-bl-lift", "");
  doc.documentElement.setAttribute("data-bl-dragging", "");
  const others = S.sections.filter((s) => s.id !== id).map((s) => wrapperOf(s.id)).filter((x): x is HTMLElement => !!x);
  const rail = (sid: string) => document.querySelector<HTMLElement>(`#ie-rows li[data-section="${CSS.escape(sid)}"]`);
  const clear = () => {
    others.forEach((o) => o.removeAttribute("data-bl-drop"));
    document.querySelectorAll("#ie-rows .ie-drop-before, #ie-rows .ie-drop-after").forEach((n) => n.classList.remove("ie-drop-before", "ie-drop-after"));
  };
  const move = () => {
    let i = others.findIndex((o) => {
      const r = o.getBoundingClientRect();
      return y < r.top + r.height / 2;
    });
    if (i < 0) i = others.length;
    to = i;
    clear();
    const at = i < others.length ? others[i] : others[others.length - 1];
    const where = i < others.length ? "before" : "after";
    if (!at) return;
    at.setAttribute("data-bl-drop", where);
    rail(at.dataset.section!)?.classList.add(`ie-drop-${where}`);
  };
  // The admin page scrolls, not the frame: near its edges, scroll it and keep the pointer's place.
  const edge = () => {
    raf = 0;
    const at = frame.getBoundingClientRect().top + y;
    const v = at < 72 ? -12 : at > innerHeight - 72 ? 12 : 0;
    if (!v) return;
    const before = scrollY;
    scrollBy(0, v);
    y += scrollY - before;
    move();
    raf = requestAnimationFrame(edge);
  };
  const onMove = (ev: PointerEvent) => {
    y = ev.clientY;
    move();
    if (!raf) raf = requestAnimationFrame(edge);
  };
  const stop = (keep: boolean) => {
    grip.removeEventListener("pointermove", onMove);
    grip.removeEventListener("pointerup", up);
    grip.removeEventListener("pointercancel", cancel);
    doc.removeEventListener("keydown", key, true);
    document.removeEventListener("keydown", key, true);
    cancelAnimationFrame(raf);
    clear();
    w.removeAttribute("data-bl-lift");
    doc.documentElement.removeAttribute("data-bl-dragging");
    if (keep && to !== from) moveTo(id, to);
    else if (!keep) announce(`${label(id)} not moved.`);
  };
  const up = () => stop(true);
  const cancel = () => stop(false);
  const key = (ev: KeyboardEvent) => {
    if (ev.key !== "Escape") return;
    ev.preventDefault();
    ev.stopPropagation();
    stop(false);
  };
  grip.addEventListener("pointermove", onMove);
  grip.addEventListener("pointerup", up);
  grip.addEventListener("pointercancel", cancel);
  doc.addEventListener("keydown", key, true);
  document.addEventListener("keydown", key, true);
}

/** Moves a section to position `to` (the rail's drag and drop, and the canvas grip). */
export function moveTo(id: string, to: number) {
  const i = S.sections.findIndex((s) => s.id === id);
  if (i < 0 || to === i) return;
  sync();
  const [s] = S.sections.splice(i, 1);
  S.sections.splice(Math.min(to, S.sections.length), 0, s);
  reorderDom();
  redrawBar();
  drawAdd();
  edited();
  emit("sections");
  moved(`${label(id)} moved to ${S.sections.indexOf(s) + 1} of ${S.sections.length}.`);
}

/** Says a move, and shows it under the Sections list (the live region speaks it once). */
function moved(words: string) {
  announce(words);
  const line = document.getElementById("ie-moved");
  if (line) line.textContent = words;
}

function redrawBar() {
  const w = selected();
  if (!w || !S.selected) return;
  const old = w.querySelector(":scope > bl-ui[data-part=bar]");
  const focused = old?.shadowRoot?.activeElement?.getAttribute("aria-label");
  const fresh = bar(S.selected);
  if (old) old.replaceWith(fresh);
  if (focused) fresh.shadowRoot?.querySelector<HTMLElement>(`[aria-label="${CSS.escape(focused)}"]`)?.focus();
}

function placeholderWrapper(id: string): HTMLElement {
  const w = h(doc, "div", { "data-section": id });
  w.append(h(doc, "p", { "data-bl-new": true }, `Adding ${label(id)}…`));
  return w;
}

export function duplicate(id: string) {
  sync();
  const i = S.sections.findIndex((s) => s.id === id);
  if (i < 0) return;
  const copy = { id: uuid(), type: S.sections[i].type, values: structuredClone(S.sections[i].values) };
  S.sections.splice(i + 1, 0, copy);
  const w = wrapperOf(id)!;
  const nw = w.cloneNode(true) as HTMLElement;
  stripEditing(nw);
  nw.dataset.section = copy.id;
  delete nw.dataset.blSelected;
  nw.style.removeProperty("--bl-inset");
  w.after(nw);
  prepare(nw);
  S.rerender.add(copy.id);
  edited();
  emit("sections");
  select(copy.id, "wrapper");
  announce(`${label(id)} duplicated. The copy is selected.`);
}

export function remove(id: string) {
  const i = S.sections.findIndex((s) => s.id === id);
  if (i < 0) return;
  const name = label(id);
  const next = S.sections[i + 1]?.id ?? S.sections[i - 1]?.id ?? null;
  S.selected === id && (eds = []);
  if (S.selected === id) S.selected = null;
  S.sections.splice(i, 1);
  wrapperOf(id)?.remove();
  doc.querySelectorAll("bl-ui[data-part=add]").forEach((n) => n.remove());
  edited();
  emit("sections");
  emit("select", null);
  if (next) select(next, "wrapper");
  else drawAdd();
  announce(`${name} deleted.`);
}

export function add(type: string) {
  const t = data.types[type];
  const values: Values = {};
  for (const f of t?.fields ?? []) if (f.default !== undefined && f.default !== null) values[f.name] = structuredClone(f.default);
  const s = { id: uuid(), type, values };
  const at = S.selected ? S.sections.findIndex((x) => x.id === S.selected) + 1 : S.sections.length;
  S.sections.splice(at <= 0 ? S.sections.length : at, 0, s);
  const w = placeholderWrapper(s.id);
  const after = S.selected ? wrapperOf(S.selected) : wrappers().pop();
  if (after) after.after(w);
  else doc.querySelector("article")?.append(w);
  prepare(w);
  S.rerender.add(s.id);
  emit("sections");
  edited();
  select(s.id, "wrapper");
  announce(`${t?.label ?? "Section"} added after the selected section.`);
  // Drawn by the server, then editable.
  flush().then(() => {
    if (S.selected === s.id) {
      deselectQuiet();
      select(s.id, "edit");
    }
  });
}

/** Lets go of a section without drawing it again (it is about to be redrawn). */
function deselectQuiet() {
  const w = selected();
  if (w) {
    stripEditing(w);
    delete w.dataset.blSelected;
  }
  S.selected = null;
  eds = [];
}

// --- Server results -----------------------------------------------------------------------

/** Draws the selected section again as the server did, still selected. */
function redrawSelected(w: HTMLElement, id: string, markup: string) {
  w.innerHTML = markup;
  prepare(w);
  snapshot = w.innerHTML;
  before = JSON.stringify(valuesOf(id));
  touched = false;
  lastFormatted = null;
  eds = busy.has(id) ? [] : makeEditables(id, w);
  w.prepend(bar(id));
  drawFoot();
}

function applyHtml(html: Record<string, string>) {
  for (const [id, markup] of Object.entries(html)) {
    const w = wrapperOf(id);
    if (!w) continue;
    if (id === S.selected) {
      // Changed in the rail: the page shows it at once, and the rail keeps the focus.
      const away = document.activeElement !== frame;
      if (!dirty() && (away || pasted === id)) {
        redrawSelected(w, id, markup);
        if (!away) w.focus();
        pasted = null;
        continue;
      }
      // A just-added or duplicated section: draw it, then pick it up again.
      if (!w.querySelector("[data-bl-new]")) continue;
      deselectQuiet();
      w.innerHTML = markup;
      prepare(w);
      select(id, "none");
      continue;
    }
    w.innerHTML = markup;
    prepare(w);
    track(w);
  }
  drawMarks();
}

function applyChecks(c: Checks) {
  S.checks = c;
  drawMarks();
  drawFoot();
  if (S.selected) redrawBar();
  emit("checks", c);
}

// --- Tags on sections that are not selected (C16), busy bars (X05) -------------------------

function clearMarks(w: HTMLElement) {
  w.querySelectorAll(":scope > bl-ui[data-part=tag], :scope > bl-ui[data-part=busy]").forEach((n) => n.remove());
  delete w.dataset.blBusy;
}

export function drawMarks() {
  if (!doc) return;
  for (const w of wrappers()) {
    const id = w.dataset.section!;
    if (id === S.selected) continue;
    clearMarks(w);
    const who = busy.get(id);
    if (who) {
      const [host, root] = shadowHost("busy");
      root.append(h(doc, "div", { class: "ie-bar" }, icon(doc, "users"), h(doc, "span", { class: "ie-bar-name" }, label(id)), h(doc, "span", { class: "ie-bar-busy" }, `${who} is editing`)));
      w.dataset.blBusy = "";
      inset(w);
      w.prepend(host);
      continue;
    }
    const p = S.checks.items.find((x) => x.section === id);
    if (!p) continue;
    const [host, root] = shadowHost("tag");
    const fix = button("ie-tag-fix", `Fix: ${p.title}, in ${label(id)}`, "Fix", () => {
      if (p.level && fixHeading(id, p.level, p.target)) return;
      select(id, "none");
      selected()?.querySelector("bl-ui[data-part=foot]")?.shadowRoot?.querySelector<HTMLElement>("[tabindex='-1'], button, input")?.focus();
    });
    root.append(h(doc, "p", { class: "ie-tag" }, h(doc, "span", { class: "mark mark-triangle mark-red", "aria-hidden": "true" }), h(doc, "strong", {}, p.title), " ", fix));
    w.prepend(host);
  }
}

// --- The foot of the selected section: suggestion (C08), problem (C16) ----------------------

export const suggestionHooks = {
  accept: (_id: string) => {},
  dismiss: (_id: string, _reason: string) => {},
};

function drawFoot() {
  const w = selected();
  if (!w || !S.selected) return;
  w.querySelector(":scope > bl-ui[data-part=foot]")?.remove();
  const id = S.selected;
  const problems: Problem[] = S.checks.items.filter((p) => p.section === id);
  const sugg = S.suggestions.find((s) => s.section === id);
  if (!problems.length && !sugg) return;
  const [host, root] = shadowHost("foot");
  for (const p of problems) {
    root.append(
      h(doc, "div", { class: "ie-foot ie-foot-problem", tabindex: "-1" },
        h(doc, "span", { class: "mark mark-triangle mark-red", "aria-hidden": "true" }),
        h(doc, "div", {}, h(doc, "p", { class: "ie-foot-title" }, p.title), h(doc, "p", {}, p.message), p.fix ? h(doc, "p", { class: "ie-foot-fix" }, h(doc, "strong", {}, "Fix: "), p.fix) : null,
          p.level && eds.some((e) => e.kind === "formatted")
            ? button("btn btn-s ie-foot-do", `Make it a level ${p.level} heading`, h(doc, "span", { class: "btn-label" }, `Make it a level ${p.level} heading`), () => fixHeading(id, p.level!, p.target))
            : null)),
    );
  }
  if (sugg) {
    const text = h(doc, "p", { class: "ie-foot-says" }, h(doc, "strong", {}, sugg.by), ` ${sugg.says}`);
    const reasonBox = h(doc, "form", { class: "ie-dismiss", hidden: true });
    const reason = h(doc, "input", { class: "inp", id: "ie-dismiss-reason", type: "text", value: "Not needed" }) as HTMLInputElement;
    reasonBox.append(
      h(doc, "label", { for: "ie-dismiss-reason" }, `Why dismiss it? ${sugg.agent ? "The agent learns from this." : ""}`),
      reason,
      h(doc, "button", { class: "btn btn-s", type: "submit" }, h(doc, "span", { class: "btn-label" }, "Dismiss suggestion")),
    );
    reasonBox.addEventListener("submit", (e) => {
      e.preventDefault();
      suggestionHooks.dismiss(sugg.id, reason.value.trim() || "Not needed");
    });
    const dismiss = button("btn btn-s btn-outline", "Dismiss", h(doc, "span", { class: "btn-label" }, "Dismiss"), () => {
      reasonBox.hidden = false;
      dismiss.setAttribute("aria-expanded", "true");
      reason.focus();
      reason.select();
    });
    dismiss.setAttribute("aria-expanded", "false");
    const accept = button("btn btn-s", "Accept", h(doc, "span", { class: "btn-label" }, "Accept"), () => suggestionHooks.accept(sugg.id));
    root.append(
      h(doc, "div", { class: "ie-foot ie-foot-sugg", role: "group", "aria-label": `Suggestion from ${sugg.by}` },
        icon(doc, sugg.agent ? "bot" : "users"),
        text,
        h(doc, "div", { class: "ie-foot-actions" }, dismiss, accept),
        reasonBox),
    );
  }
  w.append(host);
}

export function dropSuggestion(sid: string) {
  const s = S.suggestions.find((x) => x.id === sid);
  S.suggestions = S.suggestions.filter((x) => x.id !== sid);
  if (!s) return;
  const w = wrapperOf(s.section);
  if (w && S.selected === s.section) {
    // Tracked marks off: removed words stay, suggested ones go.
    w.querySelectorAll("ins[data-bl-track]").forEach((n) => n.remove());
    w.querySelectorAll("del[data-bl-track]").forEach((n) => n.replaceWith(...n.childNodes));
    snapshot = snapshot.replace(/<ins data-bl-track="">[\s\S]*?<\/ins>/g, "").replace(/<del data-bl-track="">([\s\S]*?)<\/del>/g, "$1");
    drawFoot();
  }
  emit("sections");
}

// --- Add section (C06, rule 10) -------------------------------------------------------------

const SHOWN = 6;

function drawAdd() {
  if (!doc) return;
  doc.querySelectorAll("bl-ui[data-part=add]").forEach((n) => n.remove());
  if (!data.allowed.length) return;
  const after = selected() ?? wrappers().pop();
  if (!after) return;
  const [host, root] = shadowHost("add");
  const btn = h(doc, "button", { class: "btn btn-outline ie-add-btn", type: "button", "aria-expanded": "false", "aria-haspopup": "listbox" },
    icon(doc, "plus"), h(doc, "span", { class: "btn-label" }, "Add section"), icon(doc, "chevron-down"));
  // The menu lives in the admin page, over the canvas, so the iframe never clips it (C06).
  const D = document;
  D.querySelectorAll("#ie-add-pop").forEach((n) => n.remove());
  const pop = h(D, "div", { class: "ie-add-pop", id: "ie-add-pop", hidden: true, role: "group", "aria-label": "Add a section" });
  const q = h(D, "input", {
    class: "ie-add-q", id: "ie-add-q", type: "search", role: "combobox", "aria-expanded": "true", "aria-controls": "ie-add-list",
    "aria-autocomplete": "list", placeholder: "Find a section", autocomplete: "off",
  }) as HTMLInputElement;
  const list = h(D, "ul", { class: "ie-add-list", id: "ie-add-list", role: "listbox", "aria-label": "Section types" });
  const count = h(D, "span", { class: "ie-add-count" });
  const all = h(D, "button", { class: "ie-add-all", type: "button" }, "Show all");
  pop.append(
    h(D, "div", { class: "ie-add-search" }, icon(D, "search"), h(D, "label", { class: "sr-only", for: "ie-add-q" }, "Find a section"), q),
    list,
    h(D, "div", { class: "ie-add-foot" }, count, all),
  );
  let showAll = false;
  let active = 0;
  const matches = () => {
    const term = q.value.trim().toLowerCase();
    const found = data.allowed.filter((n) => {
      const t = data.types[n];
      return !term || `${t.label} ${t.description}`.toLowerCase().includes(term);
    });
    return { found, shown: showAll || term ? found : found.slice(0, SHOWN) };
  };
  const draw = () => {
    const { found, shown } = matches();
    active = Math.min(active, Math.max(0, shown.length - 1));
    list.replaceChildren(
      ...shown.map((n, i) => {
        const t = data.types[n];
        const li = h(D, "li", { class: "ie-add-opt", role: "option", id: `ie-opt-${n}`, "aria-selected": String(i === active) },
          icon(D, t.icon), h(D, "span", {}, h(D, "span", { class: "ie-add-name" }, t.label), h(D, "span", { class: "ie-add-desc" }, t.description)));
        li.addEventListener("mousedown", (e) => e.preventDefault());
        li.addEventListener("click", () => choose(n));
        return li;
      }),
    );
    if (!shown.length) list.append(h(D, "li", { class: "ie-add-none", role: "presentation" }, "No section type matches."));
    q.setAttribute("aria-activedescendant", shown[active] ? `ie-opt-${shown[active]}` : "");
    count.textContent = `${shown.length} of ${found.length}`;
    all.hidden = showAll || shown.length === found.length;
  };
  let closedAt = 0;
  const open = (yes: boolean) => {
    if (!yes && !pop.hidden) closedAt = Date.now();
    pop.hidden = !yes;
    btn.setAttribute("aria-expanded", String(yes));
    if (yes) {
      const r = btn.getBoundingClientRect();
      const paper = frame.parentElement!;
      const w = Math.min(380, paper.clientWidth - 16);
      const left = Math.min(Math.max(r.left + r.width / 2, w / 2 + 8), paper.clientWidth - w / 2 - 8);
      pop.style.top = `${r.bottom + 6}px`;
      pop.style.left = `${left}px`;
      q.value = "";
      active = 0;
      showAll = false;
      draw();
      q.focus();
    }
  };
  const choose = (n: string) => {
    open(false);
    add(n);
  };
  // A click on the button while open first closes the menu (focus leaves it): don't reopen.
  btn.addEventListener("click", () => Date.now() - closedAt > 300 && open(pop.hidden));
  all.addEventListener("click", () => {
    showAll = true;
    draw();
    q.focus();
  });
  q.addEventListener("input", () => {
    active = 0;
    draw();
  });
  q.addEventListener("keydown", (e) => {
    const { shown } = matches();
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      active = (active + (e.key === "ArrowDown" ? 1 : -1) + shown.length) % Math.max(1, shown.length);
      draw();
      D.getElementById(`ie-opt-${shown[active]}`)?.scrollIntoView({ block: "nearest" });
    } else if (e.key === "Enter") {
      e.preventDefault();
      if (shown[active]) choose(shown[active]);
    } else if (e.key === "Escape") {
      e.preventDefault();
      open(false);
      btn.focus();
    }
  });
  pop.addEventListener("focusout", (e) => {
    if (!pop.contains(e.relatedTarget as Node)) open(false);
  });
  frame.parentElement!.append(pop);
  root.append(h(doc, "div", { class: "ie-add" }, btn));
  after.after(host);
}

export function countProblemsIn(id: string) {
  return plural(S.checks.items.filter((p) => p.section === id).length, "problem", "problems");
}

export function scrollToSection(id: string) {
  wrapperOf(id)?.scrollIntoView({ block: "start", behavior: matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth" });
}

export function setBusy(map: Map<string, string>) {
  const changed = [...map].some(([k, v]) => busy.get(k) !== v) || [...busy.keys()].some((k) => !map.has(k));
  if (!changed) return;
  busy.clear();
  for (const [k, v] of map) busy.set(k, v);
  if (S.selected) {
    const id = S.selected;
    // Picks the section up again with or without editing, as presence now says.
    deselect();
    select(id, "none");
  }
  drawMarks();
}
