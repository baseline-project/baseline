/* Baseline admin: optional enhancement for <details data-dd> dropdowns. Everything works without it.
   Adds: one dropdown open at a time, close on outside click, Escape closes and returns focus. */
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
