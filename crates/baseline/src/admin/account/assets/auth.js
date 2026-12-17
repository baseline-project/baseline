/* Baseline admin: passkeys (WebAuthn), the single sign-on hint and the Copy button.
   No framework. Everything else on these screens works without this file; passkeys cannot,
   because the browser only offers WebAuthn to script. Their buttons start hidden and show here. */
// Loaded async, so Chrome's first layout is not counted against this script (see
// docs/performance.md): it runs now if the page is parsed, or once it is.
((run) => (document.readyState === "loading" ? document.addEventListener("DOMContentLoaded", run, { once: true }) : run()))(() => {
(() => {
  "use strict";

  // ---- base64url <-> ArrayBuffer ----
  const enc = (buf) => {
    const bytes = new Uint8Array(buf);
    let s = "";
    for (const b of bytes) s += String.fromCharCode(b);
    return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  };
  const dec = (str) => {
    const s = str.replace(/-/g, "+").replace(/_/g, "/");
    const bin = atob(s + "===".slice((s.length + 3) % 4));
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out.buffer;
  };

  const post = async (url, body) => {
    const res = await fetch(url, {
      method: "POST",
      credentials: "same-origin",
      headers: { "content-type": "application/json", accept: "application/json" },
      body: JSON.stringify(body || {}),
    });
    let json = null;
    try { json = await res.json(); } catch { /* empty body */ }
    if (!res.ok) {
      const msg = json && json.error && json.error.message;
      throw new Error(msg || "That did not work. Try again.");
    }
    return json || {};
  };

  // webauthn-rs sends options with base64url strings; the browser wants buffers.
  const creationOptions = (o) => {
    const pk = { ...o.publicKey };
    pk.challenge = dec(pk.challenge);
    pk.user = { ...pk.user, id: dec(pk.user.id) };
    pk.excludeCredentials = (pk.excludeCredentials || []).map((c) => ({ ...c, id: dec(c.id) }));
    return { publicKey: pk };
  };
  const requestOptions = (o) => {
    const pk = { ...o.publicKey };
    pk.challenge = dec(pk.challenge);
    pk.allowCredentials = (pk.allowCredentials || []).map((c) => ({ ...c, id: dec(c.id) }));
    return { publicKey: pk };
  };
  const registration = (c) => ({
    id: c.id,
    rawId: enc(c.rawId),
    type: c.type,
    extensions: c.getClientExtensionResults ? c.getClientExtensionResults() : {},
    response: {
      clientDataJSON: enc(c.response.clientDataJSON),
      attestationObject: enc(c.response.attestationObject),
      transports: c.response.getTransports ? c.response.getTransports() : undefined,
    },
  });
  const assertion = (c) => ({
    id: c.id,
    rawId: enc(c.rawId),
    type: c.type,
    extensions: c.getClientExtensionResults ? c.getClientExtensionResults() : {},
    response: {
      clientDataJSON: enc(c.response.clientDataJSON),
      authenticatorData: enc(c.response.authenticatorData),
      signature: enc(c.response.signature),
      userHandle: c.response.userHandle ? enc(c.response.userHandle) : null,
    },
  });

  const say = (el, msg) => {
    const box = el.closest("[data-passkey-scope]")?.querySelector("[data-passkey-error]")
      || document.querySelector("[data-passkey-error]");
    if (!box) return;
    box.querySelector("[data-msg]").textContent = msg;
    box.hidden = !msg;
  };
  const cancelled = (e) => e && (e.name === "NotAllowedError" || e.name === "AbortError");
  const deviceName = () => {
    const ua = navigator.userAgent;
    const os = /iPhone/.test(ua) ? "iPhone" : /iPad/.test(ua) ? "iPad" : /Android/.test(ua) ? "Android"
      : /Mac/.test(ua) ? "Mac" : /Windows/.test(ua) ? "Windows" : /Linux/.test(ua) ? "Linux" : "";
    return os ? `Passkey on ${os}` : "Passkey";
  };

  const busy = async (btn, work) => {
    if (btn.getAttribute("aria-disabled") === "true") return;
    btn.setAttribute("aria-disabled", "true");
    say(btn, "");
    try {
      await work();
    } catch (e) {
      say(btn, cancelled(e) ? "The passkey was not used. Try again, or use another way." : e.message);
    } finally {
      btn.removeAttribute("aria-disabled");
    }
  };

  // Sign in with a passkey (G01).
  const signIn = (btn) => busy(btn, async () => {
    const form = btn.closest("form") || document;
    const email = (form.querySelector("[name=email]") || {}).value || btn.dataset.email || "";
    const start = await post("/api/v1/auth/passkeys/login/start", email ? { email } : {});
    const cred = await navigator.credentials.get(requestOptions(start.options));
    await post("/api/v1/auth/passkeys/login/finish", { challenge: start.challenge, credential: assertion(cred) });
    location.assign(btn.dataset.next || "/admin");
  });

  // Add a passkey while signed in (G02 from My account, H04).
  const add = (btn) => busy(btn, async () => {
    const scope = btn.closest("[data-passkey-scope]") || document;
    const named = scope.querySelector("[name=passkey_name]");
    const name = (named && named.value.trim()) || deviceName();
    const start = await post("/api/v1/auth/passkeys/register/start", {});
    const cred = await navigator.credentials.create(creationOptions(start.options));
    await post("/api/v1/auth/passkeys/register/finish", { challenge: start.challenge, credential: registration(cred), name });
    location.assign(btn.dataset.done || location.pathname);
  });

  // Accept an invitation with a passkey (G04): the form posts JSON instead.
  const invite = (form, submitter) => busy(submitter, async () => {
    const name = form.querySelector("[name=name]").value;
    const start = await post(form.dataset.inviteApi, { name, method: "passkey" });
    const cred = await navigator.credentials.create(creationOptions(start.options));
    await post("/api/v1/auth/passkeys/register/finish", { challenge: start.challenge, credential: registration(cred), name: deviceName() });
    location.assign(form.dataset.next || "/admin");
  });

  const webauthn = !!(window.PublicKeyCredential && navigator.credentials);
  if (webauthn) {
    for (const el of document.querySelectorAll("[data-needs-passkeys]")) el.hidden = false;
    for (const el of document.querySelectorAll("[data-no-passkeys]")) el.hidden = true;
    // G01: with passkeys, the password form waits behind "Use a password instead".
    for (const d of document.querySelectorAll("details.au-password:not([data-keep-open])")) d.open = false;
  }
  // Opening it hides the button, so focus moves to the form's first field.
  document.addEventListener("click", (e) => {
    const s = e.target instanceof Element ? e.target.closest(".au-password > summary") : null;
    if (s) setTimeout(() => s.parentElement.querySelector("input:not([type=hidden])")?.focus());
  });

  document.addEventListener("click", (e) => {
    const t = e.target instanceof Element ? e.target : null;
    if (!t) return;
    const s = t.closest("[data-passkey-signin]");
    if (s && webauthn) { e.preventDefault(); signIn(s); return; }
    const a = t.closest("[data-passkey-add]");
    if (a && webauthn) { e.preventDefault(); add(a); return; }
    const c = t.closest("[data-copy]");
    if (c) {
      const src = document.getElementById(c.dataset.copy);
      const label = c.querySelector(".btn-label");
      if (src && navigator.clipboard) {
        e.preventDefault();
        navigator.clipboard.writeText(src.textContent.trim()).then(() => {
          if (label) label.dataset.label = "Copied";
          const live = document.getElementById(`${c.dataset.copy}-live`);
          if (live) live.textContent = c.dataset.copied || "Copied the redirect address.";
          setTimeout(() => { if (label) label.dataset.label = "Copy"; }, 2500);
        });
      }
    }
  });

  document.addEventListener("submit", (e) => {
    const form = e.target;
    if (!(form instanceof HTMLFormElement) || !form.dataset.inviteApi || !webauthn) return;
    const method = form.querySelector("[name=method]:checked");
    if (!method || method.value !== "passkey") return;
    e.preventDefault();
    invite(form, e.submitter || form.querySelector("[type=submit]"));
  });

  // G01: say which provider an email's domain signs in with, as it is typed.
  const hint = document.querySelector("[data-sso-hint]");
  const field = hint && document.getElementById(hint.dataset.ssoHint);
  if (hint && field) {
    let last = "";
    const check = async () => {
      const email = field.value.trim().toLowerCase();
      const domain = email.includes("@") ? email.split("@").pop() : "";
      if (!domain.includes(".") || email === last) return;
      last = email;
      try {
        const r = await post("/api/v1/auth/start", { email });
        if (r.method === "sso") {
          hint.querySelector("[data-domain]").textContent = domain;
          const vendor = r.provider.vendor ? ` (${r.provider.vendor})` : "";
          hint.querySelector("[data-provider]").textContent = `${r.provider.name}${vendor}`;
          hint.hidden = false;
        } else {
          hint.hidden = true;
        }
      } catch { hint.hidden = true; }
    };
    field.addEventListener("change", check);
    field.addEventListener("blur", check);
  }
})();
});
