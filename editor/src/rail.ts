// The rail: Sections (drag to reorder), section settings (C07: only what does not sit on the
// page), accessibility checks, and the strip under the band (C16). On a phone the rail's
// panels are tabs at the foot of the screen.

import { events, moveTo, scrollToSection, select, wrapperOf } from "./canvas";
import { announce, h, icon, plural } from "./dom";
import { paragraphs, unparagraph } from "./format";
import { HEAD, S, data, fieldsOf, label, section, typeOf, type Checks, type Field, type Values } from "./model";
import { edited, flush, leave } from "./save";
import { lines, tableNote } from "./table";

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;

/** Fields edited on the page itself, per section type; everything else is a setting. */
const INLINE: Record<string, string[]> = {
  page_head: ["title", "summary"],
  text: ["body"],
  steps: ["heading", "steps"],
  callout: ["heading", "message"],
  image: ["caption"],
  contact: ["heading", "name", "address", "email", "phone", "hours"],
  related_links: ["heading"],
  listing: ["heading"],
  table: ["heading", "intro", "note"],
  disclosure: ["heading", "body"],
  search_box: ["heading"],
  details: ["heading"],
};

function settingFields(id: string): Field[] {
  const type = typeOf(id);
  const inline = INLINE[type] ?? ["heading"];
  return fieldsOf(id).filter((f) => {
    if (inline.includes(f.name)) return false;
    if (type === "page_head") return false; // the item's other fields are page settings (C10)
    if (type === "listing") return listingField(id, f.name);
    // Site-built sections: single text and formatted fields are edited on the page.
    if (!(type in INLINE) && !f.many && (f.kind === "text" || f.kind === "formatted")) return !wrapperOf(id)?.querySelector(`.field-${CSS.escape(f.name)}`);
    return true;
  });
}

/** The one content type a Listing section lists: whether it has a date, and its fields with a set of values. */
function listed(id: string) {
  const v = section(id)?.values ?? {};
  const named = String(v.listing ?? "").trim();
  return data.listable.types[(named ? data.listable.listings[named] : String(v.content_type ?? "").trim()) ?? ""];
}

/** Whether a setting of a Listing section is a choice there is, for what it lists and how. */
function listingField(id: string, name: string): boolean {
  const of = listed(id);
  const calendar = !!of?.calendar && section(id)?.values.display === "calendar";
  if (name === "display") return !!of?.calendar;
  if (name === "filter") return !!of?.filters.length && !calendar;
  if (name === "first_only") return !calendar;
  return true;
}

// --- Sections ---------------------------------------------------------------------------------

function rowNote(id: string): [string, boolean] {
  const p = S.checks.items.find((x) => x.section === id);
  if (p) return [p.title, true];
  const sug = S.suggestions.filter((x) => x.section === id).length;
  if (sug) return [plural(sug, "suggestion", "suggestions"), false];
  const v: Values = id === HEAD ? S.values : section(id)?.values ?? {};
  switch (typeOf(id)) {
    case "page_head":
      return ["Title, summary", false];
    case "text": {
      const n = (String(v.body ?? "").match(/<p>/g) || []).length;
      return [n ? plural(n, "paragraph", "paragraphs") : "Empty", false];
    }
    case "steps":
      return [plural((v.steps as unknown[] | undefined)?.length ?? 0, "step", "steps"), false];
    case "related_links":
      return [plural((v.links as unknown[] | undefined)?.length ?? 0, "link", "links"), false];
    case "contact":
      return [String(v.name ?? ""), false];
    case "table":
      return [tableNote(v.rows), false];
    case "disclosure":
      return [String(v.heading ?? ""), false];
    case "search_box":
      return [String(v.label || "Search this site"), false];
    default:
      return [data.types[typeOf(id)]?.description ?? "", false];
  }
}

let dragging: string | null = null;

function drawRows() {
  const ol = $("ie-rows");
  const ids = [...(document.querySelector('[data-section="head"]') || wrapperOf(HEAD) ? [HEAD] : []), ...S.sections.map((s) => s.id)];
  ol.replaceChildren(
    ...ids.map((id) => {
      const [note, problem] = rowNote(id);
      const movable = id !== HEAD;
      const li = h(document, "li", { class: "ie-row", "data-section": id, draggable: movable ? "true" : null, "aria-current": S.selected === id ? "true" : null });
      const busyName = busyNames.get(id);
      const name = h(document, "button", { class: "ie-row-name", type: "button" }, label(id));
      name.addEventListener("click", () => {
        select(id, "wrapper");
        scrollToSection(id);
        if (matchMedia("(width < 48rem)").matches) tab("page");
      });
      li.append(
        h(document, "span", { class: "ie-grip", "aria-hidden": "true" }, movable ? icon(document, "grip-vertical") : ""),
        name,
        h(document, "span", { class: `ie-row-note${problem ? " ie-row-problem" : ""}${busyName ? " ie-row-busy" : ""}` },
          problem ? h(document, "span", { class: "mark mark-triangle mark-red", "aria-hidden": "true" }) : null,
          busyName ? `${busyName} editing` : note),
      );
      if (movable) {
        li.addEventListener("dragstart", (e) => {
          dragging = id;
          li.classList.add("ie-dragging");
          e.dataTransfer!.effectAllowed = "move";
          e.dataTransfer!.setData("text/plain", id);
        });
        li.addEventListener("dragend", () => {
          dragging = null;
          li.classList.remove("ie-dragging");
          ol.querySelectorAll(".ie-drop-before,.ie-drop-after").forEach((n) => n.classList.remove("ie-drop-before", "ie-drop-after"));
        });
      }
      li.addEventListener("dragover", (e) => {
        if (!dragging || id === HEAD) return;
        e.preventDefault();
        const r = li.getBoundingClientRect();
        const after = e.clientY > r.top + r.height / 2;
        li.classList.toggle("ie-drop-after", after);
        li.classList.toggle("ie-drop-before", !after);
      });
      li.addEventListener("dragleave", () => li.classList.remove("ie-drop-before", "ie-drop-after"));
      li.addEventListener("drop", (e) => {
        e.preventDefault();
        const from = dragging;
        if (!from || from === id) return;
        const after = li.classList.contains("ie-drop-after");
        const target = S.sections.findIndex((s) => s.id === id);
        const fromIdx = S.sections.findIndex((s) => s.id === from);
        let to = after ? target + 1 : target;
        if (fromIdx < to) to -= 1;
        moveTo(from, to);
      });
      return li;
    }),
  );
}

export const busyNames = new Map<string, string>();

// --- Section settings (C07) ---------------------------------------------------------------------

function drawSettings(id: string | null) {
  const panel = $("ie-p-settings");
  const list = $("ie-p-sections");
  const fields = id ? settingFields(id) : [];
  if (!id || !fields.length) {
    panel.hidden = true;
    list.hidden = false;
    return;
  }
  $("ie-settings-h").textContent = `${label(id)} section settings`;
  const body = $("ie-settings-body");
  body.replaceChildren(...fields.map((f) => control(id, f)));
  panel.hidden = false;
  list.hidden = true;
}

function setValue(id: string, name: string, v: unknown) {
  const vals = section(id)?.values;
  if (!vals) return;
  const names = () => settingFields(id).map((f) => f.name).join();
  const had = names();
  if (v === "" || v === null || v === undefined || (Array.isArray(v) && !v.length)) delete vals[name];
  else vals[name] = v;
  // What a Listing section lists and shows decides its other settings. When some come or go, the
  // focus stays where the person left it.
  if (typeOf(id) === "listing" && names() !== had) {
    requestAnimationFrame(() => {
      const at = document.activeElement?.id;
      drawSettings(id);
      if (at) document.getElementById(at)?.focus();
    });
  }
  S.rerender.add(id);
  edited();
  drawRows();
}

function control(id: string, f: Field): HTMLElement {
  const v = section(id)?.values[f.name];
  const fid = `ie-f-${f.name}`;
  const wrap = h(document, "div", { class: "fld ie-field" });
  const help = f.help || (f.required ? "Required." : "");
  const lbl = h(document, "label", { class: "lbl-text", for: fid }, f.label);
  const helpEl = help ? h(document, "p", { class: "help", id: `${fid}-help` }, help) : null;
  const described = help ? `${fid}-help` : null;
  const input = (type: string, value: string, extra: Record<string, string> = {}) => {
    const el = h(document, "input", { class: "inp", id: fid, type, value, "aria-describedby": described, ...extra }) as HTMLInputElement;
    el.addEventListener("change", () => setValue(id, f.name, type === "number" ? (el.value === "" ? null : Number(el.value)) : el.value.trim()));
    return el;
  };
  // One of the listed type's own fields.
  const by = typeOf(id) === "listing" && f.name === "filter";
  switch (by ? "list" : f.kind) {
    case "list": {
      const sel = h(document, "select", { class: "sel", id: fid, "aria-describedby": described }) as HTMLSelectElement;
      // A listing left as it is shows as a list.
      const showAs = typeOf(id) === "listing" && f.name === "display";
      if (!f.required) sel.append(h(document, "option", { value: "" }, showAs ? "List" : "None"));
      for (const [val, text] of (by ? (listed(id)?.filters ?? []) : (f.options ?? [])).filter(([o]) => !showAs || o !== "list")) sel.append(h(document, "option", { value: val, selected: v === val }, text));
      sel.addEventListener("change", () => setValue(id, f.name, sel.value));
      wrap.append(lbl, helpEl ?? "", sel);
      return wrap;
    }
    case "boolean": {
      const cb = h(document, "input", { class: "checkbox", type: "checkbox", id: fid, checked: v === true, "aria-describedby": described }) as HTMLInputElement;
      cb.addEventListener("change", () => setValue(id, f.name, cb.checked));
      wrap.classList.add("ie-check-field");
      wrap.append(cb, lbl, helpEl ?? "");
      return wrap;
    }
    case "number":
      wrap.append(lbl, helpEl ?? "", input("number", v === undefined || v === null ? "" : String(v), { inputmode: "decimal" }));
      return wrap;
    case "email":
      wrap.append(lbl, helpEl ?? "", input("email", String(v ?? ""), { autocomplete: "off" }));
      return wrap;
    case "date":
      wrap.append(lbl, helpEl ?? "", input("date", String(v ?? "").slice(0, 10)));
      return wrap;
    case "link":
      return links(id, f, wrap);
    case "media":
      return mediaCard(id, f, wrap);
    case "formatted": {
      // Never markup: paragraphs with a blank line between, in a box that grows.
      const ta = h(document, "textarea", { class: "area ie-grow", id: fid, rows: "4", "aria-describedby": described }) as HTMLTextAreaElement;
      ta.value = unparagraph(String(v ?? ""));
      ta.addEventListener("input", () => grow(ta));
      ta.addEventListener("change", () => setValue(id, f.name, paragraphs(ta.value)));
      wrap.append(lbl, helpEl ?? "", ta);
      requestAnimationFrame(() => grow(ta));
      return wrap;
    }
    default: {
      if (typeOf(id) === "table" && f.name === "rows") return tableRows(id, f, wrap);
      if (f.many) {
        const ta = h(document, "textarea", { class: "area ie-grow", id: fid, rows: "3", "aria-describedby": `${fid}-many` }) as HTMLTextAreaElement;
        ta.value = ((v as string[] | undefined) ?? []).join("\n");
        ta.addEventListener("input", () => grow(ta));
        ta.addEventListener("change", () => setValue(id, f.name, ta.value.split("\n").map((x) => x.trim()).filter(Boolean)));
        wrap.append(lbl, h(document, "p", { class: "help", id: `${fid}-many` }, help || "One per line."), ta);
        return wrap;
      }
      wrap.append(lbl, helpEl ?? "", input("text", String(v ?? "")));
      return wrap;
    }
  }
}

/** A table's rows: a box to paste them into, and what they come to. The page draws the table
 *  again as it changes, so what was pasted can be seen at once. */
function tableRows(id: string, f: Field, wrap: HTMLElement): HTMLElement {
  const fid = `ie-f-${f.name}`;
  const v = section(id)?.values[f.name];
  const ta = h(document, "textarea", { class: "area ie-grow", id: fid, rows: "6", spellcheck: "false", "aria-describedby": `${fid}-help ${fid}-note` }) as HTMLTextAreaElement;
  ta.value = Array.isArray(v) ? v.join("\n") : String(v ?? "");
  const note = h(document, "p", { class: "help", id: `${fid}-note`, "aria-live": "polite" }, tableNote(v));
  ta.addEventListener("input", () => {
    grow(ta);
    setValue(id, f.name, lines(ta.value));
    const words = tableNote(lines(ta.value));
    if (note.textContent !== words) note.textContent = words;
  });
  wrap.append(h(document, "label", { class: "lbl-text", for: fid }, f.label), h(document, "p", { class: "help", id: `${fid}-help` }, f.help), ta, note);
  requestAnimationFrame(() => grow(ta));
  return wrap;
}

/** The media picker (M06), coming back to this editor with the chosen file. */
function pickerHref(field: string, imagesOnly: boolean) {
  const back = `/admin/content/${data.item.id}/edit`;
  return `/admin/media/picker?return_to=${encodeURIComponent(back)}&field=${encodeURIComponent(field)}${imagesOnly ? "&kind=image" : ""}`;
}

/** A chosen file: thumbnail, name, alt text, Change and Remove. Never its id. */
function mediaCard(id: string, f: Field, wrap: HTMLElement): HTMLElement {
  const v = String(section(id)?.values[f.name] ?? "");
  const m = v ? data.media[v] : undefined;
  const images = f.name.includes("image") || typeOf(id) === "image";
  const fs = h(document, "fieldset", { class: "ed-media" }, h(document, "legend", { class: "lbl-text" }, f.label));
  const go = (e: Event) => {
    e.preventDefault();
    leave(pickerHref(`${id}.${f.name}`, images));
  };
  if (!v) {
    const choose = h(document, "a", { class: "btn btn-s btn-outline", href: pickerHref(`${id}.${f.name}`, images) }, icon(document, "image"), h(document, "span", { class: "btn-label" }, images ? "Choose an image" : "Choose a file"));
    choose.addEventListener("click", go);
    fs.append(h(document, "div", { class: "media-card media-empty" }, h(document, "span", { class: "media-thumb" }, icon(document, "image")), h(document, "p", { class: "media-name" }, images ? "No image chosen yet" : "No file chosen yet")), choose);
  } else {
    const thumb = h(document, "span", { class: "media-thumb" }, m?.thumb ? h(document, "img", { src: m.thumb, alt: "", width: "96", height: "72" }) : icon(document, "image"));
    const alt = !m
      ? h(document, "p", { class: "media-alt" }, "This file was deleted.")
      : m.decorative
        ? h(document, "p", { class: "media-alt" }, "Decorative: no description needed")
        : m.alt.trim()
          ? h(document, "p", { class: "media-alt" }, `Alt text: ${m.alt}`)
          : h(document, "p", { class: "media-alt media-no-alt" }, h(document, "span", { class: "mark mark-triangle mark-red", "aria-hidden": "true" }), "No alt text");
    const change = h(document, "a", { class: "btn btn-s btn-outline", href: pickerHref(`${id}.${f.name}`, images) }, h(document, "span", { class: "btn-label" }, "Change", h(document, "span", { class: "sr-only" }, ` ${f.label}`)));
    change.addEventListener("click", go);
    const rm = h(document, "button", { class: "btn btn-s btn-outline btn-danger", type: "button" }, h(document, "span", { class: "btn-label" }, "Remove", h(document, "span", { class: "sr-only" }, ` ${f.label}`)));
    rm.addEventListener("click", () => {
      setValue(id, f.name, null);
      drawSettings(id);
      announce(`${f.label} removed.`);
      document.querySelector<HTMLElement>("#ie-settings-body .ed-media a")?.focus();
    });
    fs.append(
      h(document, "div", { class: "media-card" }, thumb,
        h(document, "div", { class: "media-meta" }, h(document, "p", { class: "media-name" }, m?.name ?? "Missing file"), alt,
          h(document, "div", { class: "media-actions" }, change, rm))),
    );
  }
  if (f.help) fs.append(h(document, "p", { class: "help" }, f.help));
  wrap.append(fs);
  return wrap;
}

/** Back from the picker: `?pick=<section id>.<field>&media=<id>` fills the field. */
export function applyPick() {
  const p = data.pick;
  if (!p) return;
  const [field, media] = p;
  history.replaceState(null, "", location.pathname);
  const dot = field.lastIndexOf(".");
  const [sid, name] = [field.slice(0, dot), field.slice(dot + 1)];
  const sec = section(sid);
  if (!sec) return;
  sec.values[name] = media;
  S.rerender.add(sid);
  edited();
  flush().then(() => {
    select(sid, "wrapper");
    scrollToSection(sid);
    announce(`${data.media[media]?.name ?? "The file"} chosen for ${label(sid)}.`);
  });
}

function grow(ta: HTMLTextAreaElement) {
  ta.style.height = "auto";
  ta.style.height = ta.scrollHeight + 4 + "px";
}

/** Links: address and words for each, add and remove. */
function links(id: string, f: Field, wrap: HTMLElement): HTMLElement {
  type Link = { url: string; title?: string };
  const read = (): Link[] => {
    const v = section(id)?.values[f.name];
    if (!v) return [];
    return (Array.isArray(v) ? v : [v]) as Link[];
  };
  // Rows typed into but not saved yet (a link needs an address before it is a value).
  let rowsShown = Math.max(1, read().length);
  const fs = h(document, "fieldset", { class: "ie-links-set" }, h(document, "legend", { class: "lbl-text" }, f.label));
  if (f.help) fs.append(h(document, "p", { class: "help" }, f.help));
  const rows = h(document, "div", { class: "ie-link-rows" });
  const collect = () =>
    [...rows.querySelectorAll<HTMLElement>(".ie-link-row")]
      .map((r) => {
        const [url, title] = [...r.querySelectorAll<HTMLInputElement>("input")];
        const l: Link = { url: url.value.trim() };
        if (title.value.trim()) l.title = title.value.trim();
        return l;
      })
      .filter((l) => l.url);
  const write = () => {
    const list = collect();
    setValue(id, f.name, f.many ? list : list[0] ?? null);
  };
  const draw = (focus?: number) => {
    const list = read();
    rows.replaceChildren(
      ...Array.from({ length: f.many ? rowsShown : 1 }, (_, i) => {
        const l = list[i] ?? { url: "" };
        const n = i + 1;
        const url = h(document, "input", { class: "inp", id: `ie-l-${f.name}-${n}-url`, type: "text", inputmode: "url", value: l.url ?? "", placeholder: "https://… or /a-page" }) as HTMLInputElement;
        const title = h(document, "input", { class: "inp", id: `ie-l-${f.name}-${n}-title`, type: "text", value: l.title ?? "" }) as HTMLInputElement;
        url.addEventListener("change", write);
        title.addEventListener("change", write);
        const row = h(document, "div", { class: "ie-link-row" },
          h(document, "label", { class: "ie-lbl-s", for: url.id }, f.many ? `Link ${n} address` : "Address"), url,
          h(document, "label", { class: "ie-lbl-s", for: title.id }, f.many ? `Link ${n} words` : "Words"), title);
        if (f.many) {
          const rm = h(document, "button", { class: "btn btn-s btn-outline", type: "button" }, h(document, "span", { class: "btn-label" }, `Remove link ${n}`));
          rm.addEventListener("click", () => {
            row.remove();
            rowsShown = Math.max(1, rowsShown - 1);
            write();
            draw();
            announce(`Link ${n} removed.`);
          });
          row.append(rm);
        }
        return row;
      }),
    );
    if (focus) rows.querySelector<HTMLInputElement>(`#ie-l-${f.name}-${focus}-url`)?.focus();
  };
  draw();
  fs.append(rows);
  if (f.many) {
    const more = h(document, "button", { class: "btn btn-s btn-outline", type: "button" }, icon(document, "plus"), h(document, "span", { class: "btn-label" }, "Add a link"));
    more.addEventListener("click", () => {
      rowsShown = Math.max(rowsShown, read().length) + 1;
      draw(rowsShown);
    });
    fs.append(more);
  }
  wrap.append(fs);
  return wrap;
}

// --- Checks: the strip under the band, the rail list, the send button -------------------------

export function drawChecks(c: Checks) {
  const n = c.count;
  const strip = $("ie-strip");
  strip.hidden = n === 0;
  $("ie-strip-text").textContent = `${n} accessibility ${n === 1 ? "problem" : "problems"} on this page`;
  $("ie-strip-links").replaceChildren(
    ...c.items.map((p) => {
      const a = h(document, "a", { href: `#s-${p.section}`, "data-section": p.section }, p.label);
      return h(document, "li", {}, a);
    }),
  );
  $("ie-strip-hint").textContent = n === 1 ? "Fix it to send for review." : n === 2 ? "Fix both to send for review." : "Fix them all to send for review.";
  $("ie-checks").replaceChildren(
    ...c.rail.map((r) =>
      h(document, "li", { class: "ie-check" },
        h(document, "span", { class: `mark ${r.passed ? "mark-circle mark-green" : "mark-triangle mark-red"}`, "aria-hidden": "true" }),
        h(document, "span", {},
          h(document, "span", { class: `ie-check-title${r.passed ? "" : " ie-failed"}` }, r.title, h(document, "span", { class: "sr-only" }, r.passed ? ": passed" : ": problem")),
          h(document, "span", { class: "ie-check-note" }, r.note)),
      ),
    ),
  );
  const tabEl = $("ie-tab-settings");
  tabEl.textContent = n ? `Checks ${n}` : "Settings";
  drawSend();
  drawRows();
  if (lastCount !== n) {
    if (lastCount >= 0) announce(n ? `${plural(n, "accessibility problem", "accessibility problems")} on this page.` : "No accessibility problems. You can send the page for review.");
    lastCount = n;
  }
}

let lastCount = -1;

export function drawSend() {
  const b = document.getElementById("ie-send");
  if (!b) return;
  if (!S.canSubmit) {
    b.hidden = true;
    return;
  }
  const n = S.checks.count;
  const lab = b.querySelector(".btn-label")!;
  if (n) {
    b.classList.add("ie-send-blocked");
    b.setAttribute("aria-disabled", "true");
    b.setAttribute("aria-describedby", "ie-strip-h");
    lab.replaceChildren(
      h(document, "span", { class: "hide-m-any" }, `Send for review: fix ${n} first`),
      h(document, "span", { class: "show-m-only" }, `Fix ${n} to send`),
    );
  } else {
    b.classList.remove("ie-send-blocked");
    b.removeAttribute("aria-disabled");
    b.removeAttribute("aria-describedby");
    lab.textContent = "Send for review";
  }
}

// --- Phone tabs -----------------------------------------------------------------------------------

export function tab(name: string) {
  document.body.dataset.tab = name;
  for (const a of document.querySelectorAll<HTMLAnchorElement>("#ie-tabs a")) {
    if (a.dataset.tab === name) a.setAttribute("aria-current", "page");
    else a.removeAttribute("aria-current");
  }
}

// --- Wiring ---------------------------------------------------------------------------------------

export function init() {
  drawRows();
  lastCount = S.checks.count;
  drawChecks(S.checks);
  events.addEventListener("select", (e) => {
    const id = (e as CustomEvent).detail as string | null;
    drawRows();
    drawSettings(id);
  });
  events.addEventListener("sections", () => drawRows());
  events.addEventListener("checks", (e) => drawChecks((e as CustomEvent).detail));
  $("ie-settings-back").addEventListener("click", () => {
    $("ie-p-settings").hidden = true;
    $("ie-p-sections").hidden = false;
    $("ie-sections-h").focus?.();
  });
  $("ie-strip-links").addEventListener("click", (e) => {
    const a = (e.target as Element).closest<HTMLAnchorElement>("a[data-section]");
    if (!a) return;
    e.preventDefault();
    const id = a.dataset.section!;
    select(id, "none");
    scrollToSection(id);
    tab("page");
    wrapperOf(id)?.focus();
  });
  for (const a of document.querySelectorAll<HTMLAnchorElement>("#ie-tabs a")) {
    a.addEventListener("click", (e) => {
      e.preventDefault();
      tab(a.dataset.tab!);
      const target = document.querySelector<HTMLElement>(`.ie-panel[data-tab="${a.dataset.tab}"]:not([hidden]) .panel-title`);
      target?.setAttribute("tabindex", "-1");
      (target ?? $("ie-main")).focus();
    });
  }
}
