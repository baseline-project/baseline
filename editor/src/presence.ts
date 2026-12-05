// X05: two people, or a person and an agent, on one page. A heartbeat every 15 seconds says
// which section this editor has; the answer says who else is here and where. A section
// someone else has is shown with their name on its bar and can't be edited until they leave
// it, or you take it over (which tells them).

import { busy, deselect, select, setBusy, wrappers } from "./canvas";
import { announce, h, icon } from "./dom";
import { HEAD, S, data, label, type Other } from "./model";
import { busyNames } from "./rail";
import { notice, send, urls } from "./save";

const EVERY = 15_000;

function sectionOf(o: Other) {
  return o.section ?? null;
}

let last: Other[] = [];

function apply(others: Other[]) {
  last = others;
  const map = new Map<string, string>();
  for (const o of others) {
    const s = sectionOf(o);
    if (s) map.set(s, o.name);
  }
  busyNames.clear();
  for (const [k, v] of map) busyNames.set(k, v);
  setBusy(map);
  drawBanner();
}

function drawBanner() {
  const el = document.getElementById("ie-presence")!;
  const id = S.selected;
  const who = id ? busy.get(id) : undefined;
  if (!id || !who) {
    // Someone on the page but not in my section: a quiet line.
    const here = last.filter((o) => o.session !== data.session);
    if (!here.length) {
      el.hidden = true;
      return;
    }
    const o = here[0];
    const where = o.section ? ` ${label(o.section)}` : " this page";
    el.replaceChildren(
      h(document, "div", { class: "ie-presence-main" }, icon(document, o.kind === "agent" ? "bot" : "users"),
        h(document, "p", {}, h(document, "strong", {}, o.name), ` is ${o.section ? "editing" : "on"}${where}.${here.length > 1 ? ` ${here.length - 1} more here too.` : ""}`)),
    );
    el.classList.add("ie-presence-quiet");
    el.hidden = false;
    return;
  }
  el.classList.remove("ie-presence-quiet");
  const take = h(document, "button", { class: "btn btn-outline", type: "button" }, h(document, "span", { class: "btn-label" }, "Take over"));
  const other = h(document, "button", { class: "btn", type: "button" }, h(document, "span", { class: "btn-label" }, "Edit a different section"));
  take.addEventListener("click", async () => {
    try {
      await send("POST", urls.takeOver, { session: data.session, section: id === HEAD ? null : id });
      busy.delete(id);
      busyNames.delete(id);
      const keep = id;
      deselect();
      select(keep, "edit");
      el.hidden = true;
      announce(`You have ${label(keep)} now. ${who} has been told.`);
      beat();
    } catch {
      notice("Could not take over", "Try again in a moment.", false);
    }
  });
  other.addEventListener("click", () => {
    deselect();
    el.hidden = true;
    const next = wrappers().find((w) => !busy.has(w.dataset.section!));
    next?.focus();
  });
  el.replaceChildren(
    h(document, "div", { class: "ie-presence-main" }, icon(document, "users"),
      h(document, "div", {},
        h(document, "p", { class: "ie-presence-title" }, h(document, "strong", {}, who), ` is editing ${label(id)} on this page.`),
        h(document, "p", { class: "ie-presence-sub" }, "You can edit any other section. Taking over ends their edit and tells them."))),
    h(document, "div", { class: "ie-presence-actions" }, take, other),
  );
  el.hidden = false;
  announce(`${who} is editing ${label(id)}. You can edit any other section, or take over.`);
}

let timer = 0;
let lastSent: string | null | undefined;

export async function beat() {
  clearTimeout(timer);
  const section = S.selected && S.selected !== HEAD ? S.selected : null;
  lastSent = section;
  try {
    const res = await send("POST", urls.presence, { session: data.session, section });
    if (res.taken_over_by && S.selected) {
      const name = label(S.selected);
      deselect();
      notice(`${res.taken_over_by} took over ${name}`, "Your changes so far are saved. You can edit any other section.", false);
    }
    apply(res.others || []);
  } catch {
    /* offline: the save status already says so */
  }
  timer = window.setTimeout(beat, document.hidden ? EVERY * 4 : EVERY);
}

export function init() {
  apply(data.presence);
  beat();
  // Tell the others promptly when this editor picks up or puts down a section.
  document.addEventListener("ie-select", () => {
    const now = S.selected && S.selected !== HEAD ? S.selected : null;
    if (now !== lastSent) beat();
    drawBanner();
  });
  addEventListener("pagehide", () => {
    send("POST", urls.presence, { session: data.session, gone: true }, true).catch(() => {});
  });
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) beat();
  });
}
