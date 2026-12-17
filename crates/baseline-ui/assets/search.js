/* Baseline admin: the ⌘K search overlay (H02). Optional: without it the band's search box
   submits to /admin/search, a results page. With it, typing in the band (or ⌘K / Ctrl+K, or the
   phone's search button) opens a dialog that loads /admin/search?fragment=1 as you type.
   Pattern: a combobox input with a listbox of grouped options (aria-activedescendant). */
// Loaded async, so Chrome's first layout is not counted against this script (see
// docs/performance.md): it runs now if the page is parsed, or once it is.
((run) => (document.readyState === "loading" ? document.addEventListener("DOMContentLoaded", run, { once: true }) : run()))(() => {
(() => {
  const band = document.getElementById("band-q");
  const phone = document.querySelector("a.band-search-m");
  if (!band && !phone) return;
  let dlg, input, list, timer, ctrl, last = "";
  const opts = () => [...list.querySelectorAll('[role="option"]')];
  const select = (el) => {
    for (const o of opts()) o.setAttribute("aria-selected", o === el ? "true" : "false");
    if (el) { input.setAttribute("aria-activedescendant", el.id); el.scrollIntoView({ block: "nearest" }); }
    else input.removeAttribute("aria-activedescendant");
  };
  const go = (el) => {
    if (!el) { location.assign("/admin/search?q=" + encodeURIComponent(input.value)); return; }
    if (el.dataset.post) {
      const f = document.createElement("form");
      f.method = "post"; f.action = el.dataset.href;
      for (const [k, v] of Object.entries(el.dataset)) {
        if (!k.startsWith("f") || k.length < 2) continue;
        const i = document.createElement("input");
        i.type = "hidden"; i.name = k.slice(1).toLowerCase(); i.value = v; f.append(i);
      }
      document.body.append(f); f.submit();
    } else location.assign(el.dataset.href);
  };
  const load = async () => {
    const q = input.value.trim();
    if (q === last) return;
    last = q;
    if (ctrl) ctrl.abort();
    if (!q) { list.innerHTML = ""; input.setAttribute("aria-expanded", "false"); select(null); return; }
    ctrl = new AbortController();
    try {
      const r = await fetch("/admin/search?fragment=1&q=" + encodeURIComponent(q), { signal: ctrl.signal, credentials: "same-origin" });
      if (!r.ok) return;
      list.innerHTML = await r.text();
      const first = opts()[0] || null;
      input.setAttribute("aria-expanded", first ? "true" : "false");
      select(first);
    } catch (e) { /* aborted or offline: the page search still works */ }
  };
  const build = () => {
    dlg = document.createElement("dialog");
    dlg.className = "sx";
    dlg.setAttribute("aria-label", "Search and commands");
    const icon = band ? band.parentElement.querySelector("svg")?.outerHTML || "" : "";
    dlg.innerHTML = '<div class="sx-box"><div class="sx-head">' + icon +
      '<input class="sx-input" type="text" role="combobox" aria-expanded="false" aria-controls="sx-list" aria-autocomplete="list" aria-label="Search content, people, settings and actions" placeholder="Search" autocomplete="off" spellcheck="false">' +
      '<button class="sx-close" type="button" aria-label="Close search"><span class="sx-close-word" aria-hidden="true">Close</span><kbd class="key" aria-hidden="true">esc</kbd></button></div>' +
      '<ul class="sx-list" id="sx-list" role="listbox" aria-label="Results"></ul>' +
      '<div class="sx-foot" aria-hidden="true"><span class="sx-keys"><kbd class="key">↑</kbd><kbd class="key">↓</kbd><span>move</span><kbd class="key">↵</kbd><span>open</span><kbd class="key">esc</kbd><span>close</span></span><span class="sx-hint-m">Tap a result to open it</span></div></div>';
    document.body.append(dlg);
    input = dlg.querySelector(".sx-input");
    list = dlg.querySelector(".sx-list");
    dlg.querySelector(".sx-close").addEventListener("click", () => dlg.close());
    dlg.addEventListener("click", (e) => { if (e.target === dlg) dlg.close(); });
    dlg.addEventListener("close", () => { if (band) band.value = ""; });
    input.addEventListener("input", () => { clearTimeout(timer); timer = setTimeout(load, 120); });
    input.addEventListener("keydown", (e) => {
      const all = opts();
      const cur = all.findIndex((o) => o.getAttribute("aria-selected") === "true");
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        if (!all.length) return;
        const next = e.key === "ArrowDown" ? (cur + 1) % all.length : (cur - 1 + all.length) % all.length;
        select(all[next]);
      } else if (e.key === "Enter") {
        e.preventDefault();
        go(cur >= 0 ? all[cur] : null);
      }
    });
    list.addEventListener("click", (e) => { const o = e.target.closest('[role="option"]'); if (o) go(o); });
    list.addEventListener("mousemove", (e) => { const o = e.target.closest('[role="option"]'); if (o && o.getAttribute("aria-selected") !== "true") select(o); });
  };
  const open = (q) => {
    if (!dlg) build();
    if (dlg.open) return;
    input.value = q || "";
    last = null;
    if (band) band.value = "";
    dlg.showModal();
    input.focus();
    input.setSelectionRange(input.value.length, input.value.length);
    load();
  };
  if (band) {
    band.addEventListener("input", () => open(band.value));
    band.form?.addEventListener("submit", (e) => { e.preventDefault(); open(band.value); });
  }
  phone?.addEventListener("click", (e) => { e.preventDefault(); open(""); });
  document.addEventListener("keydown", (e) => {
    if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === "k") { e.preventDefault(); open(""); }
  });
})();
});
