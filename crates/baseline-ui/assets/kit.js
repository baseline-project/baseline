/* Baseline admin: optional enhancement for <details data-dd> dropdowns. Everything works without it.
   Adds: one dropdown open at a time, close on outside click, Escape closes and returns focus. */
// Loaded async, so Chrome's first layout is not counted against this script (see
// docs/performance.md): it runs now if the page is parsed, or once it is.
((run) => (document.readyState === "loading" ? document.addEventListener("DOMContentLoaded", run, { once: true }) : run()))(() => {
(() => {
  const open = () => document.querySelectorAll("details[data-dd][open]");
  const close = (d, focus) => {
    d.open = false;
    if (focus) d.querySelector("summary")?.focus();
  };
  document.addEventListener("toggle", (e) => {
    const d = e.target;
    if (!(d instanceof HTMLDetailsElement) || !d.matches("[data-dd]") || !d.open) return;
    for (const o of open()) if (o !== d && !o.contains(d)) close(o, false);
  }, true);
  document.addEventListener("click", (e) => {
    for (const o of open()) if (!o.contains(e.target)) close(o, false);
  });
  document.addEventListener("keydown", (e) => {
    if (e.key !== "Escape") return;
    const list = [...open()];
    const d = list.find((o) => o.contains(document.activeElement)) || list[list.length - 1];
    if (d) { e.preventDefault(); close(d, true); }
  });
})();

/* Dialogs. Without JS the server draws a confirmation as a dialog over the page it came from
   (that page rendered behind, inert, under a scrim), so it works as a plain link or form.
   With JS:
   - a server-drawn dialog (any `body > .overlay`) becomes a real modal <dialog> over the live
     page; Cancel or Escape closes it and puts back the page's own address;
   - links and GET buttons marked `.js-dialog` fetch that dialog and open it without leaving
     the page. If the answer has no dialog, the browser just goes there. */
(() => {
  const open = (overlay, back, opener) => {
    const box = overlay.querySelector(".dialog");
    if (!box || !HTMLDialogElement.prototype.showModal) return false;
    const dlg = document.createElement("dialog");
    dlg.className = "modal";
    for (const a of ["aria-labelledby", "aria-describedby"]) {
      if (box.hasAttribute(a)) dlg.setAttribute(a, box.getAttribute(a));
    }
    if (box.getAttribute("role") === "alertdialog") dlg.setAttribute("role", "alertdialog");
    box.removeAttribute("role");
    box.removeAttribute("aria-modal");
    dlg.append(...overlay.childNodes);
    overlay.remove();
    for (const el of document.querySelectorAll("body > [inert]")) el.inert = false;
    document.body.append(dlg);
    const cancel = dlg.querySelector(".dialog-foot a[href]");
    cancel?.addEventListener("click", (e) => { e.preventDefault(); dlg.close(); });
    dlg.addEventListener("close", () => {
      dlg.remove();
      if (back) history.replaceState(history.state, "", back);
      opener?.focus();
    });
    dlg.showModal();
    return true;
  };

  // A server-drawn dialog is already modal (the page behind is inert) and focused, so it is
  // enhanced where it stands. Moving it into a <dialog> painted its text a second time, after
  // this script ran: on a slow CPU that late paint was the page's LCP (Lighthouse 0.99).
  const drawn = document.querySelector("body > .overlay:not(.overlay-demo):not(.md-pick-overlay)");
  if (drawn) {
    const cancel = drawn.querySelector(".dialog-foot a[href]");
    const back = cancel?.getAttribute("href") || null;
    const close = () => {
      drawn.remove();
      for (const el of document.querySelectorAll("body > [inert]")) el.inert = false;
      if (back) history.replaceState(history.state, "", back);
    };
    cancel?.addEventListener("click", (e) => { e.preventDefault(); close(); });
    // As showModal did: focus starts in the dialog even where the browser skipped autofocus.
    if (!drawn.contains(document.activeElement)) (drawn.querySelector("[autofocus]") || cancel)?.focus();
    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && drawn.isConnected) { e.preventDefault(); close(); }
    });
  }

  document.addEventListener("click", async (e) => {
    const el = e.target instanceof Element ? e.target.closest("a.js-dialog, button.js-dialog") : null;
    if (!el || e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    let url;
    if (el instanceof HTMLAnchorElement) {
      url = new URL(el.href);
    } else {
      const form = el.form;
      if (!form || form.method.toLowerCase() !== "get") return;
      url = new URL(form.action);
      url.search = new URLSearchParams(new FormData(form, el)).toString();
    }
    if (url.origin !== location.origin) return;
    e.preventDefault();
    try {
      const res = await fetch(url, { credentials: "same-origin", headers: { Accept: "text/html" } });
      const doc = new DOMParser().parseFromString(await res.text(), "text/html");
      const overlay = doc.querySelector("body > .overlay");
      if (res.ok && overlay && open(document.importNode(overlay, true), null, el)) return;
    } catch (_) { /* fall through to a plain visit */ }
    location.assign(url);
  });
})();

/* Filter sheets: "Show 9 items" follows the radio rows' counts while nothing else narrows the
   list (see ui::filter_sheet_close); the server's words stand until something changes. */
(() => {
  const update = (form) => {
    const btn = form.querySelector("[data-sheet-result]");
    if (!btn) return;
    const label = btn.querySelector(".btn-label") || btn;
    const others = [...form.querySelectorAll("select:not([data-count-ignore])")];
    const radio = form.querySelector("input[type=radio][data-count]:checked");
    const count = radio && others.every((s) => s.value === "") ? radio.dataset.count : null;
    label.textContent = count === null
      ? btn.dataset.plain
      : `Show ${count} ${count === "1" ? btn.dataset.one : btn.dataset.many}`;
  };
  document.addEventListener("change", (e) => {
    const form = e.target instanceof Element ? e.target.closest(".sheet form") : null;
    if (form && !e.target.matches("[data-count-ignore], [name=save], [name=name]")) update(form);
  });
})();
});
