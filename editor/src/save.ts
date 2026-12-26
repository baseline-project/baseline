// Autosave (X06): after a short pause and when a section is left, into the session's working
// copy. Offline and failed saves keep the page on this device (localStorage) and retry; a
// conflict stops and says who changed what. Leaving the page, Send for review, Preview and
// "Edit as a form" end the session, which makes it one revision.

import { announce, clock, h, shout } from "./dom";
import { HEAD, S, changed, data, dirty, type Checks, type Section, type Values } from "./model";

export const urls = {
  save: `/admin/content/${data.item.id}/edit/save`,
  commit: `/admin/content/${data.item.id}/edit/commit`,
  submit: `/admin/content/${data.item.id}/edit/submit`,
  presence: `/admin/content/${data.item.id}/edit/presence`,
  takeOver: `/admin/content/${data.item.id}/edit/take-over`,
  accept: (sid: string) => `/admin/content/${data.item.id}/edit/suggestions/${sid}/accept`,
  dismiss: (sid: string) => `/api/v1/suggestions/${sid}/dismiss`,
};

export interface ProblemJson {
  type: string;
  title: string;
  detail?: string;
  errors?: { path: string; message: string }[];
}

export class HttpError extends Error {
  constructor(public status: number, public problem: ProblemJson) {
    super(problem.title);
  }
}

export async function send(method: string, url: string, body?: unknown, keepalive = false): Promise<any> {
  const res = await fetch(url, {
    method,
    headers: { "content-type": "application/json", accept: "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    credentials: "same-origin",
    keepalive,
  });
  const text = await res.text();
  const json = text ? JSON.parse(text) : {};
  if (!res.ok) throw new HttpError(res.status, json);
  return json;
}

/** Hooks the rest of the editor sets: canvas reads its DOM into the model, applies results. */
export const hooks = {
  sync: () => {},
  applyChecks: (_c: Checks) => {},
  applyHtml: (_html: Record<string, string>) => {},
};

// --- The band's saved state -----------------------------------------------------------------

type State = "idle" | "saving" | "saved" | "failed" | "offline" | "conflict";
let state: State = "idle";
let savedAt: Date | null = null;

function drawState(msg?: string) {
  const el = document.getElementById("ie-state")!;
  const text = el.querySelector(".ie-state-text")!;
  el.querySelector(".ie-retry")?.remove();
  el.dataset.state = state;
  const words: Record<State, string> = {
    idle: S.statusLabel,
    saving: `${S.statusLabel}, saving…`,
    saved: `${S.statusLabel}, saved ${savedAt ? clock(savedAt) : ""}`,
    failed: "Could not save: your changes are kept on this device.",
    offline: "You are offline. Changes save when you are back.",
    conflict: msg || "Could not save.",
  };
  // A phone has room for a word or two (C05-C08_375: "Draft", "Newer draft"); the full words stay for screen readers.
  const short: Record<State, string> = {
    idle: S.statusShort,
    saving: S.statusShort,
    saved: S.statusShort,
    failed: "Not saved",
    offline: "Offline",
    conflict: "Not saved",
  };
  text.replaceChildren(
    h(document, "span", { class: "ie-state-long" }, words[state]),
    h(document, "span", { class: "ie-state-short", "aria-hidden": "true" }, short[state]),
  );
  if (state === "failed") {
    const b = h(document, "button", { class: "ie-retry", type: "button" }, "Try again");
    b.addEventListener("click", () => flush());
    el.append(b);
  }
}

function set(s: State, msg?: string) {
  const was = state;
  state = s;
  drawState(msg);
  if (s === was) return;
  if (s === "failed") shout("Could not save. Your changes are kept on this device.");
  if (s === "offline") shout("You are offline. You can keep editing; changes save when you are back.");
  if (s === "saved" && (was === "failed" || was === "offline")) announce("Back online. All changes saved.");
}

// --- Keeping the page on this device ----------------------------------------------------------

const KEY = `bl-editor:${data.item.id}`;

interface Backup {
  session: string;
  base: string;
  version: number | null;
  values: Values;
  sections: Section[];
  at: number;
}

export function backup() {
  try {
    const b: Backup = { session: data.session, base: S.base, version: S.version, values: S.values, sections: S.sections, at: Date.now() };
    localStorage.setItem(KEY, JSON.stringify(b));
  } catch {
    /* storage full or blocked: the server copy is still there */
  }
}

function clearBackup() {
  try {
    localStorage.removeItem(KEY);
  } catch {
    /* ignore */
  }
}

/** A copy left on this device by a save that never arrived, if it still applies. */
export function recover(): Backup | null {
  try {
    const raw = localStorage.getItem(KEY);
    if (!raw) return null;
    const b: Backup = JSON.parse(raw);
    const same = JSON.stringify([b.values, b.sections]) === JSON.stringify([S.values, S.sections]);
    if (same) {
      clearBackup();
      return null;
    }
    return b;
  } catch {
    return null;
  }
}

// --- Saving -----------------------------------------------------------------------------------

let timer = 0;
let inflight: Promise<void> | null = null;
let again = false;

export const PAUSE = 1200;

/** Something changed: save after a pause. */
export function edited() {
  changed();
  backup();
  if (state !== "offline" && state !== "conflict") {
    clearTimeout(timer);
    timer = window.setTimeout(() => flush(), PAUSE);
  }
  idleCommit();
}

/** Save now (and wait for it). */
export async function flush(): Promise<void> {
  clearTimeout(timer);
  if (inflight) {
    again = true;
    await inflight;
    if (!again) return;
  }
  again = false;
  hooks.sync();
  if (!dirty() && S.rerender.size === 0) return;
  if (state === "conflict") return;
  inflight = doSave().finally(() => (inflight = null));
  await inflight;
  if (again) await flush();
}

function saveBody() {
  return {
    session: data.session,
    base_revision_id: S.base,
    version: S.version ?? undefined,
    values: S.values,
    sections: S.sections.map((s) => ({ id: s.id, type: s.type, values: s.values })),
    render: [...S.rerender].filter((id) => id !== HEAD),
  };
}

async function doSave() {
  const seq = S.seq;
  const render = new Set(S.rerender);
  set("saving");
  try {
    const res = await send("PUT", urls.save, saveBody());
    S.version = res.version;
    S.savedSeq = seq;
    for (const id of render) S.rerender.delete(id);
    savedAt = new Date(res.saved_at);
    if (res.latest_revision_id !== S.base) noteNewer();
    if (res.media) Object.assign(data.media, res.media);
    hooks.applyChecks(res.checks);
    hooks.applyHtml(res.html || {});
    updateRevision(res.next_revision);
    if (!dirty()) clearBackup();
    set("saved");
    politeSaved();
  } catch (e) {
    if (e instanceof HttpError) {
      if (e.status === 409) {
        set("conflict", `${e.problem.title} ${e.problem.detail || ""}`.trim());
        notice(e.problem.title, e.problem.detail || "Your changes are kept on this device. Reload the page to carry on.", true);
      } else if (e.status === 422) {
        const msg = e.problem.errors?.[0]?.message || e.problem.title;
        set("failed");
        notice("Could not save", msg, false);
      } else if (e.status === 401 || e.status === 303) {
        set("failed");
        notice("You were signed out", "Your changes are kept on this device. Sign in again in another tab, then press Try again.", false);
      } else set("failed");
    } else {
      set(navigator.onLine ? "failed" : "offline");
      retryLater();
    }
  }
}

let lastPolite = 0;
function politeSaved() {
  // "Saved" every few seconds would be noise for a screen reader; once a minute is enough.
  if (Date.now() - lastPolite > 60_000) {
    lastPolite = Date.now();
    announce(`Saved at ${clock(savedAt!)}.`);
  }
}

let retry = 0;
function retryLater() {
  clearTimeout(retry);
  retry = window.setTimeout(() => {
    if (dirty()) flush();
  }, 10_000);
}

addEventListener("online", () => {
  if (dirty() || S.rerender.size) flush();
});
addEventListener("offline", () => set("offline"));

export function updateRevision(next: number) {
  const el = document.getElementById("ie-status-note");
  if (!el) return;
  const p = data.item.published_revision;
  el.textContent = p
    ? `Visitors still see revision ${p}. Your changes are saved as revision ${next}.`
    : `Not published yet. Your changes are saved as revision ${next}.`;
}

let newerNoted = false;
function noteNewer() {
  if (newerNoted) return;
  newerNoted = true;
  notice(
    "Someone saved a newer version of this page",
    "Your changes are kept. They are merged with theirs when you finish, section by section.",
    false,
  );
}

/** A message under the band (X06 failures, X05 take-overs, merges). */
export function notice(title: string, body: string, reload: boolean, kind: "problem" | "success" = "problem") {
  const el = document.getElementById("ie-notice")!;
  // Rule 7: a shape, a colour and words. Success is the green circle, a problem the triangle.
  const mark =
    kind === "success"
      ? h(document, "span", { class: "mark mark-circle mark-green ie-notice-mark", "aria-hidden": "true" })
      : h(document, "span", { class: "mark mark-triangle mark-red ie-notice-mark", "aria-hidden": "true" });
  el.dataset.kind = kind;
  el.replaceChildren(
    h(document, "div", { class: "ie-notice-main" }, mark, h(document, "p", {}, h(document, "strong", {}, title), " ", body)),
  );
  const actions = h(document, "div", { class: "ie-notice-actions" });
  if (reload) {
    const b = h(document, "button", { class: "btn btn-s", type: "button" }, h(document, "span", { class: "btn-label" }, "Reload"));
    b.addEventListener("click", () => location.reload());
    actions.append(b);
  }
  const x = h(document, "button", { class: "btn btn-s btn-outline", type: "button" }, h(document, "span", { class: "btn-label" }, "Close"));
  x.addEventListener("click", () => (el.hidden = true));
  actions.append(x);
  el.append(actions);
  el.hidden = false;
  if (kind === "success") announce(`${title}. ${body}`);
  else shout(`${title}. ${body}`);
}

// --- Ending the session ---------------------------------------------------------------------

/** Save what is left and make the session one revision. */
export async function commit(): Promise<any> {
  await flush();
  if (state === "conflict") throw new Error("conflict");
  const res = await send("POST", urls.commit, { session: data.session });
  afterCommit(res);
  return res;
}

/** After a commit the session carries on from the new revision. */
export function afterCommit(res: { latest_revision_id: string; revision: number }) {
  S.base = res.latest_revision_id;
  S.version = null;
  updateRevision(res.revision + 1);
}

let idle = 0;
/** Ten minutes without an edit ends the session, as the server's sweeper would. */
function idleCommit() {
  clearTimeout(idle);
  idle = window.setTimeout(() => commit().catch(() => {}), 10 * 60_000);
}

let leaving = false;
addEventListener("pagehide", () => {
  if (leaving || state === "conflict") return;
  hooks.sync();
  // One request that survives the page: save (if needed) and commit.
  const body = dirty() || S.rerender.size ? { session: data.session, save: saveBody() } : { session: data.session };
  send("POST", urls.commit, body, true).catch(() => {});
});

/** Leave for `href` after ending the session (links in the band and rail). */
export async function leave(href: string) {
  try {
    await commit();
  } catch {
    if (state === "conflict") return; // stay: the notice says what to do
  }
  leaving = true;
  location.href = href;
}

export function stateNow() {
  return state;
}

export function setStatus(status: string, label: string, short: string) {
  S.status = status;
  S.statusLabel = label;
  S.statusShort = short;
  const mark = document.querySelector("#ie-state .band-mark");
  if (mark) mark.className = `mark band-mark band-${status.replace("_", "-")}`;
  drawState();
}
