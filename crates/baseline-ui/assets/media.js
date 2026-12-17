// Media screens (M02, M03, M04): optional. Every form works without this file.
// - M02: drop files or choose them, and each uploads at once with a progress bar.
// - M03: click the picture to move the focal point.
// - M04: preview the new file before replacing.
// Loaded async, so Chrome's first layout is not counted against this script (see
// docs/performance.md): it runs now if the page is parsed, or once it is.
((run) => (document.readyState === "loading" ? document.addEventListener("DOMContentLoaded", run, { once: true }) : run()))(() => {
(() => {
  const kb = (n) => n >= 1e6 ? (n / 1e6).toFixed(n < 1e7 ? 1 : 0) + ' MB' : Math.round(n / 1e3) + ' KB';

  // ---- M02 upload ----
  const drop = document.getElementById('m02-drop');
  if (drop) {
    const input = document.getElementById('m02-files');
    const rows = document.getElementById('m02-rows');
    const send = drop.querySelector('.md-send');
    if (send) send.hidden = true;
    drop.classList.add('md-js');
    const row = (file) => {
      const li = document.createElement('li');
      li.className = 'md-row';
      const name = document.createElement('span');
      name.className = 'md-row-name';
      const b = document.createElement('strong');
      b.textContent = file.name;
      const meta = document.createElement('span');
      meta.className = 'md-meta';
      meta.textContent = (file.type || 'File').split('/')[0].replace(/^./, (c) => c.toUpperCase()) + ' · ' + kb(file.size);
      name.append(b, meta);
      const status = document.createElement('span');
      status.className = 'md-row-status';
      status.innerHTML = '<span class="status"><span class="mark mark-circle mark-white mark-ring" aria-hidden="true"></span>Waiting</span>';
      const icon = document.createElement('span');
      icon.className = 'md-row-icon';
      if (file.type.startsWith('image/')) {
        const img = new Image(64, 64);
        img.alt = '';
        img.src = URL.createObjectURL(file);
        icon.append(img);
      }
      const act = document.createElement('span');
      act.className = 'md-row-act';
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'btn btn-s btn-outline';
      btn.innerHTML = '<span class="btn-label">Remove</span>';
      const sr = document.createElement('span');
      sr.className = 'sr-only';
      sr.textContent = ' ' + file.name;
      btn.append(sr);
      act.append(btn);
      li.append(icon, name, status, act);
      rows.append(li);
      const item = { file, status, li, btn, xhr: null, dropped: false };
      // Waiting: Remove takes it off the queue. Uploading: Cancel stops it.
      btn.addEventListener('click', () => {
        item.dropped = true;
        if (item.xhr) item.xhr.abort();
        li.remove();
        count();
      });
      return item;
    };
    const count = () => {
      const title = document.getElementById('m02-queue');
      if (!title) return;
      const n = rows.children.length;
      title.textContent = 'Queue · ' + n + (n === 1 ? ' file' : ' files');
    };
    const one = (item) => new Promise((done) => {
      if (item.dropped) return done(false);
      const fd = new FormData();
      fd.append('files', item.file, item.file.name);
      const x = new XMLHttpRequest();
      item.xhr = x;
      x.open('POST', drop.action);
      x.setRequestHeader('Accept', 'application/json');
      item.status.innerHTML = '<span class="md-bar"><span class="md-bar-fill"></span></span><span class="md-pct">0%</span>';
      item.btn.querySelector('.btn-label').textContent = 'Cancel';
      x.upload.onprogress = (e) => {
        if (!e.lengthComputable) return;
        const p = Math.round((e.loaded / e.total) * 100);
        item.status.querySelector('.md-bar-fill').style.width = p + '%';
        item.status.querySelector('.md-pct').textContent = p + '%';
      };
      x.onloadend = () => done(!item.dropped && x.status >= 200 && x.status < 300);
      x.send(fd);
    });
    const upload = async (files) => {
      const none = document.getElementById('m02-none');
      if (none) none.hidden = true;
      const list = [...files].map(row);
      count();
      let sent = 0;
      for (const item of list) if (await one(item)) sent += 1;
      if (sent) location.replace(drop.action);
    };
    input.addEventListener('change', () => { if (input.files.length) upload(input.files); });
    ['dragenter', 'dragover'].forEach((t) => drop.addEventListener(t, (e) => { e.preventDefault(); drop.classList.add('md-over'); }));
    ['dragleave', 'drop'].forEach((t) => drop.addEventListener(t, () => drop.classList.remove('md-over')));
    drop.addEventListener('drop', (e) => { e.preventDefault(); if (e.dataTransfer.files.length) upload(e.dataTransfer.files); });
  }

  // ---- M03 focal point ----
  const frame = document.querySelector('[data-focal]');
  const fx = document.getElementById('m03-fx');
  const fy = document.getElementById('m03-fy');
  if (frame && fx && fy) {
    const ring = frame.querySelector('.md-ring');
    const words = document.querySelector('.md-focal-words');
    const show = () => {
      ring.style.left = fx.value + '%';
      ring.style.top = fy.value + '%';
      if (words) words.firstChild.textContent = 'Focal point: ' + fx.value + '% across, ' + fy.value + '% down. Click the picture or enter the numbers to move it. Crops keep this spot in view.';
    };
    frame.style.cursor = 'crosshair';
    frame.addEventListener('click', (e) => {
      const r = frame.getBoundingClientRect();
      fx.value = Math.round(Math.min(1, Math.max(0, (e.clientX - r.left) / r.width)) * 100);
      fy.value = Math.round(Math.min(1, Math.max(0, (e.clientY - r.top) / r.height)) * 100);
      show();
    });
    fx.addEventListener('input', show);
    fy.addEventListener('input', show);
  }

  // ---- M04 replace preview (also when kit.js opens the dialog over the live page) ----
  document.addEventListener('change', (e) => {
    const file = e.target;
    if (!(file instanceof HTMLInputElement) || file.id !== 'm04-file') return;
    const f = file.files[0];
    const name = document.getElementById('m04-name');
    if (name && f) name.textContent = f.name + ' · ' + kb(f.size);
    const preview = document.getElementById('m04-preview');
    if (!preview || !f || !f.type.startsWith('image/')) return;
    const img = new Image();
    img.alt = '';
    img.src = URL.createObjectURL(f);
    preview.replaceChildren(img);
  });
})();
});
