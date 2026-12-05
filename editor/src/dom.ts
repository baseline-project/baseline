// Small DOM helpers. Elements are made in the document they will live in (the admin page or
// the canvas iframe), so `h` takes that document.

import { data } from "./model";

type Attrs = Record<string, string | boolean | number | null | undefined>;
type Child = Node | string | null | undefined | false;

export function h(doc: Document, tag: string, attrs: Attrs = {}, ...children: Child[]): HTMLElement {
  const el = doc.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === false || v === null || v === undefined) continue;
    el.setAttribute(k, v === true ? "" : String(v));
  }
  for (const c of children) {
    if (c === null || c === undefined || c === false) continue;
    el.append(typeof c === "string" ? doc.createTextNode(c) : c);
  }
  return el;
}

/** A Lucide icon (decorative) from the set the page was given. */
export function icon(doc: Document, name: string): Node {
  const t = doc.createElement("template");
  t.innerHTML = data.icons[name] ?? "";
  return t.content.firstElementChild ?? doc.createTextNode("");
}

const live = () => document.getElementById("ie-live")!;
const alertEl = () => document.getElementById("ie-alert")!;
let lastPolite = "";

/** Polite announcement (saves, selection changes). Repeats are re-announced. */
export function announce(msg: string) {
  const el = live();
  el.textContent = msg === lastPolite ? msg + " " : msg;
  lastPolite = el.textContent;
}

/** Assertive announcement (failures). */
export function shout(msg: string) {
  alertEl().textContent = "";
  setTimeout(() => (alertEl().textContent = msg), 30);
}

/** Roving tabindex across `items` (a toolbar, a tab list). */
export function roving(container: HTMLElement, selector: string, vertical = false) {
  const items = () => [...container.querySelectorAll<HTMLElement>(selector)].filter((b) => !b.hidden && !b.closest("[hidden]"));
  const sync = (cur?: HTMLElement) => {
    const list = items();
    const active = cur && list.includes(cur) ? cur : list.find((b) => b.tabIndex === 0) ?? list[0];
    for (const b of list) b.tabIndex = b === active ? 0 : -1;
  };
  sync();
  container.addEventListener("focusin", (e) => sync(e.target as HTMLElement));
  container.addEventListener("keydown", (e) => {
    const keys = vertical ? ["ArrowUp", "ArrowDown"] : ["ArrowLeft", "ArrowRight"];
    const list = items();
    const i = list.indexOf(e.target as HTMLElement);
    if (i < 0) return;
    let next = -1;
    if (e.key === keys[0]) next = (i - 1 + list.length) % list.length;
    else if (e.key === keys[1]) next = (i + 1) % list.length;
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = list.length - 1;
    if (next < 0) return;
    e.preventDefault();
    sync(list[next]);
    list[next].focus();
  });
  return sync;
}

/** "2:14 PM" in the editor's own time zone. */
export function clock(d: Date): string {
  return d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
}

export function plural(n: number, one: string, many: string) {
  return `${n} ${n === 1 ? one : many}`;
}
