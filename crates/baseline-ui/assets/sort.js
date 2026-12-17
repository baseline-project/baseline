/* Baseline admin: drag to reorder (S02, S06, S08, S10, S12, S13, S16). Optional: every list keeps
   its Position (and Place or Under) selects as the keyboard and no-JS path, so the grips are for
   pointers only and hidden from assistive technology. A 4px line marks where the row will land
   (indented when it would nest), and each move is said in a status line under the list.
   A list opts in with data-sort; its rows carry data-sort-id, data-sort-name and a .grip.
   - data-sort="form": a drop moves the row and renumbers the rows' [data-sort-pos] inputs. The
     page's own Save keeps the order, as with the selects; the move line names that button.
   - data-sort="<api url>": a drop PUTs {placements: [{id, parent_id, position}]} to the JSON API,
     then redraws the list (and any [data-sort-also]) from the page. Nested lists give rows
     data-depth and the list data-sort-depth (the deepest level); drag sideways to nest.
   With the script, a Position select in a form list moves its row at once, with the same line.
   Rows glide into place unless reduced motion is asked for. */
// Loaded async, so Chrome's first layout is not counted against this script (see
// docs/performance.md): it runs now if the page is parsed, or once it is.
((run) => (document.readyState === "loading" ? document.addEventListener("DOMContentLoaded", run, { once: true }) : run()))(() => {
(() => {
  if (!document.querySelector("[data-sort]")) return;
  const STEP = 32;
  // The status line under a list (server-drawn as <list id>-msg, or made here).
  const msgOf = (list) => {
    let m = document.getElementById(`${list.id}-msg`);
    if (!m) {
      m = Object.assign(document.createElement("p"), { id: `${list.id}-msg`, className: "sort-msg" });
      m.setAttribute("role", "status");
      list.after(m);
    }
    return m;
  };
  const say = (list, t) => { const m = msgOf(list); m.textContent = ""; setTimeout(() => { m.textContent = t; }, 60); };
  // The page's own Save button, named in the move line of a list that waits for it.
  const saveLabel = (list) => list.dataset.sortSave
    || document.querySelector(".header-actions .btn:not(.btn-outline) .btn-label")?.textContent.trim() || "Save";
  const calm = () => matchMedia("(prefers-reduced-motion: reduce)").matches;
  const rowsOf = (list) => [...list.children].filter((r) => r.matches("[data-sort-id]"));
  const depth = (r) => +(r.dataset.depth || 0);

  // Runs `change`, then slides the other rows from where they were (FLIP).
  const glide = (list, change, skip) => {
    const rows = rowsOf(list).filter((r) => !skip.includes(r));
    const was = rows.map((r) => r.getBoundingClientRect().top);
    change();
    if (calm()) return;
    rows.forEach((r, i) => {
      const dy = was[i] - r.getBoundingClientRect().top;
      if (dy) r.animate([{ transform: `translateY(${dy}px)` }, { transform: "none" }], { duration: 150, easing: "ease-out" });
    });
  };

  // Where a row sits: its parent row (or null) and its place among its siblings.
  const where = (list, row) => {
    const rows = rowsOf(list), i = rows.indexOf(row), d = depth(row);
    let parent = null, pos = 1, n = 0;
    for (let j = i - 1; j >= 0; j--) if (depth(rows[j]) < d) { parent = rows[j]; break; }
    const from = parent ? rows.indexOf(parent) + 1 : 0;
    for (let j = from; j < rows.length && (j === from || depth(rows[j]) >= d); j++) {
      if (depth(rows[j]) !== d) continue;
      n++;
      if (j < i) pos++;
    }
    return { parent, pos, n };
  };

  const enable = (list) => {
    list.classList.add("sortable");
    for (const h of document.querySelectorAll(`[data-sort-hint="${list.id}"]`)) h.hidden = false;
    msgOf(list);
    for (const r of rowsOf(list)) r.querySelector(".grip")?.addEventListener("pointerdown", (e) => drag(e, list, r));
    if (list.dataset.sort === "form") {
      list.addEventListener("change", (e) => {
        const sel = e.target.closest("select[data-sort-pos]");
        const row = sel && sel.closest("[data-sort-id]");
        if (!row) return;
        const rows = rowsOf(list), to = Math.min(+sel.value, rows.length) - 1;
        if (to < 0 || rows[to] === row) return;
        glide(list, () => list.insertBefore(row, to > rows.indexOf(row) ? rows[to].nextSibling : rows[to]), []);
        save(list, row);
        sel.focus();
      });
    }
  };

  function drag(e, list, row) {
    if (e.button !== 0 || list.classList.contains("sort-busy")) return;
    e.preventDefault();
    const all = rowsOf(list), i0 = all.indexOf(row), d0 = depth(row);
    let end = i0 + 1;
    while (end < all.length && depth(all[end]) > d0) end++;
    const block = all.slice(i0, end);
    const below = Math.max(...block.map(depth)) - d0;
    const maxD = +(list.dataset.sortDepth || 0);
    const home = all[end] || null;
    const grab = e.clientY - row.getBoundingClientRect().top;
    const x0 = e.clientX;
    let d = d0, x = x0, y = e.clientY, raf = 0;
    block.forEach((r) => r.classList.add("sort-lift"));
    document.documentElement.classList.add("sort-on");
    const line = Object.assign(document.createElement("div"), { className: "sort-line" });
    line.setAttribute("aria-hidden", "true");
    document.body.append(line);

    // Positions come from layout (offsetTop), so rows still gliding don't make the target jump.
    const move = () => {
      for (const r of block) r.style.translate = "";
      const base = row.getBoundingClientRect().top - row.offsetTop;
      const rows = rowsOf(list), others = rows.filter((r) => !block.includes(r));
      const next = others.find((r) => y < base + r.offsetTop + r.offsetHeight / 2) || null;
      const prev = next ? others[others.indexOf(next) - 1] : others[others.length - 1];
      // A nested list: the row can sit no shallower than the row after it (which keeps its
      // parent) and no deeper than one below the row before it, within the list's depth.
      const lo = maxD && next ? depth(next) : 0;
      const hi = maxD && prev ? Math.min(depth(prev) + 1, maxD - below) : 0;
      const nd = Math.max(lo, Math.min(hi, d0 + Math.round((x - x0) / STEP)));
      const cur = rows[rows.indexOf(block[0]) + block.length] || null;
      if (lo <= hi && (next !== cur || nd !== d)) {
        glide(list, () => {
          for (const r of block) list.insertBefore(r, next);
          for (const r of block) r.dataset.depth = String(depth(r) + nd - d);
          d = nd;
        }, block);
      }
      // The landing place: a line along the top of the row's slot, one level in when nested.
      const slot = row.getBoundingClientRect(), box = list.getBoundingClientRect();
      const left = box.left + (d ? 44 + d * STEP : 0);
      Object.assign(line.style, { top: `${slot.top - 2}px`, left: `${left}px`, width: `${box.right - left}px` });
      const dy = y - grab - slot.top;
      for (const r of block) r.style.translate = `${(d - d0) * STEP}px ${dy}px`;
    };
    const edge = () => {
      raf = 0;
      const v = y < 64 ? -12 : y > innerHeight - 64 ? 12 : 0;
      if (!v) return;
      scrollBy(0, v);
      move();
      raf = requestAnimationFrame(edge);
    };
    // On the window, not the grip: moving the row in the page drops the grip's pointer capture.
    const mine = (ev) => ev.pointerId === e.pointerId;
    const onMove = (ev) => {
      if (!mine(ev)) return;
      x = ev.clientX;
      y = ev.clientY;
      move();
      if (!raf) raf = requestAnimationFrame(edge);
    };
    const stop = (keep) => {
      removeEventListener("pointermove", onMove);
      removeEventListener("pointerup", up);
      removeEventListener("pointercancel", cancel);
      removeEventListener("keydown", key, true);
      removeEventListener("scroll", move, true);
      cancelAnimationFrame(raf);
      line.remove();
      document.documentElement.classList.remove("sort-on");
      for (const r of block) {
        r.classList.remove("sort-lift");
        r.style.translate = "";
      }
      if (!keep) {
        for (const r of block) {
          list.insertBefore(r, home);
          r.dataset.depth = String(depth(r) - d + d0);
        }
        return;
      }
      if (rowsOf(list).indexOf(row) !== i0 || d !== d0) save(list, row);
    };
    const up = (ev) => mine(ev) && stop(true);
    const cancel = (ev) => mine(ev) && stop(false);
    const key = (ev) => {
      if (ev.key !== "Escape") return;
      ev.preventDefault();
      stop(false);
      say(list, `${row.dataset.sortName} not moved.`);
    };
    addEventListener("pointermove", onMove);
    addEventListener("pointerup", up);
    addEventListener("pointercancel", cancel);
    addEventListener("keydown", key, true);
    addEventListener("scroll", move, true);
    move();
  }

  async function save(list, row) {
    const name = row.dataset.sortName;
    const { parent, pos, n } = where(list, row);
    const words = `${name} moved to ${pos} of ${n}${parent ? ` under ${parent.dataset.sortName}` : ""}`;
    if (list.dataset.sort === "form") {
      rowsOf(list).forEach((r, i) => {
        for (const el of r.querySelectorAll("[data-sort-pos]")) el.value = String(i + 1);
      });
      say(list, `${words}. Not saved yet: press ${saveLabel(list)} to keep it.`);
      return;
    }
    list.classList.add("sort-busy");
    list.setAttribute("aria-busy", "true");
    let said = `${words}. Saved.`;
    try {
      const res = await fetch(list.dataset.sort, {
        method: "PUT",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json", Accept: "application/json" },
        body: JSON.stringify({ placements: [{ id: row.dataset.sortId, parent_id: parent ? parent.dataset.sortId : null, position: pos }] }),
      });
      if (!res.ok) {
        const p = await res.json().catch(() => ({}));
        said = `${name} was not moved. ${p.detail || p.title || "Something went wrong."}`;
      }
    } catch (_) {
      said = `${name} was not moved. Check your connection and try again.`;
    }
    // Redraw from the server either way, so the list shows what is saved.
    try {
      const doc = new DOMParser().parseFromString(await (await fetch(location.href, { credentials: "same-origin" })).text(), "text/html");
      for (const el of [list, ...document.querySelectorAll("[data-sort-also]")]) {
        const fresh = el.id && doc.getElementById(el.id);
        if (fresh) el.replaceWith(document.importNode(fresh, true));
      }
      const again = document.getElementById(list.id);
      if (again && again.dataset.sort) enable(again);
    } catch (_) {
      list.classList.remove("sort-busy");
      list.removeAttribute("aria-busy");
    }
    say(list, said);
  }

  for (const l of document.querySelectorAll("[data-sort]")) enable(l);
})();
});
