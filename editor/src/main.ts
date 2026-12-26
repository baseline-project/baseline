// Baseline inline editor (C05–C08, C16 inline, X05, X06). Loaded only by the editor page.
// See crates/baseline/src/admin/editor/mod.rs for how the pieces fit.

import * as canvas from "./canvas";
import { announce, shout } from "./dom";
import { S, data } from "./model";
import * as presence from "./presence";
import * as rail from "./rail";
import { HttpError, afterCommit, edited, flush, hooks, leave, notice, recover, send, setStatus, urls } from "./save";

function start() {
  rail.init();
  presence.init();
  canvas.events.addEventListener("select", () => document.dispatchEvent(new Event("ie-select")));

  canvas.suggestionHooks.accept = async (sid) => {
    try {
      await flush();
      const res = await send("POST", urls.accept(sid), { session: data.session });
      sessionStorage.setItem("ie-said", `Suggestion accepted. Saved as revision ${res.revision}.`);
      location.reload();
    } catch (e) {
      const p = e instanceof HttpError ? e.problem : null;
      notice(p?.title || "Could not accept the suggestion", p?.detail || "Try again in a moment.", false);
    }
  };
  canvas.suggestionHooks.dismiss = async (sid, reason) => {
    try {
      await send("POST", urls.dismiss(sid), { reason });
      canvas.dropSuggestion(sid);
      announce("Suggestion dismissed.");
    } catch (e) {
      const p = e instanceof HttpError ? e.problem : null;
      notice(p?.title || "Could not dismiss the suggestion", p?.detail || "Try again in a moment.", false);
    }
  };

  // Send for review: blocked while problems remain (and refused by the server too).
  const sendBtn = document.getElementById("ie-send");
  sendBtn?.addEventListener("click", async () => {
    if (sendBtn.getAttribute("aria-disabled") === "true") {
      const first = document.querySelector<HTMLElement>("#ie-strip-links a");
      shout(`Fix ${S.checks.count === 1 ? "the accessibility problem" : `the ${S.checks.count} accessibility problems`} before sending for review.`);
      first?.focus();
      return;
    }
    sendBtn.setAttribute("aria-busy", "true");
    try {
      await flush();
      const res = await send("POST", urls.submit, { session: data.session });
      afterCommit(res);
      S.canSubmit = false;
      setStatus(res.status, res.status_label, res.status_short);
      rail.drawSend();
      announce("Sent for review.");
      notice("Sent for review", "Reviewers can see it now. You can keep editing; changes stay in review.", false, "success");
    } catch (e) {
      const p = e instanceof HttpError ? e.problem : null;
      notice(p?.title || "Could not send for review", p?.detail || "Try again in a moment.", false);
    } finally {
      sendBtn.removeAttribute("aria-busy");
    }
  });

  // Preview shows this session's working copy; other links end the session first.
  document.getElementById("ie-preview")?.addEventListener("click", async (e) => {
    e.preventDefault();
    await flush();
    location.href = `/admin/content/${data.item.id}/preview?session=${data.session}`;
  });
  for (const a of document.querySelectorAll<HTMLAnchorElement>(".ie-band a[href^='/'], .ie-rail a[href^='/']")) {
    a.addEventListener("click", (e) => {
      if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
      e.preventDefault();
      leave(a.getAttribute("href")!);
    });
  }

  // A copy left on this device by a save that never arrived (X06).
  const b = recover();
  if (b && b.base === S.base) {
    S.values = b.values;
    S.sections = b.sections;
    for (const s of S.sections) S.rerender.add(s.id);
    edited();
    notice("Restored your unsaved changes", "They were kept on this device and are being saved now.", false);
    flush().then(() => location.reload());
  } else if (b) {
    notice("Changes on this device could not be restored", "The page changed since they were made. They are still kept on this device.", false);
  }

  if (data.arrived) notice(data.arrived.split(". ")[0] + ".", data.arrived.split(". ").slice(1).join(". "), false, "success");
  rail.applyPick();

  const said = sessionStorage.getItem("ie-said");
  if (said) {
    sessionStorage.removeItem("ie-said");
    setTimeout(() => announce(said), 400);
  }

  // Keyboard: from the page's rail or band, F6 jumps into the page and back.
  document.addEventListener("keydown", (e) => {
    if (e.key === "F6") {
      e.preventDefault();
      (canvas.selected() ?? canvas.wrappers()[0])?.focus();
    }
  });
  canvas.doc.addEventListener("keydown", (e) => {
    if (e.key === "F6") {
      e.preventDefault();
      document.getElementById("ie-rail")?.querySelector<HTMLElement>("button, a")?.focus();
    }
  });
  document.body.classList.add("ie-ready");
  void hooks;
}

canvas.init(start);
