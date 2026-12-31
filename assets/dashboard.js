function pwHelper(inputId, btnId, countId) {
  var pw = document.getElementById(inputId), b = document.getElementById(btnId), c = document.getElementById(countId);
  function upd() {
    var n = pw.value.length;
    c.textContent = n >= 16 ? n + " characters. Long enough." : n + " of 16 characters";
  }
  pw.addEventListener("input", upd);
  b.addEventListener("click", function () {
    var show = pw.type === "password";
    pw.type = show ? "text" : "password";
    b.textContent = show ? "Hide" : "Show";
  });
  upd();
}
pwHelper("pw-new", "pw-new-show", "pw-new-count");
(function () {
"use strict";
var csrf = "";
var twofaOn = false, twofaDeclined = false, paused = false, passkeysOn = false, passkeyFirstOn = false, passkeyFirstLogin = false, loginPasskey = null;
var $ = function (id) { return document.getElementById(id); };
var views = ["login", "home", "orders", "inv", "alerts", "hooks", "help", "set"];

function el(tag, text, cls) { var e = document.createElement(tag); if (text !== undefined) e.textContent = text; if (cls) e.className = cls; return e; }
function clear(n) { while (n.firstChild) n.removeChild(n.firstChild); }
// A status as a pill: symbol + word (the symbol is decoration; the word carries it).
var ST = {
  paid: ["\u2713", "Paid", "st-ok"], overpaid: ["\u2713", "Paid (extra)", "st-ok"], underpaid: ["\u25d0", "Part paid", "st-warn"],
  pending: ["\u25cb", "Open", ""], expired: ["\u2013", "Expired", ""], cancelled: ["\u00d7", "Cancelled", ""]
};
function pill(status, label) {
  var d = ST[status] || ["", String(status), ""], s = el("span", "", "st " + d[2]);
  var i = el("span", d[0]); i.setAttribute("aria-hidden", "true"); s.appendChild(i);
  s.appendChild(document.createTextNode(label || d[1])); return s;
}
// A list row: amount (bold) over a muted second line, pill on the right.
function prow(amount, sub, status, label) {
  var r = el("div", "", "prow"), l = el("span", "", "pl");
  l.appendChild(el("span", amount, "pa")); if (sub) l.appendChild(el("span", sub, "pd"));
  r.appendChild(l); r.appendChild(pill(status, label)); return r;
}
function row(a, b, cls) { var r = el("div", "", "row"); r.appendChild(el("span", a)); r.appendChild(el("span", b, cls || "")); return r; }
// Where the guides live (rendered on GitHub). One map, so every reference is a real link.
var DOCS_BASE = "https://github.com/reya01/easy_bitcoin_payments/blob/main/docs/";
var DOCS = {
  forgot: DOCS_BASE + "IF_SOMETHING_LOOKS_WRONG.md#2-you-think-someone-saw-your-recovery-words-or-your-admin-password",
  wrong: DOCS_BASE + "IF_SOMETHING_LOOKS_WRONG.md",
  known: DOCS_BASE + "KNOWN_ISSUES.md"
};
function docLink(key, text) { var a = el("a", text); a.href = DOCS[key]; a.target = "_blank"; a.rel = "noopener noreferrer"; return a; }
document.querySelectorAll("[data-doc]").forEach(function (a) { a.href = DOCS[a.getAttribute("data-doc")]; });
$("forgot-link").href = DOCS.forgot;
// Messages are announced to screen readers: problems as alerts, the rest as status.
// "Known issues in the docs" becomes a real link.
function say(id, text, bad) {
  var m = $(id); if (!m) return;
  m.textContent = "";
  text = String(text); var phrase = "Known issues in the docs", i = text.indexOf(phrase);
  if (i >= 0) {
    m.appendChild(document.createTextNode(text.slice(0, i)));
    m.appendChild(docLink("known", phrase));
    m.appendChild(document.createTextNode(text.slice(i + phrase.length)));
  } else { m.textContent = text; }
  m.className = "msg " + (bad ? "bad" : "ok");
  m.setAttribute("role", bad ? "alert" : "status");
}
// One in-page confirmation for every action that cannot be undone. (The browser's own
// confirm() box is blocked in some in-app browsers, which made guarded buttons do nothing.)
// Resolves true only when the confirm button is pressed.
function askConfirm(o) {
  return new Promise(function (resolve) {
    var before = document.activeElement;
    var back = el("div", "", ""); back.id = "dlg-back";
    var dlg = el("div", "", "dlg"); dlg.setAttribute("role", "alertdialog"); dlg.setAttribute("aria-modal", "true");
    dlg.setAttribute("aria-labelledby", "dlg-title"); dlg.setAttribute("aria-describedby", "dlg-body");
    var h = el("h2", o.title); h.id = "dlg-title";
    var b = el("p", o.body); b.id = "dlg-body";
    var btns = el("div", "", "btns");
    var no = el("button", o.cancel || "Cancel"); no.type = "button";
    var yes = el("button", o.ok || "Confirm", o.danger === false ? "primary" : "danger"); yes.type = "button";
    btns.appendChild(no); btns.appendChild(yes);
    dlg.appendChild(h); dlg.appendChild(b); dlg.appendChild(btns); back.appendChild(dlg);
    function done(v) {
      document.removeEventListener("keydown", key, true);
      if (back.parentNode) back.parentNode.removeChild(back);
      try { if (before && before.focus) before.focus(); } catch (e) {}
      resolve(v);
    }
    function key(e) {
      if (e.key === "Escape") { e.preventDefault(); done(false); }
      else if (e.key === "Tab") {
        // keep focus inside the box
        var first = no, last = yes;
        if (document.activeElement !== first && document.activeElement !== last) { e.preventDefault(); (e.shiftKey ? last : first).focus(); }
        else if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); }
        else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); }
      }
    }
    no.addEventListener("click", function () { done(false); });
    yes.addEventListener("click", function () { done(true); });
    back.addEventListener("click", function (e) { if (e.target === back) done(false); });
    document.addEventListener("keydown", key, true);
    document.body.appendChild(back);
    no.focus();
  });
}
// A card that could not load says so, with a way to try again, instead of staying silent.
function retryCard(box, text, again) {
  clear(box); box.classList.remove("hidden");
  box.appendChild(el("p", text, "bad"));
  var b = el("button", "Try again", "small"); b.type = "button";
  b.addEventListener("click", function () { b.disabled = true; again(); });
  box.appendChild(b);
}
function when(s) { if (!s) return ""; var d = new Date(s); return isNaN(d) ? s : d.toLocaleString(); }

// Long lists show one short page at a time, newest first, with Newer / Older
// buttons. Each list asks for one row more than a page so it knows whether an
// older page exists.
var PAGE = { orders: 0, inv: 0, deliveries: 0, audit: 0, sweeps: 0, upkeep: 0 };
var PAGE_SIZE = { orders: 5, inv: 5, deliveries: 10, audit: 15, sweeps: 5, upkeep: 5 };
function pageQuery(key) { return "limit=" + (PAGE_SIZE[key] + 1) + "&offset=" + (PAGE[key] * PAGE_SIZE[key]); }
// True (after asking again for page 1) when the page we were on no longer exists.
function pageGone(key, count, reload) {
  if (count === 0 && PAGE[key] > 0) { PAGE[key] = 0; reload(); return true; }
  return false;
}
// Draws the Newer / Older bar under a list (nothing when one page is all there is).
function pagerFor(box, key, count, reload) {
  var more = count > PAGE_SIZE[key];
  if (PAGE[key] === 0 && !more) return false;
  var bar = el("div", "", "pager"); bar.style.cssText = "display:flex;justify-content:space-between;align-items:center;margin-top:12px";
  var newer = el("button", "\u2190 Newer", "small"); newer.type = "button"; newer.disabled = PAGE[key] === 0;
  newer.addEventListener("click", function () { PAGE[key] = Math.max(0, PAGE[key] - 1); reload(); });
  var older = el("button", "Older \u2192", "small"); older.type = "button"; older.disabled = !more;
  older.addEventListener("click", function () { PAGE[key]++; reload(); });
  bar.appendChild(newer); bar.appendChild(el("span", "Page " + (PAGE[key] + 1), "muted")); bar.appendChild(older);
  box.appendChild(bar);
}

function api(method, path, body, opts) {
  var spends = body !== undefined && body !== null && Object.prototype.hasOwnProperty.call(body, "code");
  return apiCall(method, path, body, opts).then(function (j) { if (spends) resetPkInputs(); return j; }, function (e) { if (spends) resetPkInputs(); throw e; });
}
function apiCall(method, path, body, opts) {
  var h = { "accept": "application/json" };
  if (body !== undefined) h["content-type"] = "application/json";
  if (method !== "GET") h["x-ebp-csrf"] = csrf;
  var fetchOpts = { method: method, headers: h, credentials: "same-origin", body: body === undefined ? undefined : JSON.stringify(body) };
  if (opts && opts.signal) fetchOpts.signal = opts.signal;
  return fetch(path, fetchOpts)
    .catch(function (e) { if (e && e.name === "AbortError") throw e; var err = new Error("Can't reach your server right now. Check your internet connection and that the server is running, then try again."); err.network = true; throw err; })
    .then(function (r) {
      return r.text().then(function (t) {
        var j = null; try { j = t ? JSON.parse(t) : null; } catch (e) {}
        if (r.status === 401 && path.indexOf("/admin/login") !== 0) { signedOut(); var e401 = new Error("Please sign in again."); e401.status = 401; throw e401; }
        if (!r.ok) {
          var err = new Error((j && ((j.error && j.error.message) || j.message)) || (r.status === 429 ? "Too many wrong tries in a short time. Wait a few minutes, then try again." : r.status >= 500 ? "The server had a problem. Try again in a minute; if it keeps happening, see Known issues in the docs." : "The server did not accept that (error " + r.status + ")."));
          err.status = r.status;
          throw err;
        }
        if (method !== "GET" && !/\/status$/.test(path)) clearFresh();
        return j;
      });
    });
}

// Stale-while-revalidate tab freshness: slow-changing config cards keep their
// last rendered DOM across quick tab switches instead of re-fetching on every
// click. Any mutation (non-GET request other than read-only `*/status` probes)
// or sign-out clears this map immediately so edits always show up fresh.
var FRESH = {};
var SESSION_EPOCH = 0;
var GEN = { home: 0, payout: 0, brand: 0, twofa: 0, invList: 0, orders: 0, deliveries: 0, customHooks: 0, audit: 0, sweeps: 0, upkeep: 0, branta: 0, alerts: 0, payLinks: 0 };
var LAST_VERSION = null;
var TAB_FRESH_MS = 30000;
function clearFresh() { FRESH = {}; }
var customHookSecretEpId = null;
var PHONE_TOPIC_DOTS = "\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022";
function clearOneTimeSecrets(opts) {
  opts = opts || {};
  if (!opts.keepHooks) {
    [["newkey", "key-box"], ["hook-secret", "hook-secret-box"], ["wh-secret", "wh-secret-box"]].forEach(function (pair) {
      if ($(pair[0])) $(pair[0]).textContent = "";
      if ($(pair[1])) $(pair[1]).classList.add("hidden");
    });
    customHookSecretEpId = null;
    var copyWh = document.querySelector('#wh-secret-box button[data-copy="wh-secret"]');
    if (copyWh) copyWh.textContent = "Copy";
  }
  if (!opts.keepAlerts && $("phone-topic")) {
    $("phone-topic").textContent = PHONE_TOPIC_DOTS;
    if ($("phone-topic-show")) $("phone-topic-show").textContent = "Show topic name";
  }
  if (!opts.keepTwofa && $("tf-key")) {
    twofaBusy = false;
    if (csrf && typeof renderTwofaCard === "function") renderTwofaCard();
    else if ($("twofa-card")) clear($("twofa-card"));
  }
  // Never wipe one-time 2FA recovery codes on tab switches or pagehide while
  // the owner has not yet clicked "I saved them"; only explicit sign-out
  // clears them so switching apps/tabs to a password manager cannot lose them.
  if (!opts.keepRecoveryCodes && $("tf-codes")) {
    twofaBusy = false;
    if ($("twofa-card")) clear($("twofa-card"));
  }
}
window.addEventListener("pagehide", function () { if (typeof invStopWatch === "function") invStopWatch(); clearOneTimeSecrets({ keepRecoveryCodes: true }); });
window.addEventListener("pageshow", function (e) {
  if (e && e.persisted) {
    clearOneTimeSecrets({ keepRecoveryCodes: true });
    if (csrf && !$("tf-codes")) loadTwofa();
    if (csrf && typeof invWatch === "function" && typeof INV !== "undefined" && INV.cur && $("v-inv") && !$("v-inv").classList.contains("hidden")) {
      invWatch(INV.cur);
    }
  }
});

function staleLoad(key, fn, ttlMs) {
  var now = Date.now();
  var ttl = ttlMs || TAB_FRESH_MS;
  if (FRESH[key] && (now - FRESH[key]) < ttl) return;
  FRESH[key] = now;
  var p = fn();
  if (p && typeof p.catch === "function") {
    p.catch(function () { delete FRESH[key]; });
  }
}

// Your checkout's look: a logo (PNG, JPEG or WebP, under 500 KB; larger ones are shrunk in the
// browser before upload, and the server still checks the file itself) and an accent colour, shown
// on both the payment page and your payment server screens. Design only.
var MAX_LOGO_BYTES = 500 * 1024;
var MAX_RAW_LOGO_BYTES = 15 * 1024 * 1024;
var MAX_LOGO_DIM = 512;
var MAX_PAY_LINK_IMAGE_BYTES = 250 * 1024;
var MAX_PAY_LINK_IMAGE_DIM = 900;
function shrinkImage(f, maxBytes, maxDim) {
  var maxKb = Math.round(maxBytes / 1024);
  if (f.type && f.type !== "image/png" && f.type !== "image/jpeg" && f.type !== "image/webp") {
    return Promise.reject(new Error("Use a PNG, JPEG or WebP picture."));
  }
  if (f.size <= maxBytes) return Promise.resolve(f);
  if (f.size > MAX_RAW_LOGO_BYTES) return Promise.reject(new Error("That picture is too big. Use a smaller picture."));
  return new Promise(function (resolve, reject) {
    var fr = new FileReader();
    fr.onerror = function () { reject(new Error("Use a PNG, JPEG or WebP picture.")); };
    fr.onload = function () {
      var img = new Image();
      img.onload = function () {
        var w = img.naturalWidth || img.width;
        var h = img.naturalHeight || img.height;
        if (!w || !h) { reject(new Error("Use a PNG, JPEG or WebP picture.")); return; }
        var scale = Math.min(1, maxDim / Math.max(w, h));
        var tw = Math.max(1, Math.round(w * scale));
        var th = Math.max(1, Math.round(h * scale));
        var tries = f.type === "image/png"
          ? [["image/png", undefined, false], ["image/webp", 0.85, false], ["image/webp", 0.7, false], ["image/jpeg", 0.85, true], ["image/jpeg", 0.65, true]]
          : f.type === "image/webp"
            ? [["image/webp", 0.85, false], ["image/webp", 0.7, false], ["image/jpeg", 0.85, true], ["image/jpeg", 0.65, true]]
            : [["image/jpeg", 0.85, true], ["image/jpeg", 0.7, true], ["image/jpeg", 0.55, true]];
        var i = 0;
        function next() {
          if (i >= tries.length) { reject(new Error("That picture is too big. Use one under " + maxKb + " KB.")); return; }
          var t = tries[i++];
          var c = document.createElement("canvas"); c.width = tw; c.height = th;
          var ctx = c.getContext("2d");
          if (!ctx) { reject(new Error("That picture is too big. Use one under " + maxKb + " KB.")); return; }
          if (t[2]) { ctx.fillStyle = "#ffffff"; ctx.fillRect(0, 0, tw, th); }
          ctx.drawImage(img, 0, 0, tw, th);
          c.toBlob(function (blob) {
            if (blob && blob.size > 0 && blob.size <= maxBytes) resolve(blob);
            else next();
          }, t[0], t[1]);
        }
        next();
      };
      img.onerror = function () { reject(new Error("Use a PNG, JPEG or WebP picture.")); };
      img.src = fr.result;
    };
    fr.readAsDataURL(f);
  });
}
function shrinkLogo(f) { return shrinkImage(f, MAX_LOGO_BYTES, MAX_LOGO_DIM); }
function shrinkPayLinkPhoto(f) { return shrinkImage(f, MAX_PAY_LINK_IMAGE_BYTES, MAX_PAY_LINK_IMAGE_DIM); }
function wcagLum(hex) {
  var n = parseInt(hex.slice(1), 16);
  var lin = function (b) {
    var c = b / 255;
    return c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
  };
  return 0.2126 * lin((n >> 16) & 255) + 0.7152 * lin((n >> 8) & 255) + 0.0722 * lin(n & 255);
}
var DARK_INK_L = wcagLum("#1d1530");
function wcagOnAccent(hex) {
  var l = wcagLum(hex);
  return (1.05 / (l + 0.05)) >= ((l + 0.05) / (DARK_INK_L + 0.05)) ? "#ffffff" : "#1d1530";
}
// Apply the shop's logo and button colour on the payment server's own screens too.
// Design only; invalid or external values leave the standard look.
function applyDashBrand(b) {
  try {
    var root = document.documentElement.style;
    var a = b && typeof b.accent === "string" && /^#[0-9a-f]{6}$/i.test(b.accent) ? b.accent : null;
    if (a) {
      var on = (b && (b.on_accent === "#ffffff" || b.on_accent === "#1d1530")) ? b.on_accent : wcagOnAccent(a);
      root.setProperty("--accent", a);
      root.setProperty("--on-accent", on);
    } else {
      root.removeProperty("--accent");
      root.removeProperty("--on-accent");
    }
    var dot = document.querySelector("header .dot");
    var existing = $("dash-logo");
    if (b && typeof b.logo === "string" && b.logo.indexOf("/brand/logo") === 0) {
      if (existing) {
        if (existing.getAttribute("src") !== b.logo) existing.src = b.logo;
      } else if (dot) {
        var img = document.createElement("img");
        img.className = "logo"; img.alt = ""; img.id = "dash-logo";
        img.onerror = function () { if (img.parentNode) img.parentNode.removeChild(img); if (dot) dot.classList.remove("hidden"); };
        img.src = b.logo;
        dot.classList.add("hidden");
        dot.parentNode.insertBefore(img, dot);
      }
    } else {
      if (existing && existing.parentNode) existing.parentNode.removeChild(existing);
      if (dot) dot.classList.remove("hidden");
    }
    var titleEl = $("dash-title"), subEl = $("dash-sub");
    if (titleEl && subEl) {
      var sn = b && typeof b.store_name === "string" ? b.store_name.trim() : "";
      if (sn && sn.toLowerCase() !== "easy bitcoin payments") {
        titleEl.textContent = sn;
        subEl.classList.remove("hidden");
      } else {
        titleEl.textContent = "Easy Bitcoin Payments";
        subEl.classList.add("hidden");
      }
    }
  } catch (e) { /* the standard look stays */ }
}
function loadBrand() {
  var box = $("brand-card"); if (!box) return;
  var g = ++GEN.brand;
  return api("POST", "/admin/brand/status", {}).then(function (b) {
    if (g !== GEN.brand) return;
    renderBrand(b || {});
  }).catch(function (e) {
    if (g !== GEN.brand) return;
    delete FRESH.brand;
    clear(box); box.appendChild(el("p", e.message, "bad"));
  });
}
function renderBrand(b) {
  applyDashBrand(b);
  var box = $("brand-card"); clear(box);
  var msg = el("p", "", "msg hidden"); msg.id = "brand-msg";
  function say(t, bad) { msg.textContent = t; msg.className = "msg " + (bad ? "bad" : "ok"); }
  box.appendChild(el("p", "Shown at the top of the payment page, pay pages, receipts, and your payment server screens.", "muted"));
  // Shop name
  box.appendChild(el("h3", "Shop name", ""));
  var nameInp = el("input"); nameInp.type = "text"; nameInp.id = "brand-name"; nameInp.maxLength = 80; nameInp.autocomplete = "organization";
  nameInp.placeholder = "My Coffee Shop"; nameInp.value = b.store_name || "";
  box.appendChild(nameInp);
  box.appendChild(el("p", "Shown on your dashboard, customer checkout, pay pages, and receipts.", "muted"));
  var nameRow = el("div", "", "btns");
  var nameSave = el("button", "Save shop name", ""); nameSave.type = "button"; nameSave.id = "brand-name-save";
  nameSave.addEventListener("click", function () {
    var v = nameInp.value.trim();
    if (!v) { say("Enter a name for your shop.", true); return; }
    nameSave.disabled = true;
    api("POST", "/admin/brand/name", { name: v })
      .then(function (j) { renderBrand(j || {}); say2("Saved. Your shop name is updated everywhere."); celebrate("dad", "Now we\u2019re cookin\u2019!", "Your shop name is updated everywhere."); })
      .catch(function (e) { nameSave.disabled = false; say(e.message, true); });
  });
  nameRow.appendChild(nameSave);
  box.appendChild(nameRow);
  // Logo
  box.appendChild(el("h3", "Logo", ""));
  if (b.logo) {
    var pv = document.createElement("img"); pv.src = b.logo; pv.alt = "Your logo"; pv.id = "brand-logo-preview"; pv.className = "brand-logo-thumb";
    box.appendChild(pv);
  }
  var file = document.createElement("input"); file.type = "file"; file.id = "brand-logo-file"; file.accept = "image/png,image/jpeg,image/webp";
  box.appendChild(file);
  box.appendChild(el("p", "A PNG, JPEG or WebP picture (larger ones are shrunk automatically, up to 500 KB). Square emblems and wide logos both look great.", "muted"));
  var row = el("div", "", "btns");
  var up = el("button", b.logo ? "Use this picture instead" : "Use this picture", "primary"); up.type = "button"; up.id = "brand-logo-save";
  up.addEventListener("click", function () {
    var f = file.files && file.files[0];
    if (!f) { say("Choose a picture first.", true); return; }
    up.disabled = true;
    if (f.size > MAX_LOGO_BYTES) say("Shrinking picture\u2026", false);
    shrinkLogo(f)
      .then(function (body) {
        return fetch("/admin/brand/logo", { method: "POST", credentials: "same-origin", headers: { "content-type": "application/octet-stream", "x-ebp-csrf": csrf }, body: body });
      })
      .then(function (r) {
        return r.text().then(function (t) {
          var j = null; try { j = JSON.parse(t); } catch (e) {}
          if (r.status === 401) { signedOut(); throw new Error("Please sign in again."); }
          if (r.status === 413) throw new Error("That picture is too big. Use one under 500 KB.");
          if (!r.ok) throw new Error((j && j.error && j.error.message) || "The picture was not saved. Try again.");
          return j;
        });
      })
      .then(function (j) { renderBrand(j || {}); say2("Saved. Your logo is on the payment page now."); celebrate("dad", "Looking delicious!", "Your shop logo is live on checkout and pay pages."); })
      .catch(function (e) { up.disabled = false; say(e.message, true); });
  });
  row.appendChild(up);
  if (b.logo) {
    var rm = el("button", "Remove the logo", ""); rm.type = "button"; rm.id = "brand-logo-remove";
    rm.addEventListener("click", function () {
      api("POST", "/admin/brand/logo/remove", {}).then(function (j) { renderBrand(j || {}); say2("Removed. The payment page shows the standard look."); }).catch(function (e) { say(e.message, true); });
    });
    row.appendChild(rm);
  }
  box.appendChild(row);
  // Colour
  box.appendChild(el("h3", "Colour", ""));
  var col = document.createElement("input"); col.type = "color"; col.id = "brand-accent"; col.value = b.accent || "#ff8a00";
  box.appendChild(col);
  var cnote = el("p", "", "msg warn hidden"); cnote.id = "brand-contrast-note";
  box.appendChild(cnote);
  // Live checkout preview (updates as you edit the shop name or drag the colour picker)
  var pvBox = el("div", "", "brand-pv"); pvBox.id = "brand-preview";
  var pvHead = el("div", "", "brand-pv-head");
  var pvDot = null;
  if (b.logo && b.logo.indexOf("/brand/logo") === 0) {
    var pvImg = document.createElement("img"); pvImg.src = b.logo; pvImg.alt = ""; pvImg.className = "brand-pv-logo";
    pvHead.appendChild(pvImg);
  } else {
    pvDot = el("span", "", "brand-pv-dot");
    pvHead.appendChild(pvDot);
  }
  var pvName = el("span", b.store_name || "Your shop");
  pvHead.appendChild(pvName);
  nameInp.addEventListener("input", function () { pvName.textContent = nameInp.value.trim() || "Your shop"; });
  pvBox.appendChild(pvHead);
  pvBox.appendChild(el("div", "USD 10.00", "brand-pv-amt"));
  pvBox.appendChild(el("div", "about 15,000 sats", "muted"));
  var pvBtn = el("div", "Open in my wallet app", "brand-pv-btn"); pvBtn.id = "brand-preview-btn";
  pvBox.appendChild(pvBtn);
  box.appendChild(pvBox);
  function paintPreview(hex) {
    var a = /^#[0-9a-f]{6}$/i.test(hex) ? hex : "#ff8a00";
    var n = parseInt(a.slice(1), 16), r = (n >> 16) & 255, g = (n >> 8) & 255, bl = n & 255;
    var lum = (0.2126 * r + 0.7152 * g + 0.0722 * bl) / 255;
    var on = wcagOnAccent(a);
    var l = wcagLum(a);
    var ratio = on === "#ffffff" ? (1.05 / (l + 0.05)) : ((l + 0.05) / (DARK_INK_L + 0.05));
    pvBtn.style.background = a; pvBtn.style.color = on;
    if (pvDot) pvDot.style.background = a;
    if (lum > 0.88) {
      cnote.textContent = "This colour is very light and may look faint on white cards. A darker shade is easier to see.";
      cnote.classList.remove("hidden");
    } else if (ratio < 4.5) {
      cnote.textContent = "Button text contrast is below the recommended reading standard (4.5:1). A slightly darker or brighter shade is easier to read.";
      cnote.classList.remove("hidden");
    } else {
      cnote.classList.add("hidden");
    }
  }
  paintPreview(col.value);
  col.addEventListener("input", function () { paintPreview(col.value); });
  var row2 = el("div", "", "btns");
  var sv = el("button", "Save this colour", "primary"); sv.type = "button"; sv.id = "brand-accent-save";
  sv.addEventListener("click", function () {
    api("POST", "/admin/brand/accent", { accent: col.value }).then(function (j) {
      renderBrand(j || {});
      PL.accent = (j && j.accent && /^#[0-9a-f]{6}$/i.test(j.accent)) ? j.accent.toLowerCase() : null;
      delete FRESH.payLinks;
      if ($("pl-list-wrap")) renderPayLinksList();
      say2("Saved. Buttons on the payment page use your colour now.");
    }).catch(function (e) { say(e.message, true); });
  });
  row2.appendChild(sv);
  if (b.accent) {
    var rs = el("button", "Back to the standard orange", ""); rs.type = "button"; rs.id = "brand-accent-reset";
    rs.addEventListener("click", function () {
      api("POST", "/admin/brand/accent", { accent: null }).then(function (j) {
        renderBrand(j || {});
        PL.accent = null;
        delete FRESH.payLinks;
        if ($("pl-list-wrap")) renderPayLinksList();
        say2("Back to the standard orange.");
      }).catch(function (e) { say(e.message, true); });
    });
    row2.appendChild(rs);
  }
  box.appendChild(row2);
  box.appendChild(msg);
  function say2(t) { var m = $("brand-msg"); if (m) { m.textContent = t; m.className = "msg ok"; } }
}

var pendingScrollTarget = null;
function flushPendingScroll() {
  if (!pendingScrollTarget) return;
  var target = $(pendingScrollTarget);
  if (!target || target.offsetParent === null) return;
  // Wait until dynamic containers actually have children before consuming the scroll target.
  if ((pendingScrollTarget === "pl-orders-wrap" || pendingScrollTarget === "pl-list-wrap") && !target.childNodes.length) return;
  pendingScrollTarget = null;
  try { target.scrollIntoView({ behavior: "smooth", block: "start" }); } catch (x) {}
}
function updateConnectSubtitles(shopConfigured, customActiveCount, customTotalCount) {
  var wooSub = $("woo-fold-sub");
  if (wooSub && typeof shopConfigured === "boolean") {
    wooSub.textContent = (shopConfigured ? "Connected" : "Not set up yet")
      + " \u00b7 Server address, API key, shop notifications, and a test button.";
  }
  var customSub = $("custom-hooks-fold-sub");
  if (customSub && typeof customActiveCount === "number") {
    var prefix;
    if (customActiveCount > 0) {
      prefix = customActiveCount + " active";
      if (typeof customTotalCount === "number" && customTotalCount > customActiveCount) {
        prefix += " (" + (customTotalCount - customActiveCount) + " paused)";
      }
    } else if (typeof customTotalCount === "number" && customTotalCount > 0) {
      prefix = customTotalCount + " paused";
    } else {
      prefix = "None set up";
    }
    customSub.textContent = prefix + " \u00b7 Send signed paid notices to Zapier, n8n, Make, or your own script.";
  }
}

// Settings sections start folded; open the one a link or button is sending the owner to.
function openFold(id, scroll) {
  try {
    var e = $(id);
    var d = e && e.closest("details.fold");
    if (d) {
      d.open = true;
      if (scroll && !pendingScrollTarget) {
        d.scrollIntoView({ behavior: "smooth", block: "start" });
      }
    }
  } catch (x) {}
}
// Leaving Settings or Connect folds every section again, so coming back always starts tidy.
function foldSettings() {
  document.querySelectorAll("#v-set details").forEach(function (d) { d.open = false; });
  exFoldOpened = false;
}
function foldHooks() {
  document.querySelectorAll("#v-hooks details").forEach(function (d) { d.open = false; });
}
function show(name) {
  if (name !== "set") foldSettings();
  if (name !== "hooks") foldHooks();
  clearOneTimeSecrets({ keepHooks: name === "hooks", keepTwofa: name === "set", keepAlerts: name === "alerts", keepRecoveryCodes: true });
  if (name !== "alerts") phoneStepsWanted = false;
  views.forEach(function (v) { $("v-" + v).classList.toggle("hidden", v !== name); });
  var tabs = document.querySelectorAll("#tabs button");
  for (var i = 0; i < tabs.length; i++) {
    var active = tabs[i].getAttribute("data-v") === name;
    tabs[i].classList.toggle("on", active);
    if (active) tabs[i].setAttribute("aria-current", "page");
    else tabs[i].removeAttribute("aria-current");
  }
  if (!pendingScrollTarget) {
    try { window.scrollTo(0, 0); } catch (x) {}
  }
  if (name === "home") { PAGE.sweeps = 0; PAGE.upkeep = 0; loadHome(); cheerCheck(true); } else { if ($("fold-upkeep")) $("fold-upkeep").open = false; if ($("health-details") && !$("health-details").dataset.hasWarn) $("health-details").open = false; }
  if (name === "help") helpOnShow();
  if (name === "orders") { PAGE.orders = 0; loadOrders(); }
  if (name === "inv") { PAGE.inv = 0; staleLoad("invSettings", loadInvSettings); staleLoad("payLinks", loadPayLinks); loadInvList(); } else { var hadPlDrawer = !!(PL.creating || PL.buttonFor || PL.editingFor || PL.waitlistFor); invRequestedFold = null; PL.creating = false; PL.tpl = null; PL.createKind = "simple"; PL.buttonFor = null; PL.editingFor = null; PL.waitlistFor = null; PL.waitlistPage = 0; PL.msg = ""; PL.msgErr = false; if (hadPlDrawer && (PL.enabled || plNeedsAttentionWhenOff())) renderPayLinks(); invStopWatch(); if (INV.enabled && (PL.enabled || plNeedsAttentionWhenOff())) { if ($("fold-manual-inv")) $("fold-manual-inv").open = false; if ($("fold-inv-links")) $("fold-inv-links").open = false; } }
  if (name === "alerts") loadAlerts();
  if (name === "hooks") { PAGE.deliveries = 0; loadDeliveries(); loadKeylock(); loadCustomWebhooks(); }
  // The emergency answer is fetched ahead, so the section is usually ready when it is opened.
  if (name === "set") {
    PAGE.audit = 0; loadAudit(); loadPayout(); loadExit(true);
    if (OD.st && OD_BUSY.indexOf(OD.st.step) >= 0) loadAddress();
    else staleLoad("address", loadAddress);
    staleLoad("brand", loadBrand); staleLoad("branta", loadBranta);
    if ($("tf-codes")) openFold("tf-codes");
  } else odStopPoll();
  if (name === "home" || name === "alerts") {
    if (FRESH.phone && (Date.now() - FRESH.phone) < TAB_FRESH_MS && LAST_PHONE) {
      applyPhone(LAST_PHONE, false);
    } else {
      staleLoad("phone", loadPhone);
    }
  }
  if (name === "set") loadTwofa();
  else if (name === "home" || name === "hooks" || name === "alerts") staleLoad("twofa", loadTwofa);
  if (name === "home") staleLoad("recon", loadRecon);
}
function applyLoginPasskeyFirst() {
  var showFirst = !!(passkeyFirstLogin && passkeysCanSignIn());
  $("login-pk-first").classList.toggle("hidden", !showFirst);
  $("login-pk-first-moved").classList.add("hidden");
  $("login-form").classList.toggle("hidden", showFirst);
  $("login-pw-toggle").classList.toggle("hidden", !showFirst);
}
function clearSensitiveOnSignOut() {
  var secretInputs = document.querySelectorAll('input[type="password"], input[id$="-pw"], input[id$="-code"], #branta-key, #pw, #code, #kl-addr, #po-addr');
  for (var i = 0; i < secretInputs.length; i++) secretInputs[i].value = "";
  if ($("pw-new")) $("pw-new").type = "password";
  if ($("pw-new-show")) $("pw-new-show").textContent = "Show";
  if ($("po-pool-file")) $("po-pool-file").value = "";
  if ($("po-pool-file-info")) $("po-pool-file-info").textContent = "";
  if ($("doc-text")) { $("doc-text").value = ""; $("doc-text").classList.add("hidden"); }
  if ($("doc-btns")) $("doc-btns").classList.add("hidden");
  if ($("doc-box")) $("doc-box").classList.add("hidden");
  if (typeof resetPkInputs === "function") resetPkInputs();
  ["phone-home", "phone-set", "orders", "inv-list", "inv-out", "inv-links-body", "wh-list", "deliveries", "unmatched", "sweeps", "upkeep", "audit", "branta-card", "health", "balance", "home-analytics", "attention", "recon", "update", "twofa-prompt", "pause-card", "paused-card", "milestone", "cheer"].forEach(function (id) {
    if ($(id)) clear($(id));
  });
  ["milestone", "cheer", "paused-card", "twofa-prompt", "phone-home", "update", "test-prompt", "balance", "home-analytics", "recon", "attention-sec"].forEach(function (id) {
    if ($(id)) $(id).classList.add("hidden");
  });
}
function signedOut() {
  SESSION_EPOCH++;
  if (typeof updStop === "function") updStop();
  if (typeof UPD !== "undefined") UPD.busy = false;
  if (typeof verStop === "function") verStop();
  if (typeof odStopPoll === "function") odStopPoll();
  if (typeof invStopWatch === "function") invStopWatch();
  if (typeof exTimer !== "undefined" && exTimer) { clearInterval(exTimer); exTimer = null; }
  if (typeof exInflight !== "undefined") exInflight = false;
  if (typeof exLastAt !== "undefined") exLastAt = 0;
  if (typeof TEST_PROMPT_PAID !== "undefined") TEST_PROMPT_PAID = false;
  LAST_PHONE = null; LAST_VERSION = null;
  if (typeof HOME_AN !== "undefined") { HOME_AN.win = "d30"; HOME_AN.data = null; }
  Object.keys(GEN).forEach(function (k) { GEN[k]++; });
  clearFresh();
  twofaBusy = false;
  if (typeof PO !== "undefined") { PO.csvText = ""; PO.pool = null; }
  if (typeof ACCT !== "undefined") { ACCT.loaded = false; ACCT.by = {}; }
  clearOneTimeSecrets();
  clearSensitiveOnSignOut();
  if ($("twofa-card")) clear($("twofa-card"));
  var n = $("login-note");
  if (pwChanged) { n.textContent = "Password changed. Sign in with your new password."; n.classList.remove("hidden"); pwChanged = false; } else { n.classList.add("hidden"); }
  csrf = ""; twofaOn = false; twofaDeclined = false; paused = false; passkeysOn = false; passkeyFirstOn = false; loginPasskey = null;
  if (typeof CHEER !== "undefined") { CHEER.busy = false; CHEER.fails = 0; CHEER.nextAt = 0; }
  if (typeof decoratePasskeyInputs === "function") decoratePasskeyInputs();
  INV.enabled = false; INV.s = null; PL.enabled = false; PL.links = []; PL.orders = []; PL.loadErr = ""; PL.ordersErr = ""; PL.ordMsg = ""; PL.ordersOpenCount = 0; PL.ordersOpenPage = 0; PL.ordersHandledPage = 0; PL.ordersHandledOpen = false; PL.createKind = "simple"; PL.creating = false; PL.tpl = null; PL.buttonFor = null; PL.editingFor = null; PL.waitlistFor = null; PL.waitlistData = {}; PL.waitlistPage = 0; PL.buttonLabels = {}; PL.accent = null; PL.base = ""; PL.msg = ""; PL.msgErr = false; invDualMode = false; invRequestedFold = null; pendingScrollTarget = null;
  if ($("inv-badge")) { $("inv-badge").textContent = "0"; $("inv-badge").classList.add("hidden"); }
  if ($("woo-fold-sub")) $("woo-fold-sub").textContent = "Server address, API key, shop notifications, and a test button.";
  if ($("custom-hooks-fold-sub")) $("custom-hooks-fold-sub").textContent = "Send signed paid notices to Zapier, n8n, Make, or your own script.";
  if ($("deliv-fold-sub")) $("deliv-fold-sub").textContent = "Recent payment notifications sent to your shop and custom tools.";
  if ($("branta-sub")) $("branta-sub").textContent = "Let compatible customer wallets check your payment address before paying (optional paid service).";
  $("login-pk").classList.add("hidden"); $("login-pk-moved").classList.add("hidden"); $("code-box").classList.add("hidden"); $("code").value = ""; $("tabs").classList.add("hidden"); $("logout").classList.add("hidden");
  applyLoginPasskeyFirst(); show("login");
}
function signedIn(token, session) {
  clearFresh();
  csrf = token;
  if (session) {
    FRESH.twofa = Date.now();
    renderPause();
    renderPrompt();
  } else {
    staleLoad("twofa", loadTwofa);
  }
  staleLoad("invSettings", loadInvSettings);
  staleLoad("payLinks", loadPayLinks);
  renderSoundCard();
  $("tabs").classList.remove("hidden");
  $("logout").classList.remove("hidden");
  $("base").textContent = location.origin;
  show(location.hash === "#test" ? "orders" : "home");
  if (location.hash === "#test") { try { $("tp-sats").focus(); } catch (e) {} }
}

function boot() {
  fetch("/admin/session", { credentials: "same-origin" }).then(function (r) { return r.json(); }).then(function (s) {
    passkeyFirstLogin = !!s.passkey_first_login;
    if (s.authenticated) {
      twofaOn = !!s.twofa; twofaDeclined = !!s.twofa_declined; paused = !!s.paused; passkeysOn = !!s.passkeys; passkeyFirstOn = !!s.passkey_first;
      applyTwofa(twofaOn, twofaDeclined);
      decoratePasskeyInputs();
      return signedIn(s.csrf, s);
    }
    $("nopw").classList.toggle("hidden", !!s.password_set);
    applyLoginPasskeyFirst();
    show("login");
  }).catch(function () { applyLoginPasskeyFirst(); show("login"); });
}

$("login-form").addEventListener("submit", function (e) {
  e.preventDefault();
  $("login-err").classList.add("hidden");
  $("login-btn").disabled = true;
  var body = { password: $("pw").value };
  if (!$("code-box").classList.contains("hidden")) body.code = $("code").value;
  api("POST", "/admin/login", body).then(function (r) {
    if (r.code_required) {
      $("code-box").classList.remove("hidden"); $("code").focus();
      var moved = $("login-pk-moved");
      if (r.passkey_domain_moved) {
        moved.textContent = "You moved to a new web address, so passkeys from your old address won't work here. Sign in with your 6-digit authenticator app code (or a backup code), then go to Settings → Two-step sign-in to add a new passkey for this address.";
        moved.classList.remove("hidden");
      } else {
        moved.classList.add("hidden");
      }
      loginPasskey = r.passkey || null;
      $("login-pk").classList.toggle("hidden", !(loginPasskey && passkeysCanSignIn()));
      return;
    }
    $("pw").value = ""; $("code").value = ""; $("code-box").classList.add("hidden"); $("login-pk").classList.add("hidden"); $("login-pk-moved").classList.add("hidden"); loginPasskey = null; signedIn(r.csrf);
  })
    .catch(function (e) {
      var m = $("login-err");
      var keep = e && (e.network || e.status === 429 || (e.status && e.status >= 500) || /code/i.test(e.message || ""));
      m.textContent = keep ? e.message : "That password didn't work.";
      m.classList.remove("hidden");
    })
    .then(function () { $("login-btn").disabled = false; });
});
$("logout").addEventListener("click", function () { api("POST", "/admin/logout", {}).then(signedOut).catch(signedOut); });
document.querySelectorAll("#tabs button").forEach(function (b) { b.addEventListener("click", function () { show(b.getAttribute("data-v")); }); });
function copyFallback(text) {
  try {
    var ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.style.position = "fixed";
    ta.style.top = "-9999px";
    document.body.appendChild(ta);
    ta.select();
    var ok = document.execCommand && document.execCommand("copy");
    document.body.removeChild(ta);
    return !!ok;
  } catch (e) { return false; }
}
document.addEventListener("click", function (e) {
  var btn = e.target && e.target.closest ? e.target.closest("[data-copy]") : e.target;
  var id = btn && btn.getAttribute && btn.getAttribute("data-copy");
  if (!id || !$(id)) return;
  var txt = $(id).textContent || "";
  if (!txt) return;
  var label = btn.getAttribute("data-label") || btn.textContent;
  btn.setAttribute("data-label", label);
  function markCopied() {
    if (btn._copyTimer) clearTimeout(btn._copyTimer);
    btn.textContent = "Copied";
    btn._copyTimer = setTimeout(function () { btn._copyTimer = null; btn.textContent = label; }, 1500);
  }
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(txt).then(markCopied, function () { if (copyFallback(txt)) markCopied(); });
  } else if (copyFallback(txt)) {
    markCopied();
  }
});

// ---- Updates (Home tab: the Version row and the Update card) ----
// EBP never updates itself. With the update helper installed on the server
// (scripts/install-update-helper.sh), the owner can update from here: they
// decide twice (Start update, then Update now after seeing the signature result
// and both versions), and the second decision needs the admin password and, if
// two-step sign-in is on, a 6-digit code. Every check runs in the helper.
var UPD = { busy: false, waitId: "", target: "", timer: null, started: 0 };
var UPD_REASONS = {
  older: "This version is older than the one you run. EBP never goes backwards.",
  same_version: "You already run this version.",
  signature_failed: "The signature check failed: this image was not built and signed by this project's release workflow. Do not update, and tell the project.",
  digest_changed: "The release's image changed since you checked it. Press Start update to check it again.",
  commit_mismatch: "The release's files and its image come from different commits. Do not update, and tell the project.",
  no_commit: "The signature did not say which commit built the image, so the files could not be matched to it.",
  no_digest: "Could not download this release's image address from GitHub. Check that the server has internet, then try again later.",
  bad_digest: "The release's image address is not in the expected form, so it was not used.",
  no_cosign: "The signature checker could not be set up (it needs internet). Try again later, or update from the Console.",
  fetch_failed: "Could not reach GitHub to fetch the release files. Try again later.",
  no_tag: "This release's files are not on GitHub.",
  no_running_version: "The helper could not read which version runs now, so it refused (it never skips the check against going backwards). Try again in a minute.",
  arch: "The signed image is only built for x86-64 servers. Update from the Console: run cd /opt/ebp, then ./scripts/update.sh --from-source.",
  checkout_failed: "The EBP folder could not switch to the release's files (it may have local changes). Update from the Console to see why.",
  start_failed: "The new version did not start, so the old image setting was put back. In the Console run ./scripts/start.sh, then ask for help.",
  check_required: "Press Start update to check this release again before updating.",
  unexpected: "The update helper stopped before it finished. Try again in a minute."
};
function updReason(code) { return UPD_REASONS[code] || ("The update helper stopped (" + (code || "unknown reason") + ")."); }
function updLink(text, href) { var a = el("a", text); a.href = href; a.target = "_blank"; a.rel = "noopener noreferrer"; return a; }
function updStop() { if (UPD.timer) { clearTimeout(UPD.timer); UPD.timer = null; } }

function loadVersion() {
  return api("GET", "/api/v1/admin/version").then(function (v) {
    LAST_VERSION = v;
    renderVersionRow(v);
    if (!UPD.busy) renderUpdate(v);
  }).catch(function () { delete FRESH.version; if (!UPD.busy) retryCard($("update"), "We couldn't check for updates.", loadVersion); });
}

function renderVersionRow(v) {
  var h = $("health-details") || $("health");
  var r = el("div", "", "row"); r.id = "version-row";
  r.appendChild(el("span", "Version"));
  var right = el("span", v.current + (v.update_available && v.latest ? " · " : (v.check_enabled ? " · up to date" : "")));
  if (v.update_available && v.latest) {
    var a = el("a", "Update available"); a.href = "#update";
    a.addEventListener("click", function (e) { e.preventDefault(); $("update").scrollIntoView({ behavior: "smooth" }); });
    right.appendChild(a);
  }
  r.appendChild(right);
  var old = $("version-row"); if (old && old.parentNode) old.parentNode.removeChild(old);
  h.appendChild(r);
  var oldv = $("verify-line"); if (oldv && oldv.parentNode) oldv.parentNode.removeChild(oldv);
  var vl = verifyLine(v); if (vl) h.appendChild(vl);
  var fd = $("health-details");
  if (fd) {
    var st = v.verify_status && v.verify_status.version === v.current ? v.verify_status : null;
    if (VER.timer || (st && st.state !== "verified" && st.code !== "built_locally")) fd.open = true;
  }
}

// "Is this server running exactly its signed release?" The update helper (outside EBP) compares
// the image that is running with the one this project's release workflow signed for this
// version, and checks that signature. Only when the owner asks; it changes nothing.
var VER = { timer: null, until: 0, id: "" };
function verStop() { if (VER.timer) { clearTimeout(VER.timer); VER.timer = null; } }
function verifyLine(v) {
  if (!v.helper_can_verify) return null;
  var st = v.verify_status && v.verify_status.version === v.current ? v.verify_status : null;
  var box = el("div", "", "check verify"); box.id = "verify-line";
  var btn = el("button", st ? "Check again" : "Check that this server runs the real release", "linkish"); btn.type = "button"; btn.id = "verify-start";
  btn.addEventListener("click", verifyStart);
  var fresh = st && st.state === "checking" && (Date.now() / 1000 - st.at) < 300;
  if (st && st.state === "checking" && !fresh && !VER.timer) st = { state: "failed", code: "unexpected", digest: "", at: st.at };
  if (VER.timer || fresh) {
    box.appendChild(el("div", "Checking that this server runs its signed release. This takes up to a minute.", "muted"));
    if (!VER.timer) verifyPoll();
    return box;
  }
  if (!st) { box.appendChild(btn); return box; }
  var short = st.digest ? " (image " + st.digest.slice(0, 15) + "\u2026" + st.digest.slice(-6) + ")" : "";
  if (st.state === "verified") {
    box.appendChild(el("div", "\u2713 Runs exactly the signed " + v.current + " release" + short, "ok"));
    box.appendChild(el("div", "Checked " + new Date(st.at * 1000).toLocaleString() + ". A signature shows who built it, not that it has no bugs.", "muted"));
  } else if (st.code === "running_mismatch") {
    box.appendChild(el("div", "\u2715 This server is NOT running the signed " + v.current + " release", "bad"));
    box.appendChild(el("div", "Something changed the program this server runs. Pause new payments (Settings, Pause new payments), do not change any settings, and ask for help.", "muted"));
  } else if (st.code === "built_locally") {
    box.appendChild(el("div", "This server runs a copy built on this computer, so there is no signed release to compare it with.", "muted"));
  } else {
    box.appendChild(el("div", "! The check could not finish", "warn"));
    box.appendChild(el("div", st.code === "not_running" ? "The payment server was not running." : updReason(st.code), "muted"));
  }
  box.appendChild(btn);
  return box;
}
function verifyStart() {
  var b = $("verify-start"); if (b) b.disabled = true;
  api("POST", "/admin/update/verify", {}).then(function (r) {
    VER.id = (r && r.request_id) || ""; VER.until = Date.now() + 180000;
    verifyPoll();
    loadVersion();
  }).catch(function (e) {
    var l = $("verify-line"); if (b) b.disabled = false;
    if (l) { var m = el("div", e.message, "bad"); l.appendChild(m); }
  });
}
function verifyPoll() {
  verStop();
  var epoch = SESSION_EPOCH;
  if (!csrf) return;
  VER.timer = setTimeout(function () {
    VER.timer = null;
    if (epoch !== SESSION_EPOCH || !csrf) return;
    api("GET", "/api/v1/admin/version").then(function (v) {
      if (epoch !== SESSION_EPOCH || !csrf) return;
      var st = v.verify_status;
      var waiting = Date.now() < VER.until && (!st || st.state === "checking" || (VER.id && st.request_id && st.request_id !== VER.id));
      if (waiting) { VER.timer = setTimeout(function () { VER.timer = null; verifyPoll(); }, 0); }
      renderVersionRow(v);
    }).catch(function () { /* try again on the next look at Home */ });
  }, 3000);
}

var UPD_DISMISS_KEY = "ebp-update-dismissed";
function renderUpdate(v) {
  var u = $("update"); clear(u);
  var st = v.helper_status || null;
  // Just updated: say so once (for a day, or until dismissed), with the result.
  if (st && st.state === "done" && st.version === v.current && (Date.now() / 1000 - st.at) < 86400) {
    var dismissId = v.current + ":" + st.at;
    var dismissed = false;
    try { dismissed = localStorage.getItem(UPD_DISMISS_KEY) === dismissId; } catch (e) {}
    if (!dismissed) {
      u.classList.remove("hidden");
      var head = el("div", "", "upd-head");
      head.appendChild(el("strong", "Updated to version " + v.current, "ok"));
      head.appendChild(button("Dismiss", function () {
        try { localStorage.setItem(UPD_DISMISS_KEY, dismissId); } catch (e) {}
        u.classList.add("hidden");
      }, "small"));
      u.appendChild(head);
      u.appendChild(el("p", "The update finished. Check below that everything looks good before taking payments again.", "muted"));
    } else {
      u.classList.add("hidden");
    }
    if (!v.update_available) return;
    clear(u);
  }
  if (st && st.state === "failed") {
    u.classList.remove("hidden");
    u.appendChild(el("strong", "The last update did not finish", "bad"));
    u.appendChild(el("p", updReason(st.code)));
    if (!v.update_available) return;
  }
  if (!v.update_available || !v.latest) { if (!u.firstChild) u.classList.add("hidden"); return; }
  u.classList.remove("hidden");
  var L = v.latest;
  u.appendChild(el("strong", (L.security ? "Security update available: " : "Update available: ") + "version " + L.version, L.security ? "bad" : ""));
  u.appendChild(el("p", "You run " + v.current + ". Your server never updates itself; you choose when. " + (v.open_orders > 0 ? "You have " + v.open_orders + " open order(s); it is best to wait until they finish. " : "No open orders right now, so this is a good moment. ") + "Your data is backed up automatically before an update.", "muted"));
  if (/^https:\/\/github\.com\//.test(L.url)) u.appendChild(updLink("What changed in this version", L.url));
  if (v.host === "render") {
    u.appendChild(el("p", "To update: open your Render dashboard, choose this service, then Manual Deploy → Deploy latest commit.", "muted"));
    return;
  }
  if (!v.helper_version) {
    u.appendChild(el("p", "The one-tap update is not set up on this server. Open the option below to set it up or to update from the Console.", "muted"));
    u.appendChild(updFallback(L, true));
    return;
  }
  // A finished check for this exact version: show the comparison and the second decision.
  if (st && st.state === "ready" && st.code === "ok" && st.version === L.version && st.running === v.current && st.digest) {
    renderConfirm(v, st);
    return;
  }
  if (st && st.state === "refused" && st.version === L.version) {
    u.appendChild(el("p", "The last check was refused: " + updReason(st.code) + " Nothing was changed.", "bad"));
  }
  var btns = el("div", "", "btns");
  btns.appendChild(button("Start update", function (b) { startCheck(v, b); }, "primary"));
  u.appendChild(btns);
  u.appendChild(el("p", "Start update only checks the new version first (about a minute). Nothing changes until you confirm on the next screen.", "muted"));
  u.appendChild(updFallback(L, false));
}

// The Console commands, folded away: only for when the update from this page did not work.
function updFallback(L, needHelper) {
  var d = document.createElement("details");
  d.className = "updfold";
  d.appendChild(el("summary", "Did the automatic update fail? Tap here"));
  d.appendChild(el("p", "This is the backup way, for when the update button did not work or is not there.", "muted"));
  if (needHelper) {
    d.appendChild(el("p", "Install the update helper once, so this page can update the server from now on. Open your server's Console (at your hosting company), log in as root, and run these two lines, one at a time (/opt/ebp is where the server was set up; if you chose another folder, go there instead):", "muted"));
    d.appendChild(el("div", "cd /opt/ebp", "secret"));
    d.appendChild(el("div", "./scripts/install-update-helper.sh", "secret"));
    d.appendChild(el("p", "When it says the helper is installed, refresh this admin page to see the change: the Update card will then show a Start update button.", "muted"));
  }
  d.appendChild(el("p", "To update from the Console instead, run these three lines, one at a time. The second only checks the new version's signature; the third asks you to type yes before anything changes (/opt/ebp is where the server was set up; if you chose another folder, go there instead):", "muted"));
  d.appendChild(el("div", "cd /opt/ebp", "secret"));
  d.appendChild(el("div", "./scripts/update.sh --check " + L.version, "secret"));
  d.appendChild(el("div", "./scripts/update.sh " + L.version, "secret"));
  d.appendChild(el("p", "Afterwards, refresh this admin page to see the new version.", "muted"));
  return d;
}

// First decision: ask the helper to check, then wait for its answer.
function startCheck(v, b) {
  b.disabled = true;
  var u = $("update");
  api("POST", "/admin/update/check", { version: v.latest.version }).then(function (r) {
    UPD.busy = true; UPD.waitId = r.request_id; UPD.target = v.latest.version; UPD.started = Date.now();
    clear(u);
    u.appendChild(el("strong", "Checking version " + v.latest.version));
    u.appendChild(el("p", "The helper is checking the new version's signature with GitHub and Sigstore. This takes about a minute. Nothing changes yet.", "muted"));
    u.appendChild(button("Cancel", function () { updStop(); UPD.busy = false; loadVersion(); }, "small"));
    pollCheck();
  }).catch(function (e) { b.disabled = false; u.appendChild(el("p", e.message, "bad")); });
}
function pollCheck() {
  updStop();
  var epoch = SESSION_EPOCH;
  if (!csrf) { UPD.busy = false; return; }
  UPD.timer = setTimeout(function () {
    UPD.timer = null;
    if (epoch !== SESSION_EPOCH || !csrf) { UPD.busy = false; return; }
    api("GET", "/api/v1/admin/version").then(function (v) {
      if (epoch !== SESSION_EPOCH || !csrf) { UPD.busy = false; return; }
      var st = v.helper_status;
      if (st && st.request_id === UPD.waitId && st.state !== "checking") { UPD.busy = false; renderVersionRow(v); renderUpdate(v); return; }
      if (Date.now() - UPD.started > 4 * 60 * 1000) {
        UPD.busy = false; var u = $("update"); clear(u);
        u.appendChild(el("strong", "The update helper did not answer", "bad"));
        u.appendChild(el("p", "It may not be running. In your server's Console run: systemctl status ebp-update-helper.path. Nothing was changed.", "muted"));
        u.appendChild(button("Try again", function () { loadVersion(); }, "small"));
        return;
      }
      pollCheck();
    }).catch(function (e) {
      if (epoch !== SESSION_EPOCH || !csrf || (e && e.status === 401)) { UPD.busy = false; return; }
      if (Date.now() - UPD.started > 4 * 60 * 1000) {
        UPD.busy = false; var u = $("update"); clear(u);
        u.appendChild(el("strong", "The update helper did not answer", "bad"));
        u.appendChild(el("p", "Could not reach the server to check the update status. Try again in a minute.", "muted"));
        u.appendChild(button("Try again", function () { loadVersion(); }, "small"));
        return;
      }
      pollCheck();
    });
  }, 3000);
}

// The comparison and the second decision.
function renderConfirm(v, st) {
  var u = $("update"); clear(u); u.classList.remove("hidden");
  u.appendChild(el("strong", "Ready to update: please check, then confirm"));
  var cmp = el("div", "", "upd-compare");
  var now = el("div"); now.appendChild(el("span", "Now", "muted")); now.appendChild(el("strong", st.running || v.current));
  var neu = el("div"); neu.appendChild(el("span", "New", "muted")); neu.appendChild(el("strong", st.version));
  cmp.appendChild(now); cmp.appendChild(el("span", "→", "muted")); cmp.appendChild(neu);
  u.appendChild(cmp);
  u.appendChild(el("p", "✓ Signature OK: built and signed by this project's release workflow for v" + st.version + (st.commit ? ", from commit " + st.commit.slice(0, 12) : "") + ".", "ok"));
  u.appendChild(el("p", "Image (digest):", "muted"));
  u.appendChild(el("div", st.digest, "secret"));
  var repo = v.repo_url || "https://github.com/reya01/easy_bitcoin_payments";
  var links = el("p", "Inspect it further on GitHub: ", "muted");
  links.appendChild(updLink("the release page", (v.latest && /^https:\/\/github\.com\//.test(v.latest.url)) ? v.latest.url : repo + "/releases/tag/v" + st.version));
  links.appendChild(document.createTextNode(" (compare the digest and read the notes), and "));
  links.appendChild(st.run_url ? updLink("the workflow run that built and signed it", st.run_url) : updLink("the commit and its checks", repo + "/commit/" + st.commit));
  links.appendChild(document.createTextNode("."));
  u.appendChild(links);
  // Two promises the owner must make before the password box even matters. The server
  // refuses the update without both, so this is not only a reminder on the page.
  var pre = el("div", "", "warnbox");
  pre.appendChild(el("strong", "Before you update: two quick checks"));
  pre.appendChild(el("p", "An update restarts your server. If anything ever went wrong, a fresh backup and your 12 recovery words are what let you carry on.", "muted"));
  pre.appendChild(el("p", "1. Download a fresh backup", "ack-h"));
  var steps = el("ol", "", "ack-steps");
  var s1 = el("li", "Tap "); var ba = el("a", "Go to Download a backup"); ba.href = "#";
  ba.addEventListener("click", function (e) { e.preventDefault(); show("set"); openFold("fold-backup"); });
  s1.appendChild(ba); s1.appendChild(document.createTextNode(" (it opens in Settings)."));
  steps.appendChild(s1);
  steps.appendChild(el("li", "Type your admin password and tap Download encrypted backup."));
  steps.appendChild(el("li", "Save the file somewhere that is not this server: your phone's files, your computer, or cloud storage."));
  steps.appendChild(el("li", "Come back to Home. If it has been more than 30 minutes, tap Start update again."));
  pre.appendChild(steps);
  var l1 = el("label", "", "ack"); var c1 = document.createElement("input"); c1.type = "checkbox"; c1.id = "upd-ack-backup";
  l1.appendChild(c1); l1.appendChild(el("span", "I downloaded a fresh backup and saved it somewhere safe, outside this server."));
  pre.appendChild(l1);
  pre.appendChild(el("p", "2. Check your 12 recovery words", "ack-h"));
  pre.appendChild(el("p", "This server never stores or shows your 12 recovery words, so it cannot check them for you. They are the only way to get your money back if this server is lost. Find them now: the paper or the password manager where you saved them.", "muted"));
  var l2 = el("label", "", "ack"); var c2 = document.createElement("input"); c2.type = "checkbox"; c2.id = "upd-ack-seed";
  l2.appendChild(c2); l2.appendChild(el("span", "I still have my 12 recovery words saved somewhere safe, and I can find them."));
  pre.appendChild(l2);
  u.appendChild(pre);
  u.appendChild(field("upd-pw", "Your admin password", "password"));
  var cw = el("div"); cw.className = "needcode" + (twofaOn ? "" : " hidden");
  cw.appendChild(field("upd-code", "Code from your authenticator app", "tel", "6 digits"));
  u.appendChild(cw);
  var msg = el("p", "", "bad hidden");
  var btns = el("div", "", "btns");
  var both = function () { return c1.checked && c2.checked; };
  var go = button("Update now", function (b) {
    if (!both()) return;
    b.disabled = true; msg.classList.add("hidden");
    var body = { version: st.version, digest: st.digest, password: $("upd-pw").value, backup_ack: c1.checked, seed_ack: c2.checked };
    if (twofaOn) body.code = $("upd-code").value.trim();
    api("POST", "/admin/update/apply", body).then(function () {
      UPD.busy = true; UPD.target = st.version; UPD.started = Date.now();
      renderUpdating();
    }).catch(function (e) { b.disabled = !both(); msg.textContent = e.message; msg.classList.remove("hidden"); });
  }, "primary");
  go.disabled = true;
  var hint = el("p", "Tick both boxes above to turn on Update now.", "muted");
  var sync = function () { go.disabled = !both(); hint.classList.toggle("hidden", both()); };
  c1.addEventListener("change", sync); c2.addEventListener("change", sync);
  btns.appendChild(go);
  btns.appendChild(button("Cancel", function () { clear(u); u.classList.add("hidden"); }, "small"));
  u.appendChild(btns); u.appendChild(hint); u.appendChild(msg);
}

// Second decision made: the helper checks once more, then switches. EBP restarts.
function renderUpdating() {
  var u = $("update"); clear(u);
  u.appendChild(el("strong", "Updating to version " + UPD.target));
  u.appendChild(el("p", "The helper checks the release once more, then switches the server. The page reconnects by itself in about a minute; keep it open.", "muted"));
  pollApply();
}
function pollApply() {
  updStop();
  UPD.timer = setTimeout(function () {
    fetch("/api/v1/admin/version", { credentials: "same-origin", headers: { accept: "application/json" } })
      .then(function (r) { return r.ok ? r.json() : null; })
      .then(function (v) {
        var st = v && v.helper_status;
        if (v && v.current === UPD.target) {
          updStop(); UPD.busy = false;
          var u = $("update"); clear(u);
          u.appendChild(el("strong", "Updated to version " + UPD.target, "ok"));
          u.appendChild(el("p", "Done. This page now reloads to show the new version. If it asks you to sign in, sign in again.", "muted"));
          setTimeout(function () { location.reload(); }, 3000);
          return;
        }
        if (st && (st.state === "refused" || st.state === "failed") && st.version === UPD.target) {
          updStop(); UPD.busy = false;
          var u2 = $("update"); clear(u2);
          u2.appendChild(el("strong", st.state === "refused" ? "Update refused" : "The update did not finish", "bad"));
          u2.appendChild(el("p", updReason(st.code) + (st.state === "refused" ? " Nothing was changed." : "")));
          u2.appendChild(button("Back", function () { loadVersion(); }, "small"));
          return;
        }
        if (Date.now() - UPD.started > 6 * 60 * 1000) {
          updStop(); UPD.busy = false;
          var u3 = $("update"); clear(u3);
          u3.appendChild(el("strong", "This is taking longer than expected", "bad"));
          u3.appendChild(el("p", "Check again in a minute. If Home still does not show the new version, in your server's Console look at: cat updates/status/last-run.log", "muted"));
          u3.appendChild(button("Check again", function () { loadVersion(); }, "small"));
          return;
        }
        pollApply();
      })
      .catch(function () { pollApply(); });
  }, 3000);
}

// ---- Weekly check against your own wallet ----
// Dollars per bitcoin, from the server (null = unknown or turned off). Used where an amount is
// judged in dollars (the "is this a large invoice?" question), not for showing money.
var USD = null;
// The owner's own currency for showing money next to sats: {code, rate} from the server, or null
// when its price is unknown (then only sats are shown). Display only; chosen in Settings.
var FIAT = null;
// The server's whole answer about it ({code, source, per_btc, choices}), for Settings.
var DISPLAY = null;
var CUR_NAMES = { USD: "US dollar", EUR: "Euro", GBP: "British pound", CHF: "Swiss franc", CAD: "Canadian dollar", AUD: "Australian dollar", JPY: "Japanese yen" };
// Settings, "Your currency": which money Home shows next to sats. Display only: what customers
// pay, how orders are priced and the bookkeeping files do not change.
var CUR_SAVED = null;
function renderCurrency(msg) {
  var box = $("cur-card"); if (!box) return;
  // Home redraws this after a save: keep the "Saved" line for a few seconds.
  if (msg) CUR_SAVED = { text: msg, until: Date.now() + 8000 };
  else if (CUR_SAVED && Date.now() < CUR_SAVED.until) msg = CUR_SAVED.text;
  clear(box);
  var d = DISPLAY;
  if (!d || !d.choices) { box.appendChild(el("p", "This server is too old to choose a currency. Update it from Home first.", "muted")); return; }
  var name = function (c) { return (CUR_NAMES[c] || c) + " (" + c + ")"; };
  if ($("cur-sub")) $("cur-sub").textContent = "Showing " + name(d.code) + " next to sats.";
  var auto = d.source === "shop" ? "Automatic: " + name(d.code) + ", the currency your shop's orders are priced in"
    : d.source === "default" ? "Automatic: US dollar until your shop has orders in a currency" : "Automatic (your shop's currency)";
  box.appendChild(el("p", "Pick the money shown next to sats on Home, in invoices and in messages here. It only changes what you see: what customers pay, how your orders are priced and your bookkeeping files stay the same."));
  var lab = el("label", "Show amounts in"); lab.htmlFor = "cur-select";
  var sel = document.createElement("select"); sel.id = "cur-select";
  var o = document.createElement("option"); o.value = ""; o.textContent = auto; sel.appendChild(o);
  d.choices.forEach(function (c) { var x = document.createElement("option"); x.value = c; x.textContent = name(c); sel.appendChild(x); });
  sel.value = d.source === "chosen" ? d.code : "";
  box.appendChild(lab); box.appendChild(sel);
  var note = el("p", "", "msg" + (msg ? " ok" : " hidden")); note.id = "cur-msg"; if (msg) note.textContent = msg;
  if (!(d.per_btc > 0)) { note.className = "msg warn"; note.textContent = "There is no recent bitcoin price for " + d.code + " right now, so only sats are shown until there is."; }
  box.appendChild(note);
  sel.addEventListener("change", function () {
    sel.disabled = true;
    api("POST", "/admin/display-currency", { currency: sel.value || null }).then(function (j) {
      DISPLAY = j; FIAT = j && j.per_btc > 0 ? { code: j.code, rate: Number(j.per_btc) } : null;
      renderCurrency("Saved. Amounts now show in " + name(j.code) + ".");
      loadHome();
    }).catch(function (e) { sel.disabled = false; var m = $("cur-msg"); if (m) { m.textContent = e.message; m.className = "msg bad"; } });
  });
}
var PRICE_SOURCES = null;
var SRC_SAVED = null;
function renderPriceSources(msg) {
  var box = $("src-card"); if (!box) return;
  if (msg) SRC_SAVED = { text: msg, until: Date.now() + 8000 };
  else if (SRC_SAVED && Date.now() < SRC_SAVED.until) msg = SRC_SAVED.text;
  clear(box);
  var cfg = PRICE_SOURCES;
  if (!cfg || !cfg.choices) { box.appendChild(el("p", "This server is too old to choose price sources here. Update it from Home first.", "muted")); return; }
  var minN = Number(cfg.min_sources || 2);
  var active = Array.isArray(cfg.active) ? cfg.active : [];
  var total = cfg.choices.length;
  if ($("src-sub")) {
    $("src-sub").textContent = active.length === total
      ? "Using all " + total + " public price sources."
      : "Using " + active.length + " of " + total + " public price sources.";
  }
  box.appendChild(el("p", "Your payment server asks these public websites every 10 minutes and takes the middle price. Pick at least " + minN + " so one wrong website can never set the price."));
  var list = el("div", "", "src-list");
  var checks = [];
  cfg.choices.forEach(function (c) {
    var lab = document.createElement("label"); lab.className = "src-opt";
    var cb = document.createElement("input"); cb.type = "checkbox"; cb.value = c.id;
    cb.checked = active.indexOf(c.id) !== -1;
    var tx = el("span", "", "sn");
    tx.appendChild(el("span", c.label, "stitle"));
    if (c.note) tx.appendChild(el("span", c.note, "snote"));
    lab.appendChild(cb); lab.appendChild(tx);
    list.appendChild(lab);
    checks.push(cb);
  });
  box.appendChild(list);
  var note = el("p", "", "msg" + (msg ? " ok" : " hidden")); note.id = "src-msg"; if (msg) note.textContent = msg;
  box.appendChild(note);
  var btns = el("div", "", "btns");
  var save = el("button", "Save sources", "primary"); save.type = "button"; save.id = "src-save";
  var reset = el("button", "Use all " + total); reset.type = "button"; reset.id = "src-reset";
  btns.appendChild(save);
  if (cfg.custom || active.length !== total) btns.appendChild(reset);
  box.appendChild(btns);
  function picked() { return checks.filter(function (c) { return c.checked; }).map(function (c) { return c.value; }); }
  function sync() {
    var p = picked();
    var ok = p.length >= minN;
    save.disabled = !ok;
    if (!ok) {
      note.className = "msg warn";
      note.textContent = "Choose at least " + minN + " sources so one wrong website can never set the price.";
    } else if (!msg) {
      note.className = "msg hidden";
      note.textContent = "";
    }
  }
  checks.forEach(function (cb) { cb.addEventListener("change", function () { msg = ""; sync(); }); });
  sync();
  save.addEventListener("click", function () {
    var p = picked();
    if (p.length < minN) { sync(); return; }
    save.disabled = true; reset.disabled = true;
    api("POST", "/admin/price-sources", { sources: p }).then(function (j) {
      PRICE_SOURCES = j;
      renderPriceSources("Saved. Price sources updated.");
      loadHome();
    }).catch(function (e) {
      save.disabled = false; reset.disabled = false;
      note.className = "msg bad"; note.textContent = e.message;
    });
  });
  reset.addEventListener("click", function () {
    save.disabled = true; reset.disabled = true;
    api("POST", "/admin/price-sources", { sources: null }).then(function (j) {
      PRICE_SOURCES = j;
      renderPriceSources("Back to the default price sources.");
      loadHome();
    }).catch(function (e) {
      save.disabled = false; reset.disabled = false;
      note.className = "msg bad"; note.textContent = e.message;
    });
  });
}
// "€0.38" for an amount in sats, in the owner's currency at the given (or Home's) price; "" when
// no price is known. Below the smallest coin it says "<€0.01" ("<¥1" for yen).
var FIAT_FMT = Object.create(null);
var FIAT_FMT_KEYS = 0;
function fiatFmt(code) {
  if (Object.prototype.hasOwnProperty.call(FIAT_FMT, code)) return FIAT_FMT[code];
  if (FIAT_FMT_KEYS >= 64) { FIAT_FMT = Object.create(null); FIAT_FMT_KEYS = 0; }
  FIAT_FMT_KEYS++;
  try {
    var f = new Intl.NumberFormat("en-US", { style: "currency", currency: code });
    var dp = f.resolvedOptions().maximumFractionDigits;
    var least = Math.pow(10, -dp);
    return (FIAT_FMT[code] = { f: f, least: least, minText: "<" + f.format(least) });
  } catch (e) {
    return (FIAT_FMT[code] = null);
  }
}
function fiatOf(n, code, rate) {
  code = code || (FIAT && FIAT.code); rate = rate || (FIAT && FIAT.rate);
  n = Math.abs(Number(n));
  if (!code || !(rate > 0) || !isFinite(n)) return "";
  var entry = fiatFmt(code);
  if (!entry) return "";
  var v = n / 1e8 * rate;
  return v > 0 && v < entry.least ? entry.minText : entry.f.format(v);
}
// "1,000 sats ($0.40)". Same wording rules as the checkout page and the server's messages.
function fmtSats(n) {
  n = Number(n);
  var out = n.toLocaleString("en-US") + " sats", txt = fiatOf(n);
  return txt ? out + " (" + txt + ")" : out;
}
function loadRecon() {
  return api("POST", "/admin/reconcile/status", {}).then(function (r) {
    var box = $("recon"); clear(box);
    // Stay completely hidden until a weekly check is actually due so Home stays calm.
    if (!r.due || (!r.paid_orders && !r.swept_sats)) { box.classList.add("hidden"); return; }
    box.classList.remove("hidden");
    box.appendChild(el("strong", "Time for your weekly wallet check", "bad"));
    var days = r.days + " days";
    if (r.swept_sats > 0) {
      box.appendChild(el("p", "Open your own wallet. Does it show about " + fmtSats(r.swept_sats) + " received from this server in the last " + days + "?"));
    } else {
      box.appendChild(el("p", "This server says it has not sent anything on to your wallet in the last " + days + ". Open your own wallet and check that nothing arrived from it either."));
    }
    box.appendChild(el("p", "This is the one check that does not depend on this server telling the truth. Payments are sent on in batches, so the amount in your wallet can lag a little behind your orders.", "muted"));
    box.appendChild(el("p", "For reference: in the last " + days + " this server marked " + r.paid_orders + " order" + (r.paid_orders === 1 ? "" : "s") + " paid (" + fmtSats(r.paid_sats) + ").", "muted"));
    if (r.last_checked_at) box.appendChild(el("p", "Last checked " + when(r.last_checked_at * 1000) + ".", "muted"));
    var btns = el("div", "", "btns");
    var ok = el("button", "I checked: it matches", "primary"); ok.type = "button";
    ok.addEventListener("click", function () { ok.disabled = true; api("POST", "/admin/reconcile/done", {}).then(function () { loadRecon(); celebrate("judge", "Order in the Bitcoin court!", "Weekly wallet check all squared away."); }).catch(function () { ok.disabled = false; }); });
    btns.appendChild(ok);
    box.appendChild(btns);
    var d = document.createElement("details");
    d.appendChild(el("summary", "It doesn't match"));
    d.appendChild(el("p", "1. On your payment server, open Settings and press \"Pause new payments\". Then on your WooCommerce site, turn off the Bitcoin payment method (WooCommerce: Settings, Payments, Bitcoin, untick Enable).", "muted"));
    d.appendChild(el("p", "2. Do not delete anything on the server; it may help work out what happened.", "muted"));
    var p3 = el("p", "3. Turn the server off at your hosting company, then follow ", "muted");
    p3.appendChild(docLink("wrong", "\"If something looks wrong\""));
    p3.appendChild(document.createTextNode(" before you do anything else. Never type your recovery words anywhere while fixing this."));
    d.appendChild(p3);
    box.appendChild(d);
  }).catch(function () { delete FRESH.recon; retryCard($("recon"), "We couldn't load your weekly wallet check.", loadRecon); });
}

// ---- Phone alerts (optional, via the free ntfy app) ----
function phoneBtn(label, fn, plain) {
  var b = el("button", label); b.type = "button"; if (plain) b.className = "plain";
  b.addEventListener("click", function () { b.disabled = true; fn(b); });
  return b;
}
function phoneAct(path, body, done) {
  api("POST", path, body || {}).then(function (r) { done(null, r); }).catch(function (e) { done(e); });
}
// A folded row like the ones in Settings: a title and one sentence, closed until it is pressed.
function phoneFold(id, title, sentence) {
  var d = document.createElement("details"); d.className = "fold"; d.id = id;
  var sm = document.createElement("summary"), fx = el("span", "", "fx");
  fx.appendChild(el("span", title, "ft")); fx.appendChild(el("span", sentence, "fs"));
  sm.appendChild(fx); d.appendChild(sm);
  return d;
}
var phoneTopicChanged = false;
// True from the moment the owner asks for the phone steps (Set up, or a new topic) until they leave
// the Alerts tab. Opening the tab draws the rows again, and without this the row they just asked
// for would be drawn closed.
var phoneStepsWanted = false;
function renderPhone(box, a, onHome) {
  clear(box);
  // The Alerts tab shows the question and the "off" note in a card; once alerts are on it shows
  // three folded rows instead, and the rows are the cards.
  if (!onHome) box.classList.add("card");
  if (a.state === "undecided") {
    box.appendChild(el("strong", "Get alerts on your phone?"));
    box.appendChild(el("p", "If something needs you (the payment wallet is unreachable, a payment can't be matched to an order, a withdrawal fails) we can send a short message to your phone. Messages never contain amounts or addresses. It's free and takes about a minute.", "muted"));
    var btns = el("div", "", "btns");
    // Home only asks the question. The steps (topic name, test alert) live in
    // Settings, so after "Set up" we take the owner there instead of letting the card vanish.
    var hmsg = el("p", "", "msg hidden"); hmsg.id = onHome ? "phone-home-msg" : "phone-set-msg";
    var both = [];
    function hfail(e) {
      both.forEach(function (x) { x.disabled = false; });
      hmsg.className = "msg bad"; hmsg.textContent = (e && e.message) ? e.message : "That didn't work. Please try again.";
    }
    var yes = phoneBtn("Set up phone alerts", function () {
      both.forEach(function (x) { x.disabled = true; });
      phoneAct("/admin/alerts/enable", {}, function (e) {
        if (e) return hfail(e);
        loadPhone(true);
      });
    });
    var no = phoneBtn("No thanks", function () {
      both.forEach(function (x) { x.disabled = true; });
      phoneAct("/admin/alerts/disable", {}, function (e) { if (e) return hfail(e); loadPhone(); });
    }, true);
    both.push(yes, no);
    btns.appendChild(yes); btns.appendChild(no);
    box.appendChild(btns);
    box.appendChild(hmsg);
    return;
  }
  if (onHome) return;
  if (a.state === "off") {
    box.appendChild(el("p", "Phone alerts are off. You will only see problems when you open this dashboard.", "muted"));
    var offMsg = el("p", "", "msg hidden"); offMsg.id = "phone-off-msg";
    var b2 = el("div", "", "btns");
    b2.appendChild(phoneBtn("Turn phone alerts on", function (btn) {
      offMsg.className = "msg hidden";
      phoneAct("/admin/alerts/enable", {}, function (e) {
        if (e) {
          btn.disabled = false;
          offMsg.className = "msg bad";
          offMsg.textContent = e.message || "That didn't work. Please try again.";
          return;
        }
        loadPhone();
      });
    }));
    box.appendChild(b2);
    box.appendChild(offMsg);
    return;
  }
  box.classList.remove("card");
  var host = a.server.replace(/^https?:\/\//, "");
  // Three rows, all closed until the owner opens one (like Settings): the phone steps, an own ntfy
  // server, a new topic name. Each row holds its own boxes and messages, so nothing it needs sits
  // inside another row that may be closed.
  var main = phoneFold("phone-main", "Connect your phone and test it", "Install the ntfy app, add your topic name, send a test alert, and choose what you hear about.");
  if (phoneStepsWanted && !onHome) main.open = true;
  var m = el("div", "", "card"); main.appendChild(m);
  box.appendChild(main);
  m.appendChild(el("p", "1. On your phone, install the free \"ntfy\" app (App Store or Google Play).", "muted"));
  m.appendChild(el("p", "2. Open it, tap +, and type this topic name exactly (press \"Show topic name\" to see it)" + (a.server !== a.default_server ? ", and use the server " + host : "") + ":", "muted"));
  // The topic name is a secret: anyone who knows it can read the alerts. It stays hidden until the
  // owner presses Show, and is hidden again every time this section is drawn (opening the tab,
  // saving a server, a new topic), so a screenshot or a shared screen does not give it away. While
  // it is hidden the name is not on the page at all, only dots; Copy uses the name kept here.
  var topicDots = "\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022";
  var topicShown = false;
  var t = el("div", topicDots, "secret"); t.id = "phone-topic"; m.appendChild(t);
  var trow = el("div", "", "btns");
  var showTopic = el("button", "Show topic name"); showTopic.type = "button"; showTopic.id = "phone-topic-show";
  showTopic.addEventListener("click", function () {
    topicShown = !topicShown;
    t.textContent = topicShown ? a.topic : topicDots;
    showTopic.textContent = topicShown ? "Hide topic name" : "Show topic name";
  });
  var c = el("button", "Copy"); c.type = "button"; c.id = "phone-topic-copy";
  c.addEventListener("click", function () {
    if (navigator.clipboard) navigator.clipboard.writeText(a.topic).then(function () { c.textContent = "Copied"; });
  });
  trow.appendChild(showTopic); trow.appendChild(c); m.appendChild(trow);
  m.appendChild(el("p", "Keep this topic private: anyone who knows it could read your alerts. It stays hidden here until you press Show, so a screenshot or a shared screen does not give it away.", "muted"));
  // Kept through re-draws (opening the tab draws it again) until a test alert gets through or
  // alerts are turned off, so the "subscribe now" note cannot vanish before it is read.
  if (phoneTopicChanged) {
    var moved = el("p", "This is your NEW topic name. Your phone is not getting alerts yet: open \"Connect your phone and test it\" below, press \"Show topic name\", subscribe to it in the ntfy app now, then press \"Send a test alert\". The old topic name was told that alerts moved and is silent from now on.", "msg bad");
    moved.id = "phone-moved";
    // Outside the rows, so it stays in view even while they are closed.
    box.insertBefore(moved, main);
  }
  var link = "ntfy://" + host + "/" + a.topic;
  var q = el("p", "On the same phone as the ntfy app, you can instead tap: ", "muted");
  // No href: an address holding the topic would show in a computer browser's status bar on hover.
  // The address is only made when the link is pressed.
  var ln = el("a", "open in ntfy"); ln.id = "phone-open-ntfy";
  ln.setAttribute("role", "link"); ln.tabIndex = 0; ln.style.cursor = "pointer";
  function openNtfy(ev) {
    if (ev.type === "keydown" && ev.key !== "Enter") return;
    ev.preventDefault(); window.location.href = link;
  }
  ln.addEventListener("click", openNtfy); ln.addEventListener("keydown", openNtfy);
  q.appendChild(ln);
  m.appendChild(q);
  var msg = el("p", "", "msg hidden"); msg.id = "phone-msg";
  var row2 = el("div", "", "btns");
  row2.appendChild(phoneBtn("Send a test alert", function (b) {
    phoneAct("/admin/alerts/test", {}, function (e) {
      b.disabled = false; msg.classList.remove("hidden");
      msg.className = "msg " + (e ? "bad" : "ok");
      msg.textContent = e ? e.message : "Sent. It should appear on your phone in a few seconds.";
      if (!e) { phoneTopicChanged = false; var mv = $("phone-moved"); if (mv) mv.remove(); celebrate("satoshi", "Satoshi approves!", "Test alert sent straight to your phone."); }
    });
  }));
  // Turning working alerts off asks for a code, but only while two-step sign-in is on (the box is
  // hidden otherwise, like the others). The own-server row has its own code box.
  var cw = field("phone-code", "Code from your authenticator app (needed to turn alerts off)", "tel", "6 digits");
  cw.className = "needcode" + (twofaOn ? "" : " hidden");
  function phoneCode() { var i = $("phone-code"); return i ? i.value : ""; }
  m.appendChild(cw);
  row2.appendChild(phoneBtn("Turn phone alerts off", function (b) {
    phoneAct("/admin/alerts/disable", { code: phoneCode() }, function (e) {
      if (e) { b.disabled = false; msg.classList.remove("hidden"); msg.className = "msg bad"; msg.textContent = e.message; } else { phoneTopicChanged = false; loadPhone(); }
    });
  }, true));
  m.appendChild(row2);
  m.appendChild(msg);
  var al = document.createElement("label"); al.textContent = "Tell me about payments and invoices"; al.setAttribute("for", "phone-activity"); m.appendChild(al);
  var sel = document.createElement("select"); sel.id = "phone-activity";
  [["daily", "Once a day (recommended)"], ["each", "Every payment or invoice"], ["off", "Not at all"]].forEach(function (o) {
    var op = document.createElement("option"); op.value = o[0]; op.textContent = o[1]; if (a.activity === o[0]) op.selected = true; sel.appendChild(op);
  });
  sel.addEventListener("change", function () {
    phoneAct("/admin/alerts/activity", { mode: sel.value }, function (e) {
      msg.classList.remove("hidden"); msg.className = "msg " + (e ? "bad" : "ok");
      msg.textContent = e ? e.message : "Saved. These messages only say how many payments arrived, never amounts.";
    });
  });
  m.appendChild(sel);
  m.appendChild(el("p", "Once a day means one short message, and only on days with payments or paid invoices. It reminds you to compare with your own wallet. Messages never contain amounts or addresses.", "muted"));
  var wk = document.createElement("label"); wk.style.display = "block"; wk.style.margin = "12px 0";
  var wb = document.createElement("input"); wb.type = "checkbox"; wb.id = "phone-weekly"; wb.checked = a.weekly !== "off";
  wk.appendChild(wb); wk.appendChild(document.createTextNode(" A short summary every Monday: how many payments and transfers, and whether anything needs you"));
  wb.addEventListener("change", function () {
    phoneAct("/admin/alerts/weekly", { on: wb.checked }, function (e) {
      msg.classList.remove("hidden"); msg.className = "msg " + (e ? "bad" : "ok");
      msg.textContent = e ? e.message : (wb.checked ? "Saved. The summary comes on Monday afternoon (UTC), counts only." : "Saved. No Monday summary.");
      if (e) wb.checked = !wb.checked;
    });
  });
  m.appendChild(wk);
  var own = phoneFold("phone-ownserver", "Use my own ntfy server (advanced)", "Only if you run your own ntfy server instead of the free one.");
  var ob = el("div", "", "card"); own.appendChild(ob);
  ob.appendChild(field("phone-server", "Your ntfy server address", "text", "https://ntfy.example.com"));
  var ocw = field("phone-server-code", "Code from your authenticator app", "tel", "6 digits");
  ocw.className = "needcode" + (twofaOn ? "" : " hidden");
  ob.appendChild(ocw);
  var omsg = el("p", "", "msg hidden"); omsg.id = "phone-server-msg";
  var obtn = el("div", "", "btns");
  obtn.appendChild(phoneBtn("Save server", function (b) {
    omsg.className = "msg hidden";
    phoneAct("/admin/alerts/enable", { server: $("phone-server").value, code: $("phone-server-code").value }, function (e) {
      b.disabled = false;
      if (e) { omsg.className = "msg bad"; omsg.textContent = e.message; } else loadPhone();
    });
  }, true));
  ob.appendChild(obtn); ob.appendChild(omsg);
  box.appendChild(own);
  // A new topic name, for when the old one got out (a screenshot, a shared screen) or a lost phone
  // is still subscribed. It stops alerts reaching the phone until it subscribes again, so the
  // warning comes first and nothing happens until the owner presses the second, red button.
  var ntf = phoneFold("phone-newtopic", "Make a new topic name", "If the old name got out, or a phone was lost.");
  var nt = el("div", "", "card"); ntf.appendChild(nt);
  nt.appendChild(el("p", "Warning: your phone will stop getting alerts until you subscribe it to the new name. Do it on your phone right after you press the button, and then press \"Send a test alert\". We send one last message to the old topic saying that alerts moved, and nothing more after that, so anyone who knew the old name hears nothing from now on.", "msg bad"));
  nt.appendChild(el("p", "If you do nothing after pressing it, you will not hear about problems with your payments on your phone. You will only see them here.", "muted"));
  var nrow = el("div", "", "btns");
  var ask = phoneBtn("Make a new topic name", function (b) {
    b.disabled = false; ask.classList.add("hidden"); sure.classList.remove("hidden");
  }, true);
  nrow.appendChild(ask);
  nt.appendChild(nrow);
  // The same three things, in the same order, as the payout address and the other protected
  // actions: the admin password, then the code from the authenticator app (only while two-step
  // sign-in is on; "Use a passkey instead" appears under it by itself), then the buttons.
  var sure = el("div", "", "hidden"); sure.id = "phone-newtopic-box";
  var pwf = field("nt-pw", "Admin password", "password");
  pwf.querySelector("input").autocomplete = "current-password";
  sure.appendChild(pwf);
  var ncw = el("div"); ncw.className = "needcode" + (twofaOn ? "" : " hidden");
  ncw.appendChild(field("nt-code", "Code from your authenticator app (or a backup code)", "tel", "6 digits"));
  sure.appendChild(ncw);
  var nmsg = el("p", "", "msg hidden"); nmsg.id = "phone-newtopic-msg";
  var nbtns = el("div", "", "btns");
  var go = phoneBtn("Yes, change it: I will subscribe my phone to the new name now", function (b) {
    nmsg.className = "msg hidden";
    phoneAct("/admin/alerts/new-topic", { admin_password: $("nt-pw").value, code: $("nt-code").value.trim() }, function (e) {
      if (e) { b.disabled = false; nmsg.className = "msg bad"; nmsg.textContent = e.message; return; }
      phoneTopicChanged = true; loadPhone(true);
    });
  });
  go.id = "phone-newtopic-go";
  var cancel = phoneBtn("Cancel", function (b) {
    b.disabled = false; nmsg.className = "msg hidden";
    $("nt-pw").value = ""; pkShowCodeBox($("nt-code"), true);
    sure.classList.add("hidden"); ask.classList.remove("hidden");
  }, true);
  nbtns.appendChild(go); nbtns.appendChild(cancel);
  sure.appendChild(nbtns); sure.appendChild(nmsg);
  nt.appendChild(sure);
  box.appendChild(ntf);
}
var LAST_PHONE = null;
function applyPhone(a, openSteps) {
  LAST_PHONE = a;
  var h = $("phone-home"), s = $("phone-set");
  renderPhone(h, a, true);
  h.classList.toggle("hidden", a.state !== "undecided");
  renderPhone(s, a, false);
  if (openSteps && a.state === "on") {
    // Pressing Set up (or making a new topic) is the owner asking for the steps, so that row opens;
    // every other time the three rows start closed.
    phoneStepsWanted = true;
    show("alerts"); var pm = $("phone-main"); if (pm) pm.open = true;
    try { s.scrollIntoView({ block: "start" }); } catch (e) {}
  }
}
function loadPhone(openSteps) {
  return api("POST", "/admin/alerts/status", {}).then(function (a) {
    FRESH.phone = Date.now();
    applyPhone(a, openSteps);
  }).catch(function () {
    delete FRESH.phone;
    retryCard($("phone-home"), "We couldn't check your alert settings.", loadPhone);
    retryCard($("phone-set"), "We couldn't check your alert settings.", loadPhone);
  });
}

var pwChanged = false;
var EBP_MODE = "";
var KIND = { sweep: "Transfer to your wallet", sweep_ark: "Transfer to your wallet (Ark)", sweep_onchain: "Transfer to your wallet (on-chain)", sweep_refused: "Transfer blocked: payout address problem", renew: "Routine wallet upkeep", consolidate: "Tidy-up", offboard: "Withdrawal", exit_start: "Emergency withdrawal started", exit_claim: "Emergency withdrawal sent to your address", exit_leftover: "Fee money sent back" };
// Optional first-payment check on Home: shown until one payment has been paid
// or the owner skips it. Never blocks anything. "Skip" is remembered only in this browser.
var TEST_SKIP_KEY = "ebp_test_payment_skipped";
var TEST_PROMPT_PAID = false;
function testSkipped() { try { return localStorage.getItem(TEST_SKIP_KEY) === "1"; } catch (e) { return false; } }
function loadTestPrompt(paymentsCounted) {
  var c = $("test-prompt");
  if (testSkipped() || TEST_PROMPT_PAID || Number(paymentsCounted || 0) > 0) {
    if (Number(paymentsCounted || 0) > 0) TEST_PROMPT_PAID = true;
    c.classList.add("hidden");
    return;
  }
  Promise.all([api("GET", "/api/v1/invoices?status=paid&limit=1"), api("GET", "/api/v1/invoices?status=overpaid&limit=1")]).then(function (r) {
    clear(c);
    if (r[0].length || r[1].length) { TEST_PROMPT_PAID = true; c.classList.add("hidden"); return; }
    c.appendChild(el("h3", "Test payment: not done yet (optional)"));
    c.appendChild(el("p", "Pay yourself 1,000 sats over Lightning to check that your server really receives money. It takes about a minute. You need a Lightning wallet with a few spare sats for the network fee.", "muted"));
    c.appendChild(el("p", EBP_MODE === "live" ? "This server uses real money. The 1,000 sats are a real payment: they land on your server like any other sale and are paid out to your own wallet later." : "This is a test server, so the coins are play money.", "muted"));
    var b = el("div", "", "btns");
    var go = el("button", "Try a test payment", "primary"); go.type = "button";
    go.addEventListener("click", function () { show("orders"); try { $("tp-sats").value = "1000"; tpPreview(); $("tp-sats").focus(); } catch (e) {} });
    var sk = el("button", "Skip for now", ""); sk.type = "button";
    sk.addEventListener("click", function () { try { localStorage.setItem(TEST_SKIP_KEY, "1"); } catch (e) {} c.classList.add("hidden"); });
    b.appendChild(go); b.appendChild(sk); c.appendChild(b);
    c.classList.remove("hidden");
  }).catch(function () { c.classList.add("hidden"); });
}

// Payment cheer: a little weightlifter on Home when a payment arrives. Pure fun, never part of
// the money path: it only reads the payments list the Payments tab already reads, runs at most
// once a minute, and any failure (network, picture, odd answer) is swallowed on purpose.
var CHEER = { seen: null, last: 0, hide: null, busy: false, fails: 0, nextAt: 0 };
var CHEER_BASE_MS = 15000;
function cheerCheck(force) {
  try {
    if (document.hidden || $("v-home").classList.contains("hidden")) return;
    if (typeof navigator !== "undefined" && navigator.onLine === false) return;
    if (CHEER.busy) return;
    var now0 = Date.now();
    if (force) { CHEER.fails = 0; CHEER.nextAt = 0; }
    else if (CHEER.nextAt && now0 < CHEER.nextAt) return;
    CHEER.busy = true;
    api("GET", "/api/v1/invoices?limit=10").then(function (list) {
      CHEER.busy = false;
      if (!csrf) return;
      CHEER.fails = 0;
      CHEER.nextAt = 0;
      try {
        var now = Date.now(), fresh = [], ids = {};
        (list || []).forEach(function (i) {
          if (i.status !== "paid" && i.status !== "overpaid") return;
          ids[i.id] = true;
          if (CHEER.seen && !CHEER.seen[i.id] && i.paid_at && now - Date.parse(i.paid_at) < 180000) fresh.push(i);
        });
        var first = !CHEER.seen, wait = !first && fresh.length && now - CHEER.last < 60000;
        // A payment held back by the once-a-minute limit stays new, so it cheers at the next chance.
        if (wait) fresh.forEach(function (i) { delete ids[i.id]; });
        CHEER.seen = Object.assign(CHEER.seen || {}, ids);
        if (first || !fresh.length || wait) return;
        CHEER.last = now;
        cheer(fresh);
      } catch (e) { /* the cheer is optional */ }
    }).catch(function () {
      CHEER.busy = false;
      CHEER.fails++;
      // Retry on the very next 15s tick after a single transient blip, then back off exponentially (30s..240s).
      if (CHEER.fails >= 2) {
        var delay = CHEER_BASE_MS * Math.pow(2, Math.min(CHEER.fails - 1, 4));
        CHEER.nextAt = Date.now() + delay;
      }
    });
  } catch (e) { CHEER.busy = false; /* optional */ }
}
function cheer(fresh) {
  var box = $("cheer"); if (!box) return;
  var sats = fresh.reduce(function (t, i) { return t + (Number(i.amount_sats) || 0); }, 0);
  var lines = ["You just made Bitcoin!", "Cha-ching! Bitcoin, earned.", "Another sale, in bitcoin. Nice lift!", "You are officially a Bitcoin business."];
  var img = document.createElement("img");
  img.alt = ""; img.className = "cheer-pic";
  img.onerror = function () { box.classList.add("hidden"); };
  img.src = "/assets/mascot/lifter.png";
  var text = el("div", "", "cheer-text");
  text.appendChild(el("div", fresh.length > 1 ? fresh.length + " new payments!" : "New payment!", "cheer-h"));
  text.appendChild(el("div", lines[Math.floor(Math.random() * lines.length)], ""));
  if (sats > 0) text.appendChild(el("div", "+" + fmtSats(sats), "muted"));
  clear(box); box.appendChild(img); box.appendChild(text);
  // A few coins float up out of the card (no animation for people who ask for reduced motion).
  var coins = el("div", "", "coins");
  for (var ci = 0; ci < 8; ci++) {
    var coin = document.createElement("i");
    coin.style.left = (10 + Math.random() * 80) + "%";
    coin.style.animationDelay = (Math.random() * 0.5) + "s";
    coins.appendChild(coin);
  }
  box.appendChild(coins);
  box.classList.remove("hidden");
  if (cheerSoundOn()) kaChing();
  // Fresh numbers on Home (balance, Received so far, milestones) without a reload.
  try { loadHome(); } catch (e) { /* optional */ }
  clearTimeout(CHEER.hide);
  CHEER.hide = setTimeout(function () { box.classList.add("hidden"); }, 9000);
}
setInterval(function () { cheerCheck(false); }, CHEER_BASE_MS);
window.addEventListener("online", function () { CHEER.fails = 0; CHEER.nextAt = 0; cheerCheck(true); });

// The optional "ka-ching" for a new payment: off until the owner turns it on in this browser
// (Home, under the balance). Made on the spot with the browser's own sound engine, so there is no
// sound file to load. Any failure (no sound engine, the browser not yet allowing sound) is silent.
var CHEER_SOUND_KEY = "ebp-cheer-sound";
function cheerSoundOn() {
  try { return localStorage.getItem(CHEER_SOUND_KEY) === "1"; } catch (e) { return false; }
}
function kaChing() {
  try {
    var AC = window.AudioContext || window.webkitAudioContext;
    if (!AC) return;
    var ctx = new AC(), t = ctx.currentTime;
    [[1318.5, 0], [1760, 0.09], [2637, 0.16]].forEach(function (n) {
      var o = ctx.createOscillator(), g = ctx.createGain();
      o.type = "triangle";
      o.frequency.setValueAtTime(n[0], t + n[1]);
      g.gain.setValueAtTime(0.0001, t + n[1]);
      g.gain.exponentialRampToValueAtTime(0.25, t + n[1] + 0.01);
      g.gain.exponentialRampToValueAtTime(0.0001, t + n[1] + 0.45);
      o.connect(g); g.connect(ctx.destination);
      o.start(t + n[1]); o.stop(t + n[1] + 0.5);
    });
    if (ctx.resume) ctx.resume();
    setTimeout(function () { try { ctx.close(); } catch (e) {} }, 1200);
  } catch (e) { /* optional */ }
}
function soundToggle() {
  var b = el("button", "", "linkish"); b.type = "button"; b.id = "sound-toggle";
  function label() { b.textContent = "Sound for new payments: " + (cheerSoundOn() ? "On" : "Off"); }
  label();
  b.addEventListener("click", function () {
    var on = !cheerSoundOn();
    try { localStorage.setItem(CHEER_SOUND_KEY, on ? "1" : "0"); } catch (e) {}
    label();
    if (on) kaChing();  // a preview, and the tap lets the browser play sound later
  });
  return b;
}
function renderSoundCard() {
  var c = $("sound-card"); if (!c) return;
  clear(c);
  c.appendChild(soundToggle());
}

// Milestones of money received (first payment, 100,000 sats, 500,000, then every million). The
// server says which one was reached; the page celebrates each one once in this browser. The first
// look only remembers where things stand, so nothing from the past is celebrated. Pure fun: any
// failure (storage blocked, odd answer) is swallowed and simply means no celebration.
var MS_KEY = "ebp-milestone-seen";
function milestoneLabel(m) {
  return m === 1 ? "Your first payment!" : Number(m).toLocaleString("en-US") + " sats received!";
}
function confetti() {
  try {
    var box = el("div", "", "confetti"), colors = ["#f7931a", "#2ecc71", "#3498db", "#f1c40f", "#e74c3c", "#9b59b6"];
    for (var i = 0; i < 60; i++) {
      var c = document.createElement("i");
      c.style.left = (Math.random() * 100) + "%";
      c.style.background = colors[i % colors.length];
      c.style.animationDuration = (2.2 + Math.random() * 1.8) + "s";
      c.style.animationDelay = (Math.random() * 0.6) + "s";
      box.appendChild(c);
    }
    document.body.appendChild(box);
    setTimeout(function () { if (box.parentNode) box.parentNode.removeChild(box); }, 5000);
  } catch (e) { /* optional */ }
}
function showMilestone(m, serverLabel) {
  var box = $("milestone"); if (!box) return;
  clear(box);
  var img = document.createElement("img");
  img.alt = ""; img.className = "cheer-pic";
  img.onerror = function () { if (img.parentNode) img.parentNode.removeChild(img); };
  img.src = "/assets/mascot/lifter.png";
  var text = el("div", "", "cheer-text");
  text.appendChild(el("div", "Milestone", "muted"));
  text.appendChild(el("div", (typeof serverLabel === "string" && serverLabel) ? serverLabel : milestoneLabel(m), "ms-h"));
  text.appendChild(el("div", m === 1 ? "Your shop just took its first Bitcoin payment. Welcome to Bitcoin business." : "A milestone for your shop, orders and invoices together. Keep going.", ""));
  var x = el("button", "Nice!", "ms-close"); x.type = "button"; x.id = "milestone-close";
  x.addEventListener("click", function () { box.classList.add("hidden"); });
  x.style.marginTop = "10px"; text.appendChild(x);
  box.appendChild(img); box.appendChild(text);
  box.classList.remove("hidden");
  confetti();
}
function milestoneCheck(m, serverLabel) {
  try {
    m = Number(m || 0);
    if (!(m > 0)) return;
    var seen = null;
    try { seen = localStorage.getItem(MS_KEY); } catch (e) { return; }
    try { localStorage.setItem(MS_KEY, String(m)); } catch (e) { return; }
    if (seen === null || !(m > Number(seen))) return;
    showMilestone(m, serverLabel);
  } catch (e) { /* optional */ }
}

// Fun task celebrations: playful mascot animations when the owner finishes common tasks.
// Pure fun, never blocks clicks or touches the money path, respects prefers-reduced-motion.
var FUN_MASCOTS = {
  surfer:  { src: "/assets/mascot/ebp-surfer.webp",     cls: "fun-surfer",  flyer: true,  ms: 4600 },
  cool:    { src: "/assets/mascot/ebp-cool.webp",       cls: "fun-cool",    flyer: true,  ms: 4600 },
  cat:     { src: "/assets/mascot/register-cat.webp",   cls: "fun-cat",     coins: true,  ms: 5200 },
  mech:    { src: "/assets/mascot/da-boy-bitcoin.webp", cls: "fun-mech",    puffs: true,  ms: 4600 },
  judge:   { src: "/assets/mascot/judge.webp",          cls: "fun-judge",   ring: true,   ms: 4600 },
  dad:     { src: "/assets/mascot/dad.webp",            cls: "fun-dad",     smoke: true,  ms: 4600 },
  satoshi: { src: "/assets/mascot/satoshi.webp",        cls: "fun-satoshi", flyer: true,  ms: 4800 }
};
var FUN_STATE = { timer: null, outTimer: null };
var SWEEP_SEEN = null, SWEEP_CELEBRATED_AT = 0;

function dismissFun() {
  try {
    clearTimeout(FUN_STATE.timer);
    clearTimeout(FUN_STATE.outTimer);
    var stage = $("fun-stage");
    if (!stage) return;
    stage.classList.add("hidden");
    stage.className = "fun-stage hidden";
    stage.removeAttribute("data-fun");
    clear(stage);
  } catch (e) { /* optional */ }
}

function celebrate(kind, title, subtitle) {
  try {
    var cfg = FUN_MASCOTS[kind];
    var stage = $("fun-stage");
    if (!cfg || !stage) return;
    clearTimeout(FUN_STATE.timer);
    clearTimeout(FUN_STATE.outTimer);
    clear(stage);
    stage.className = "fun-stage " + cfg.cls;
    stage.setAttribute("data-fun", kind);

    // Flying emblem / strutting mascot across the screen (EBP Logo 1, EBP Logo 2, Satoshi)
    if (cfg.flyer) {
      var fly = el("div", "", "fun-flyer");
      var fimg = document.createElement("img");
      fimg.alt = ""; fimg.src = cfg.src;
      fimg.onerror = function () { if (fly.parentNode) fly.parentNode.removeChild(fly); };
      fly.appendChild(fimg);
      stage.appendChild(fly);
      if (kind === "surfer" || kind === "cool") {
        var colors = kind === "surfer" ? ["#f7931a", "#38bdf8", "#fde047", "#22d3ee"] : ["#f7931a", "#fde047", "#38bdf8", "#fb923c"];
        for (var si = 0; si < 8; si++) {
          var st = el("div", "", "fun-streak");
          st.style.top = (28 + Math.random() * 22) + "%";
          st.style.left = (kind === "surfer" ? (5 + Math.random() * 55) : (35 + Math.random() * 55)) + "%";
          st.style.width = (50 + Math.random() * 90) + "px";
          st.style.background = colors[si % colors.length];
          st.style.setProperty("--dx", (kind === "surfer" ? 240 : -240) + "px");
          st.style.animationDelay = (si * 0.08) + "s";
          stage.appendChild(st);
        }
      }
      if (kind === "satoshi") {
        for (var sp = 0; sp < 7; sp++) {
          var sk = el("div", "\u20BF", "fun-spark");
          sk.style.left = (12 + sp * 12) + "%";
          sk.style.bottom = (180 + (sp % 2) * 26) + "px";
          sk.style.setProperty("--del", (0.2 + sp * 0.22) + "s");
          stage.appendChild(sk);
        }
      }
    }

    var toast = el("div", "", "fun-toast");
    toast.setAttribute("role", "status");
    var art = el("div", "", "fun-art");
    var img = document.createElement("img");
    img.alt = ""; img.src = cfg.src;
    img.onerror = function () { if (art.parentNode) art.parentNode.removeChild(art); };
    art.appendChild(img);

    // Register Cat: golden Bitcoin coins pouring out of the open cash drawer
    if (cfg.coins) {
      for (var ci = 0; ci < 22; ci++) {
        var c = el("i", "\u20BF", "fun-btc-coin");
        var spread = (Math.random() - 0.5) * 190;
        var midX = spread * 0.48;
        var midY = -(36 + Math.random() * 68);
        var endY = 58 + Math.random() * 54;
        c.style.setProperty("--mx", midX.toFixed(0) + "px");
        c.style.setProperty("--my", midY.toFixed(0) + "px");
        c.style.setProperty("--tx", spread.toFixed(0) + "px");
        c.style.setProperty("--ty", endY.toFixed(0) + "px");
        c.style.setProperty("--del", (ci * 0.065).toFixed(2) + "s");
        c.style.setProperty("--dur", (1.15 + Math.random() * 0.45).toFixed(2) + "s");
        art.appendChild(c);
      }
      if (cheerSoundOn()) kaChing();
    }

    // Da Boy Bitcoin: steam puffs rising from the twin exhaust pipes
    if (cfg.puffs) {
      [[56, 8, -10, 0.05], [66, 6, 12, 0.22], [60, 4, 2, 0.42], [70, 10, 18, 0.58]].forEach(function (p) {
        var pf = el("i", "", "fun-puff");
        pf.style.left = p[0] + "%"; pf.style.top = p[1] + "%";
        pf.style.setProperty("--px", p[2] + "px");
        pf.style.setProperty("--del", p[3] + "s");
        art.appendChild(pf);
      });
    }

    // Judge: golden shockwave rings on each gavel slam
    if (cfg.ring) {
      [0.25, 0.42].forEach(function (d) {
        var rg = el("i", "", "fun-ring");
        rg.style.setProperty("--del", d + "s");
        art.appendChild(rg);
      });
    }

    // Dad: curling BBQ grill smoke wisps
    if (cfg.smoke) {
      [[-8, 0], [6, 0.3], [-4, 0.65]].forEach(function (s) {
        var sm = el("i", "", "fun-smoke");
        sm.style.setProperty("--sx", s[0] + "px");
        sm.style.setProperty("--del", s[1] + "s");
        art.appendChild(sm);
      });
    }

    var body = el("div", "", "fun-body");
    body.appendChild(el("div", title, "fun-title"));
    if (subtitle) body.appendChild(el("div", subtitle, "fun-sub"));
    var closeBtn = el("button", "\u00D7", "fun-x");
    closeBtn.type = "button";
    closeBtn.setAttribute("aria-label", "Dismiss celebration");
    toast.appendChild(art);
    toast.appendChild(body);
    toast.appendChild(closeBtn);
    toast.addEventListener("click", dismissFun);
    stage.appendChild(toast);

    FUN_STATE.outTimer = setTimeout(function () { toast.classList.add("fun-out"); }, cfg.ms - 360);
    FUN_STATE.timer = setTimeout(dismissFun, cfg.ms);
  } catch (e) { /* celebrations are always optional */ }
}

var HOME_AN = { win: "d30", data: null };
function renderHomeAnalytics(an) {
  var box = $("home-analytics");
  if (!box) return;
  if (an !== undefined) HOME_AN.data = an;
  var data = HOME_AN.data;
  clear(box);
  if (!data || !data.has_activity) {
    box.classList.add("hidden");
    return;
  }
  var winKey = (HOME_AN.win === "d7" || HOME_AN.win === "d30" || HOME_AN.win === "all") ? HOME_AN.win : "d30";
  var w = data[winKey] || data.d30 || data.all;
  if (!w) { box.classList.add("hidden"); return; }

  var head = el("div", "", "an-head");
  head.appendChild(el("span", "Business snapshot", "an-title"));
  var tabs = el("div", "", "an-tabs");
  tabs.setAttribute("role", "tablist");
  tabs.setAttribute("aria-label", "Business snapshot period");
  [["d7", "7d"], ["d30", "30d"], ["all", "All"]].forEach(function (pair) {
    var b = el("button", pair[1], "an-tab" + (winKey === pair[0] ? " on" : ""));
    b.type = "button";
    b.setAttribute("role", "tab");
    b.setAttribute("aria-selected", winKey === pair[0] ? "true" : "false");
    b.setAttribute("data-an-win", pair[0]);
    b.addEventListener("click", function () {
      if (HOME_AN.win === pair[0]) return;
      HOME_AN.win = pair[0];
      renderHomeAnalytics();
    });
    tabs.appendChild(b);
  });
  head.appendChild(tabs);
  box.appendChild(head);

  var periodLabel = winKey === "d7" ? "Last 7 days" : (winKey === "d30" ? "Last 30 days" : "All time");
  var grid = el("div", "", "an-grid");

  // 1. Sales tile
  var tSales = el("div", "", "an-tile");
  var sLblRow = el("div", "", "an-lbl-row");
  sLblRow.appendChild(el("span", "Sales", "an-lbl"));
  if (w.trend_pct !== null && w.trend_pct !== undefined) {
    var pct = Number(w.trend_pct);
    var priorShort = winKey === "d7" ? "vs prior 7d" : "vs prior 30d";
    var arrow = pct > 0 ? "\u2191 +" + pct + "% " + priorShort : (pct < 0 ? "\u2193 " + pct + "% " + priorShort : "0% " + priorShort);
    var tr = el("span", arrow, "an-trend " + (pct > 0 ? "up" : "down"));
    tr.title = "Compared with the previous " + (winKey === "d7" ? "7 days" : "30 days");
    sLblRow.appendChild(tr);
  }
  tSales.appendChild(sLblRow);
  var salesSats = Number(w.sales_sats || 0);
  tSales.appendChild(el("div", salesSats.toLocaleString("en-US") + " sats", "an-val"));
  var fiatOnly = FIAT ? fiatOf(salesSats) : "";
  tSales.appendChild(el("div", (fiatOnly && salesSats > 0) ? fiatOnly : periodLabel, "an-sub"));
  grid.appendChild(tSales);

  // 2. Paid orders tile
  var tPaid = el("div", "", "an-tile");
  tPaid.appendChild(el("span", "Paid orders", "an-lbl"));
  var paidCount = Number(w.paid_count || 0);
  tPaid.appendChild(el("div", paidCount.toLocaleString("en-US"), "an-val"));
  var avgSats = Number(w.avg_order_sats || 0);
  tPaid.appendChild(el("div", paidCount > 0 ? ("Avg " + avgSats.toLocaleString("en-US") + " sats") : "None in this period", "an-sub"));
  grid.appendChild(tPaid);

  // 3. Checkout rate tile
  var tConv = el("div", "", "an-tile");
  tConv.appendChild(el("span", "Checkout rate", "an-lbl"));
  var finished = Number(w.finished_count || 0);
  var paidCreated = Number(w.paid_created_count || 0);
  tConv.appendChild(el("div", (w.conversion_pct !== null && w.conversion_pct !== undefined) ? (String(w.conversion_pct) + "%") : "\u2014", "an-val"));
  tConv.appendChild(el("div", finished > 0 ? (paidCreated.toLocaleString("en-US") + " of " + finished.toLocaleString("en-US") + " finished") : "No finished checkouts", "an-sub"));
  grid.appendChild(tConv);

  // 4. Top item (when Pay Page items sold) or Where sales came from
  var tTop = el("div", "", "an-tile");
  if (w.top_item && w.top_item.title) {
    tTop.appendChild(el("span", "Top item", "an-lbl"));
    tTop.appendChild(el("div", String(w.top_item.title), "an-val an-val-txt"));
    var u = Number(w.top_item.units || 0), ord = Number(w.top_item.orders || 0);
    tTop.appendChild(el("div", u.toLocaleString("en-US") + " sold" + (ord > 0 ? " \u00b7 " + ord.toLocaleString("en-US") + (ord === 1 ? " order" : " orders") : ""), "an-sub"));
  } else {
    tTop.appendChild(el("span", "Channels", "an-lbl"));
    var src = w.by_source || {};
    var parts = [];
    if (Number(src.shop || 0) > 0) parts.push("Shop " + Number(src.shop).toLocaleString("en-US"));
    if (Number(src.pay_link || 0) > 0) parts.push("Pay Pages " + Number(src.pay_link).toLocaleString("en-US"));
    if (Number(src.manual || 0) > 0) parts.push("Invoices " + Number(src.manual).toLocaleString("en-US"));
    tTop.appendChild(el("div", parts.length ? parts[0] : "\u2014", "an-val an-val-txt"));
    tTop.appendChild(el("div", parts.length > 1 ? parts.slice(1).join(" \u00b7 ") : (parts.length === 1 ? periodLabel : (winKey === "all" ? "No paid orders yet" : "None in this period")), "an-sub"));
  }
  grid.appendChild(tTop);
  box.appendChild(grid);

  var foot = el("div", "", "an-foot");
  var days = Array.isArray(data.daily_7d) ? data.daily_7d : [];
  if (days.length === 7) {
    var sw = el("div", "", "an-spark-wrap");
    var sp = el("div", "", "an-spark");
    sp.setAttribute("role", "img");
    var sparkTotalSats = 0, sparkTotalPaid = 0;
    days.forEach(function (d) {
      var lvl = Math.max(0, Math.min(10, Number(d.level || 0)));
      var bar = el("span", "", "an-bar an-h" + lvl);
      var ago = Number(d.days_ago || 0);
      var dayName = ago === 0 ? "Last 24h" : (ago === 1 ? "Yesterday" : (ago + " days ago"));
      var ds = Number(d.sales_sats || 0), dc = Number(d.paid_count || 0);
      sparkTotalSats += ds;
      sparkTotalPaid += dc;
      bar.title = dayName + ": " + ds.toLocaleString("en-US") + " sats (" + dc + " paid)";
      sp.appendChild(bar);
    });
    sp.setAttribute("aria-label", "Daily sales activity over the last 7 days: " + sparkTotalSats.toLocaleString("en-US") + " sats across " + sparkTotalPaid.toLocaleString("en-US") + (sparkTotalPaid === 1 ? " payment" : " payments"));
    sw.appendChild(sp);
    sw.appendChild(el("span", "Daily activity \u00b7 last 7 days", "an-spark-cap"));
    foot.appendChild(sw);
  }
  var goPay = el("button", "View payments \u2192", "small an-link");
  goPay.type = "button";
  goPay.addEventListener("click", function () {
    pendingScrollTarget = "orders-heading";
    show("orders");
    flushPendingScroll();
  });
  foot.appendChild(goPay);
  box.appendChild(foot);
  box.classList.remove("hidden");
}

function loadHome() {
  var g = ++GEN.home;
  api("GET", "/api/v1/admin/status").then(function (s) {
    if (g !== GEN.home) return;
    var prevDetails = $("health-details");
    var keepHealthOpen = !!(prevDetails && prevDetails.open && !prevDetails.dataset.hasWarn);
    var h = $("health"); clear(h);
    var mb = $("mode-banner");
    EBP_MODE = s.mode || "";
    renderPrompt();
    if (s.mode === "live") { mb.textContent = "REAL MONEY. Experimental: keep amounts small."; mb.classList.remove("hidden"); }
    else if (s.mode === "test") { mb.textContent = "TEST MODE: play money (signet). Nothing here is real."; mb.classList.remove("hidden"); }
    staleLoad("version", loadVersion, 60000);
    USD = s.usd_per_btc > 0 ? Number(s.usd_per_btc) : null;
    var dc = s.display_currency || null;
    // Older servers send only the dollar price.
    FIAT = dc ? (dc.per_btc > 0 ? { code: dc.code, rate: Number(dc.per_btc) } : null) : (USD ? { code: "USD", rate: USD } : null);
    DISPLAY = dc;
    PRICE_SOURCES = s.price_sources_config || null;
    if (s.brand) applyDashBrand(s.brand);
    // Home refreshes every few seconds: leave the menu alone while someone is using it.
    if (document.activeElement !== $("cur-select")) renderCurrency();
    if (!$("fold-sources") || !$("fold-sources").open || !$("src-card").contains(document.activeElement)) renderPriceSources();
    tpPreview();
    loadTestPrompt(Number((s.counters || {}).payments_counted || 0));
    var conn = s.connections || {};
    updateConnectSubtitles(
      typeof conn.shop_notifications === "boolean" ? conn.shop_notifications : null,
      typeof conn.custom_webhooks === "number" ? conn.custom_webhooks : null
    );
    var w = s.wallet || {};
    NEXT_ROUND_AT = w.next_round_at || null;
    // The automatic transfer sends everything in one piece, so it waits while any coin is being
    // renewed by the Ark server. That wait leaves no line of its own, so Home adds one.
    // Coins the wallet's own round list holds count too, whoever started the round (the wallet can
    // renew coins by itself, and its balance figure does not always show it).
    IN_ROUND = { sats: Number(w.in_round_sats || 0), coins: Number(w.in_round_coins || 0) };
    SWEEP_WAITS = !!(s.payout_set && (Number((s.counters || {}).renewals_waiting || 0) > 0 || IN_ROUND.sats > 0) && Number(w.offchain_sats || 0) + Number(w.in_transit_sats || 0) > 0);
    var go = {
      late: "alerts",
      webhooks: "hooks",
      custom_webhooks: "custom_hooks",
      payout: "payout",
      payout_changed_recently: "payout",
      exit: "exit",
      reserve: "exit",
      withdrawals: "withdrawals",
      balance: "balance",
      backup: "backup",
      branta: "branta"
    };
    var sym = { ok: "\u2713 ", warn: "! ", bad: "\u2715 " };
    // One summary line first: all good (collapsed by default), or auto-expanded when anything needs a look.
    var checks = (s.checks || []).slice(), bad = checks.filter(function (k) { return k.level !== "ok"; }).length;
    var det = document.createElement("details");
    det.className = "health-fold";
    det.id = "health-details";
    if (bad > 0) { det.open = true; det.dataset.hasWarn = "1"; }
    else if (keepHealthOpen) { det.open = true; }
    var sm = document.createElement("summary");
    sm.appendChild(el("span", bad ? "! " + (bad === 1 ? "1 thing needs a look" : bad + " things need a look") : "\u2713 All good", "hsum " + (bad ? "warn" : "ok")));
    var hint = el("span", "", "health-hint");
    function setHint() {
      hint.textContent = det.open ? "Hide details" : ("Show details (" + checks.length + " checks)");
    }
    setHint();
    det.addEventListener("toggle", setHint);
    sm.appendChild(hint);
    det.appendChild(sm);
    checks.sort(function (a, b) { return (a.level === "ok") - (b.level === "ok"); });
    checks.forEach(function (k) {
      var d = el("div", "", "check" + (k.level === "ok" ? " check-ok" : ""));
      d.appendChild(el("div", (sym[k.level] || "") + k.title, k.level));
      if (k.level !== "ok") d.appendChild(el("div", k.detail, "muted"));
      if (k.level !== "ok" && k.steps && k.steps.length) {
        // Quick steps, in order. A github.com address in a step becomes a link.
        var ol = document.createElement("ol"); ol.className = "check-steps muted";
        k.steps.forEach(function (t) {
          var li = document.createElement("li");
          String(t).split(/(https:\/\/github\.com\/[^\s]+)/).forEach(function (part, i) {
            if (i % 2 === 1) { var a = document.createElement("a"); a.href = part; a.target = "_blank"; a.rel = "noopener noreferrer"; a.textContent = part; li.appendChild(a); }
            else if (part) li.appendChild(document.createTextNode(part));
          });
          ol.appendChild(li);
        });
        d.appendChild(ol);
      }
      if (k.level !== "ok" && k.help_topic) {
        // Deterministic explanation from the Rust answer book: open the matching
        // Help article. This is a link to help, not another action button.
        var helpBtn = el("button", "What does this mean?", "small help-link");
        helpBtn.type = "button";
        helpBtn.setAttribute("data-help-topic", k.help_topic);
        helpBtn.addEventListener("click", function (ev) {
          ev.stopPropagation();
          openHelpTopic(k.help_topic);
        });
        d.appendChild(helpBtn);
      }
      if (go[k.id] && k.level !== "ok") {
        var openCheck = function () {
          var dest = go[k.id];
          if (dest === "backup") { show("set"); openFold("fold-backup", true); }
          else if (dest === "payout") { show("set"); openFold("fold-payout", true); }
          else if (dest === "exit") { show("set"); openFold("ex-box", true); }
          else if (dest === "withdrawals") {
            show("set");
            if (s.payout_set) openFold("fold-send-now", true);
            else openFold("fold-payout", true);
          } else if (dest === "balance") {
            show("set");
            if (s.payout_set) { openFold("fold-when", true); openFold("fold-send-now", false); }
            else openFold("fold-payout", true);
          } else if (dest === "branta") { show("set"); openFold("fold-branta", true); }
          else if (dest === "hooks") { show("hooks"); openFold("fold-woo-shop", false); openFold("fold-deliveries", true); }
          else if (dest === "custom_hooks") { show("hooks"); openFold("fold-custom-hooks", false); openFold("fold-deliveries", true); }
          else show(dest);
        };
        d.style.cursor = "pointer";
        d.tabIndex = 0;
        d.setAttribute("role", "button");
        d.addEventListener("click", openCheck);
        d.addEventListener("keydown", function (ev) {
          if (ev.target && (ev.target.tagName === "BUTTON" || ev.target.tagName === "A")) return;
          if (ev.key === "Enter" || ev.key === " ") { ev.preventDefault(); openCheck(); }
        });
      }
      if (k.id === "transfer_unknown") {
        // The server could not tell whether a transfer went out. The owner checks their own
        // wallet and says which; nothing is sent until then, so nothing can be sent twice.
        var tb = el("div", "", "");
        [["arrived", "It arrived"], ["not_arrived", "It did not arrive"]].forEach(function (o) {
          var b = el("button", o[1], "small"); b.type = "button"; b.style.marginTop = "8px"; b.style.marginRight = "8px";
          b.addEventListener("click", function () {
            askConfirm({ title: o[1] + "?", body: o[0] === "arrived" ? "You checked your payout wallet and the money is there." : "You checked your payout wallet and the money is not there. The server will then send it again with the next transfer, so be sure: if it did arrive, it would be sent twice.", cancel: "Not yet", ok: "Yes", danger: false }).then(function (yes) {
              if (!yes) return;
              b.disabled = true;
              api("POST", "/admin/transfer-outcome", { outcome: o[0] }).then(loadHome).catch(function (e) { b.textContent = e.message; b.disabled = false; });
            });
          });
          tb.appendChild(b);
        });
        d.appendChild(tb);
      }
      det.appendChild(d);
    });
    h.appendChild(det);
    if (LAST_VERSION) renderVersionRow(LAST_VERSION);
    // The balance, wallet style: big sats, fiat under it, one calm status line, and all-time total.
    var bal = $("balance"); clear(bal);
    if (w.offchain_sats !== undefined) {
      var transit = Number(w.in_transit_sats || 0), total = Number(w.offchain_sats) + transit;
      bal.appendChild(el("div", "Held on your server", "bal-label"));
      bal.appendChild(el("div", total.toLocaleString("en-US") + " sats", "bal-sats"));
      if (FIAT) bal.appendChild(el("div", fmtSats(total).replace(/^.*\(|\)$/g, ""), "bal-fiat"));
      var statusNote = transit > 0
        ? fmtSats(transit) + " is still arriving or in routine upkeep — it will send automatically once done."
        : (IN_ROUND.sats > transit
          ? "Routine upkeep in progress (" + fmtSats(IN_ROUND.sats) + ") — it will send automatically once done."
          : (s.payout_set ? "Sent to your own wallet automatically." : "Set where your money goes in Settings."));
      bal.appendChild(el("div", statusNote, "bal-note"));
      // The server's own total of counted payments (orders and invoices); shown, never worked out here.
      var rc = s.counters || {}, rn = Number(rc.payments_counted || 0);
      milestoneCheck(rc.milestone_sats, rc.milestone_label);
      if (rc.received_sats_total !== undefined && rn > 0) {
        var rl = el("div", "All-time received: " + fmtSats(Number(rc.received_sats_total)) + " · " + rn.toLocaleString("en-US") + (rn === 1 ? " payment" : " payments"), "bal-div");
        rl.id = "bal-received"; bal.appendChild(rl);
      }
      bal.classList.remove("hidden");
    } else { bal.classList.add("hidden"); }
    renderHomeAnalytics(s.analytics || null);
    var c = s.counters || {}, a = $("attention"), asec = $("attention-sec"), atitle = $("attention-title"); clear(a);
    var n = 0;
    function makeClickableRow(r, view, foldId, scrollId) {
      var folds = Array.isArray(foldId) ? foldId : (foldId ? [foldId] : []);
      var openRow = function () {
        pendingScrollTarget = scrollId || null;
        if (view === "inv" && folds.length) {
          invRequestedFold = folds[0];
          if (folds.indexOf("fold-inv-links") >= 0) delete FRESH.payLinks;
          if (folds.indexOf("fold-manual-inv") >= 0) delete FRESH.invSettings;
        }
        show(view);
        folds.forEach(function (fid, idx) { openFold(fid, !scrollId && idx === folds.length - 1); });
        if (scrollId) flushPendingScroll();
      };
      r.style.cursor = "pointer";
      r.tabIndex = 0;
      r.setAttribute("role", "button");
      r.addEventListener("click", openRow);
      r.addEventListener("keydown", function (ev) {
        if (ev.key === "Enter" || ev.key === " ") { ev.preventDefault(); openRow(); }
      });
      return r;
    }
    function add(label, sub, count, view, foldId, scrollId) {
      if (count > 0) {
        n++;
        var r = el("div", "", "row");
        var left = el("span", "", "attn-txt");
        left.appendChild(el("span", label));
        if (sub) left.appendChild(el("span", sub, "muted attn-sub"));
        r.appendChild(left);
        r.appendChild(el("span", String(count) + " \u203a", "attn-num bad"));
        a.appendChild(makeClickableRow(r, view, foldId, scrollId));
      }
    }
    add("Payments that need you", "Tap to review and resolve in Alerts.", c.unmatched_payments_open || 0, "alerts");
    var shopFail = c.shop_webhooks_failed != null ? c.shop_webhooks_failed : (c.webhooks_failed || 0);
    var customFail = c.custom_webhooks_failed || 0;
    add("Notifications failing to reach your shop", "Tap to inspect the notification log in Connect.", shopFail, "hooks", "fold-deliveries");
    add("Custom notifications failing", "Tap to inspect custom webhooks in Connect.", customFail, "hooks", ["fold-custom-hooks", "fold-deliveries"]);
    add("Orders to fulfill", "Tap to contact buyers and mark orders processed.", c.pay_link_orders_open || 0, "inv", "fold-inv-links", "pl-orders-wrap");
    add("Oversold pay pages", "Tap to restock or pause affected pages.", c.oversold_pay_links || 0, "inv", "fold-inv-links", "pl-list-wrap");
    var pendingOrders = Number(c.invoices_pending || 0);
    if (pendingOrders > 0) {
      var pShop = Number(c.invoices_pending_shop || 0);
      var pManual = Number(c.invoices_pending_manual || 0);
      var pLink = Number(c.invoices_pending_pay_link || 0);
      var onlyManual = (INV.s === null || INV.enabled) && pManual > 0 && pShop === 0 && pLink === 0;
      var expWord = pendingOrders === 1 ? "expires" : "expire";
      var label, sub, targetView, targetFold, targetScroll;
      if (onlyManual) {
        label = pendingOrders === 1 ? "Unpaid invoice" : "Unpaid invoices";
        sub = "Waiting for payment \u2014 " + expWord + " automatically if unpaid. Tap to view or cancel in Get Paid.";
        targetView = "inv";
        targetFold = "fold-manual-inv";
        targetScroll = null;
      } else {
        label = pendingOrders === 1 ? "Unpaid payment request" : "Unpaid payment requests";
        var parts = [];
        if (pShop > 0) parts.push(pShop + (pShop === 1 ? " shop checkout" : " shop checkouts"));
        if (pManual > 0) parts.push(pManual + (pManual === 1 ? " invoice" : " invoices"));
        if (pLink > 0) parts.push(pLink + (pLink === 1 ? " Pay Page" : " Pay Pages"));
        sub = (parts.length ? parts.join(", ") + " waiting for payment" : "Customers have not paid yet")
          + " \u2014 " + expWord + " automatically if unpaid. Tap to view in Payments."
          + (pManual > 0 ? " Manage manual invoices under Get Paid \u2192 Invoices." : "");
        targetView = "orders";
        targetFold = null;
        targetScroll = "orders-heading";
      }
      var prRow = el("div", "", "row");
      var left = el("span", "", "attn-txt");
      left.appendChild(el("span", label));
      left.appendChild(el("span", sub, "muted attn-sub"));
      prRow.appendChild(left);
      prRow.appendChild(el("span", String(pendingOrders) + " \u203a", "attn-num"));
      a.appendChild(makeClickableRow(prRow, targetView, targetFold, targetScroll));
    }
    if (atitle) atitle.textContent = n > 0 ? "Needs attention" : "Waiting for payment";
    if (asec) asec.classList.toggle("hidden", n === 0 && pendingOrders === 0);
    var b = $("alert-badge"); var open = c.unmatched_payments_open || 0; b.textContent = String(open); b.classList.toggle("hidden", !open);
    var openPlOrders = Number(c.pay_link_orders_open || 0);
    var oversoldHome = Number(c.oversold_pay_links || 0);
    if (openPlOrders !== PL.ordersOpenCount || oversoldHome !== plOversoldCount()) {
      delete FRESH.payLinks;
    }
    updateInvBadge(openPlOrders);
    loadSettlementLists();
  }).catch(function (e) { var h = $("health"); clear(h); h.appendChild(el("span", e.message, "bad")); });
}

// When the Ark server's next round starts (set by loadHome while a renewal is waiting for one).
var NEXT_ROUND_AT = null;
var SWEEP_WAITS = false;
var IN_ROUND = { sats: 0, coins: 0 };
function nextRoundText() {
  var t = NEXT_ROUND_AT ? Date.parse(NEXT_ROUND_AT) : NaN;
  if (isNaN(t)) return "";
  var mins = Math.ceil((t - Date.now()) / 60000);
  if (mins <= 0) return "Next round: starting any moment now";
  if (mins === 1) return "Next round in: 1 minute";
  if (mins < 60) return "Next round in: " + mins + " minutes";
  var h = Math.floor(mins / 60), m = mins % 60;
  return "Next round in: " + h + (h === 1 ? " hour" : " hours") + (m ? " " + m + (m === 1 ? " minute" : " minutes") : "");
}
// Transfer and upkeep statuses as pills (the server's own word stays in the label's title).
var SETTLE_ST = {
  broadcast: ["\u2713", "Sent", "st-ok"], done: ["\u2713", "Done", "st-ok"], confirmed: ["\u2713", "Done", "st-ok"],
  sending: ["\u2192", "Sending", ""], requested: ["\u25cb", "Asked", ""], waiting: ["\u25cb", "Waiting", ""],
  failed: ["!", "Failed", "st-warn"], unknown: ["?", "Unclear", "st-warn"]
};
var settleLine = function (x) {
  // A held-back transfer whose money went out with a later one: sent, not waiting forever.
  var d = x.sent_later ? ["\u2713", "Sent later", "st-ok"] : SETTLE_ST[x.status], money = FIAT ? fmtSats(x.amount_sats).replace(/^.*\(|\)$/g, "") + " \u00b7 " : "";
  var r = el("div", "", "prow"), l = el("span", "", "pl");
  // An emergency-withdrawal line with no amount: the wallet did not say (claiming, or sending
  // everything); what arrived is in the payout wallet.
  var noAmount = /^exit_/.test(x.kind) && !(x.amount_sats > 0);
  if (noAmount) money = "";
  l.appendChild(el("span", noAmount ? "Amount: see your wallet" : Number(x.amount_sats).toLocaleString("en-US") + " sats", "pa"));
  l.appendChild(el("span", (KIND[x.kind] || x.kind) + " \u00b7 " + money + when(x.created_at), "pd"));
  r.appendChild(l);
  var pl = el("span", "", "st " + (d ? d[2] : "")), pi = el("span", d ? d[0] : ""); pi.setAttribute("aria-hidden", "true");
  pl.appendChild(pi); pl.appendChild(document.createTextNode(d ? d[1] : String(x.status))); pl.title = String(x.status);
  r.appendChild(pl);
  if (x.kind === "renew" && (x.status === "requested" || x.status === "waiting") && nextRoundText()) {
    var wr = document.createElement("div");
    wr.appendChild(r); wr.appendChild(el("div", nextRoundText() + ". The Ark server renews coins in rounds, and on real money they are about an hour apart. Nothing is wrong while this waits.", "muted"));
    return wr;
  }
  // An on-chain transfer that has been handed to the Bitcoin network: say so and link to the
  // transaction, because confirming can take a while (mempool.space shows how far it is).
  if (x.kind === "sweep_onchain" && x.status === "broadcast" && x.txid) {
    var ow = document.createElement("div");
    ow.appendChild(r);
    var recent = (Date.now() - Date.parse(x.created_at)) < 86400000;
    ow.appendChild(el("div", recent ? "Sent to the Bitcoin network. Confirming can take a while, from minutes to hours when fees are low. The link shows how many confirmations it has." : "On-chain transaction:", "muted"));
    var a = document.createElement("a");
    a.href = (typeof x.mempool_url === "string" && x.mempool_url.indexOf("https://mempool.space/") === 0) ? x.mempool_url : mempoolTxUrl(x.destination, x.txid);
    a.target = "_blank"; a.rel = "noopener noreferrer";
    a.textContent = "View this transaction on mempool.space";
    var lw = document.createElement("div"); lw.appendChild(a); ow.appendChild(lw);
    return ow;
  }
  if (x.status === "sending") {
    var sw = document.createElement("div");
    sw.appendChild(r); sw.appendChild(el("div", "Handing this transfer to the wallet. This line updates when the wallet answers.", "muted"));
    return sw;
  }
  if (x.sent_later) {
    var lw2 = document.createElement("div");
    lw2.appendChild(r); lw2.appendChild(el("div", "This was too small or not ready to send on its own. It went out with a later transfer.", "muted"));
    return lw2;
  }
  var why = x.status === "failed" || x.status === "unknown" || (x.status === "waiting" && x.kind !== "renew");
  if (!why || !x.detail) return r;
  // Say WHY it failed or is waiting, in the server's own words, right under the line.
  var w = document.createElement("div");
  w.appendChild(r); w.appendChild(el("div", (x.status === "waiting" ? "Waiting: " : "Why: ") + x.detail, "muted"));
  return w;
};
// Where to look a transaction up. Real-money addresses (bc1, 1, 3) use the main site; the test
// network (signet) has its own pages.
function mempoolTxUrl(address, txid) {
  var a = String(address || "").toLowerCase();
  var main = a.indexOf("bc1") === 0 || a.charAt(0) === "1" || a.charAt(0) === "3";
  return "https://mempool.space/" + (main ? "" : "signet/") + "tx/" + txid;
}
function loadSettlementList(group, key, boxId) {
  var g = ++GEN[key];
  api("GET", "/api/v1/admin/settlements?group=" + group + "&" + pageQuery(key)).then(function (list) {
    if (g !== GEN[key]) return;
    var box = $(boxId); clear(box);
    var again = function () { loadSettlementList(group, key, boxId); };
    if (pageGone(key, list.length, again)) return;
    if (group === "transfers" && SWEEP_WAITS && PAGE[key] === 0) {
      var pw = document.createElement("div");
      pw.appendChild(row("Next transfer to your wallet", "waiting"));
      var nr = nextRoundText();
      var held = IN_ROUND.sats > 0 ? fmtSats(IN_ROUND.sats) + " in " + IN_ROUND.coins + (IN_ROUND.coins === 1 ? " coin is" : " coins are") + " being renewed by the Ark server. " : "";
      pw.appendChild(el("div", held + "Waiting for the Ark server to refresh your coins before sending. Your money then goes out all together." + (nr ? " " + nr + "." : ""), "muted"));
      box.appendChild(pw);
    }
    list.slice(0, PAGE_SIZE[key]).forEach(function (x) { box.appendChild(settleLine(x)); });
    if (group === "transfers" && PAGE[key] === 0) {
      try {
        var firstSweep = !SWEEP_SEEN, freshSweep = null, seenNow = {};
        (list || []).forEach(function (x) {
          var st = String(x.status || "").toLowerCase();
          if (st === "completed" || st === "confirmed" || st === "sent" || st === "settled") {
            var sid = String(x.id || x.txid || x.created_at || "");
            if (sid) {
              seenNow[sid] = true;
              if (!firstSweep && !SWEEP_SEEN[sid] && !freshSweep) freshSweep = x;
            }
          }
        });
        SWEEP_SEEN = Object.assign(SWEEP_SEEN || {}, seenNow);
        if (freshSweep && Date.now() - SWEEP_CELEBRATED_AT > 10000 && !document.hidden && !$("v-home").classList.contains("hidden")) {
          SWEEP_CELEBRATED_AT = Date.now();
          var amt = Number(freshSweep.amount_sats || freshSweep.swept_sats || 0);
          celebrate("cat", amt > 0 ? "Cha-ching! " + fmtSats(amt) + " swept!" : "Cha-ching! Money swept!", "Bitcoin pouring straight into your wallet.");
        }
      } catch (e) { /* optional */ }
    }
    if (!list.length && !(group === "transfers" && SWEEP_WAITS)) {
      box.appendChild(el("span", group === "upkeep"
        ? "Your wallet renews coins automatically in the background before they expire. Nothing needs your attention here."
        : "None yet.", "muted"));
    }
    pagerFor(box, key, list.length, again);
  }).catch(function (e) { if (g === GEN[key]) $(boxId).textContent = e.message; });
}
function loadSettlementLists() {
  loadSettlementList("transfers", "sweeps", "sweeps");
  loadSettlementList("upkeep", "upkeep", "upkeep");
}

$("tp-go").addEventListener("click", function () {
  var sats = parseInt($("tp-sats").value, 10);
  if (!(sats > 0)) { say("tp-msg", "Enter a whole number of sats, like 1000.", true); return; }
  var b = $("tp-go"); b.disabled = true; $("tp-link-box").classList.add("hidden");
  api("POST", "/api/v1/invoices", { sats: sats, metadata: { source: "admin test payment" } }).then(function (inv) {
    $("tp-link").href = inv.checkout_url; $("tp-link-box").classList.remove("hidden");
    say("tp-msg", "Created. Open the checkout page and pay it from your wallet; it will show up below once paid.");
    celebrate("satoshi", "Satoshi approves!", "Test payment ready — open checkout and give it a try.");
    loadOrders();
  }).catch(function (e) { say("tp-msg", e.message, true); }).then(function () { b.disabled = false; });
});

// Under the test-payment amount: what it is worth in dollars (only when a price is known).
function tpPreview() {
  var n = parseInt($("tp-sats").value, 10);
  $("tp-usd").textContent = n > 0 && FIAT ? "That is " + fmtSats(n) + "." : "";
}
$("tp-sats").addEventListener("input", tpPreview);

var smallCoin = 1300, minFloor = 1500, minKind = "ark", minTimer = null, exitMin = 50000, reserveFloor = 5000;
function plainSats(n) { return Number(n).toLocaleString("en-US") + " sats"; }

// The smallest amount that is sent on. Each kind of payout address has a hard
// floor; under it the page explains why (the server refuses it too).
function floorWhy(kind, n) {
  var fl = plainSats(minFloor);
  if (kind === "onchain") return plainSats(n) + " is lower than the smallest amount we allow for on-chain sends, which is " + fl + ". Every on-chain withdrawal pays a network fee that can be high and changes a lot from day to day, so on a small amount the fee could take a big part of it. Please type " + fl + " or more (we recommend much more). If you would rather send small amounts often, use an Ark payout address: it is almost free.";
  return plainSats(n) + " is lower than the smallest amount we allow, which is " + fl + ". Very small coins (under about " + plainSats(smallCoin) + ") can get stuck and fail to send for a while when the Ark server updates its software. So the server waits until at least " + fl + " has built up, then sends all of it in one go. Please type " + fl + " or more.";
}
function minWarn(n) {
  if (!(n > 0)) return "";
  if (n < minFloor) return floorWhy(minKind, n);
  if (minKind === "onchain" && n < minFloor * 4) return "That is low: each on-chain withdrawal pays a network fee that can be high and changes a lot. We recommend much more.";
  return "";
}
function minPreview() {
  var n = parseInt($("min-new").value, 10);
  $("min-usd").textContent = minWarn(n);
}
$("min-new").addEventListener("input", function () { clearTimeout(minTimer); $("min-usd").textContent = ""; minTimer = setTimeout(minPreview, 700); });
// (No preview on "change", for the same reason as the box above.)

function formatBuyerContact(c) {
  if (!c) return "";
  var parts = [];
  if (c.email) parts.push(String(c.email));
  if (c.handle) parts.push(String(c.handle));
  return parts.join(" \u00b7 ");
}

function loadOrders() {
  var g = ++GEN.orders;
  api("GET", "/api/v1/invoices?" + pageQuery("orders")).then(function (list) {
    if (g !== GEN.orders) return;
    if (pageGone("orders", list.length, loadOrders)) return;
    var o = $("orders"); clear(o);
    list.slice(0, PAGE_SIZE.orders).forEach(function (i) {
      var money = i.fiat_amount ? i.fiat_currency + " " + i.fiat_amount : (FIAT ? fmtSats(i.amount_sats).replace(/^.*\(|\)$/g, "") : "");
      var ref = i.receipt_ref ? " \u00b7 " + i.receipt_ref : "";
      var plMeta = (i.metadata && i.metadata.pay_link_title)
        ? " \u00b7 " + i.metadata.pay_link_title + (i.metadata.pay_link_qty > 1 ? " \u00d7 " + i.metadata.pay_link_qty : "")
        : "";
      var paidSats = Number(i.paid_sats || 0), expSats = Number(i.amount_sats || 0);
      var satsHead = (i.status === "overpaid" && paidSats > expSats)
        ? paidSats.toLocaleString("en-US") + " sats (expected " + expSats.toLocaleString("en-US") + ")"
        : (i.status === "expired" && paidSats > 0)
          ? paidSats.toLocaleString("en-US") + " of " + expSats.toLocaleString("en-US") + " sats (part paid)"
          : expSats.toLocaleString("en-US") + " sats";
      var r = prow(satsHead, (money ? money + " \u00b7 " : "") + when(i.created_at) + plMeta + ref, i.status);
      var left = r.querySelector(".pl");
      if (left && i.metadata && Array.isArray(i.metadata.pay_link_answers) && i.metadata.pay_link_answers.length) {
        var ansBlock = plRenderAnswersBlock(i.metadata.pay_link_answers, "ord-answers", !!i.metadata.pay_link_cart);
        if (ansBlock) left.appendChild(ansBlock);
      }
      var contactText = formatBuyerContact(i.buyer_contact);
      if (contactText) {
        if (left) {
          var cRow = el("div", "", "ord-contact");
          cRow.setAttribute("data-ord-contact", i.id);
          cRow.appendChild(el("span", "Contact: " + contactText));
          var copyBtn = button("Copy contact", function (btn) {
            var orig = btn.getAttribute("data-orig-label") || btn.textContent;
            btn.setAttribute("data-orig-label", orig);
            plCopyText(
              contactText,
              function () {
                btn.textContent = "\u2713 Copied!";
                setTimeout(function () { btn.textContent = orig; }, 1800);
              },
              function () {
                cErr.textContent = "Your browser blocked clipboard access \u2014 copy it from the text above.";
                cErr.classList.remove("hidden");
              }
            );
          }, "small");
          copyBtn.setAttribute("data-copy-contact", i.id);
          cRow.appendChild(copyBtn);
          var clrBtn = el("button", "Clear contact", "small");
          clrBtn.type = "button";
          clrBtn.setAttribute("data-clear-contact", i.id);
          var cErr = el("span", "", "bad hidden");
          clrBtn.addEventListener("click", function () {
            askConfirm({
              title: "Delete buyer contact?",
              body: "This permanently erases the buyer's email/handle from this server and cannot be undone (otherwise it auto-deletes after 90 days).",
              cancel: "Keep it",
              ok: "Delete contact"
            }).then(function (yes) {
              if (!yes) return;
              clrBtn.disabled = true; cErr.classList.add("hidden");
              api("DELETE", "/api/v1/admin/invoices/" + encodeURIComponent(i.id) + "/contact")
                .then(function () { cRow.remove(); delete FRESH.payLinks; delete FRESH.alerts; })
                .catch(function (err) { clrBtn.disabled = false; cErr.textContent = err.message || "Could not clear contact."; cErr.classList.remove("hidden"); });
            });
          });
          cRow.appendChild(clrBtn);
          cRow.appendChild(cErr);
          left.appendChild(cRow);
        }
      }
      o.appendChild(r);
    });
    if (!list.length) o.appendChild(el("span", "No payments yet. Try one above to see your checkout.", "muted"));
    pagerFor(o, "orders", list.length, loadOrders);
    flushPendingScroll();
  }).catch(function (e) { if (g === GEN.orders) $("orders").textContent = e.message; });
}

// Both CSV buttons: fetch the file with the session, then save it under a dated name.
function downloadCsv(btnId, msgId, url, prefix) {
  var b = $(btnId), msgEl = $(msgId);
  if (b) b.disabled = true;
  if (msgEl) msgEl.className = "msg hidden";
  fetch(url, { credentials: "same-origin" })
    .catch(function () { throw new Error("Can't reach your server right now. Try again in a minute."); })
    .then(function (r) {
      if (r.status === 401) { signedOut(); throw new Error("Please sign in again."); }
      if (!r.ok) throw new Error("The server could not make the file (error " + r.status + ").");
      return r.blob();
    })
    .then(function (blob) {
      var a = document.createElement("a"), url = URL.createObjectURL(blob), d = new Date();
      var pad = function (n) { return (n < 10 ? "0" : "") + n; };
      a.href = url; a.download = prefix + d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate()) + ".csv";
      document.body.appendChild(a); a.click(); document.body.removeChild(a);
      setTimeout(function () { URL.revokeObjectURL(url); }, 10000);
      say(msgId, "Your file is downloading.");
    })
    .catch(function (e) { say(msgId, e.message, true); })
    .then(function () { if (b) b.disabled = false; });
}
$("csv-go").addEventListener("click", function () { downloadCsv("csv-go", "csv-msg", "/api/v1/invoices.csv", "ebp-payments-"); });
// Files for bookkeeping: the currency menu lists what payments were priced in.
var ACCT = { loaded: false, by: {} };
function acctNote() {
  var c = $("acct-cur").value || "", info = ACCT.by[c] || {};
  var est = Number(info.estimated) || 0, none = Number(info.not_valued) || 0;
  var t = "Each payment's value is the price it was made at. In QuickBooks or Xero, import the file into a bank account you keep for bitcoin payments.";
  if (est) t += " " + est + (est === 1 ? " payment was" : " payments were") + " not priced in " + c + " (made in sats, or priced in another currency), so " + (est === 1 ? "its value is" : "their values are") + " a good-faith estimate from the bitcoin price at about that time. " + (est === 1 ? "It is" : "They are") + " in the files, labelled \"estimated value: please check\". Please check " + (est === 1 ? "it" : "them") + " against your own records before you use the files for your books or taxes. Each one says in the file which price it used.";
  if (none) t += " " + none + (none === 1 ? " payment has" : " payments have") + " no bitcoin price on record within 3 days to estimate from. " + (none === 1 ? "It is" : "They are") + " still in the files, with the amount left blank and a note to look the price up for that date: please fill in " + (none === 1 ? "its value" : "their values") + " by hand.";
  $("acct-note").textContent = t;
}
function loadAcct() {
  if (ACCT.loaded) return;
  api("GET", "/api/v1/admin/exports/summary").then(function (s) {
    ACCT.loaded = true; ACCT.by = {};
    var sel = $("acct-cur"); clear(sel);
    var cur = s.currencies || [];
    if (!cur.length) cur = [{ code: "USD" }];
    cur.forEach(function (c) {
      var code = String(c.code); ACCT.by[code] = c;
      var o = document.createElement("option"); o.value = code; o.textContent = code; sel.appendChild(o);
    });
    try { var lang = navigator.language || ""; $("acct-dates").value = /^en-US/.test(lang) ? "us" : "intl"; } catch (e) {}
    acctNote();
  }).catch(function (e) { say("acct-msg", e.message, true); });
}
$("fold-acct").addEventListener("toggle", function () { if ($("fold-acct").open) loadAcct(); });
$("acct-cur").addEventListener("change", acctNote);
function acctDownload(btnId, kind, prefix) {
  var q = "?currency=" + encodeURIComponent($("acct-cur").value || "") + "&dates=" + encodeURIComponent($("acct-dates").value) +
    "&tz=" + encodeURIComponent(-new Date().getTimezoneOffset());
  if ($("acct-from").value) q += "&from=" + encodeURIComponent($("acct-from").value);
  if ($("acct-to").value) q += "&to=" + encodeURIComponent($("acct-to").value);
  var b = $(btnId); b.disabled = true; $("acct-msg").className = "msg hidden";
  fetch("/api/v1/admin/exports/" + kind + q, { credentials: "same-origin" })
    .catch(function () { throw new Error("Can't reach your server right now. Try again in a minute."); })
    .then(function (r) {
      if (r.status === 401) { signedOut(); throw new Error("Please sign in again."); }
      if (!r.ok) return r.json().catch(function () { return {}; }).then(function (j) { throw new Error((j.error && j.error.message) || ("The server could not make the file (error " + r.status + ").")); });
      var inc = r.headers.get("x-ebp-included"), est = Number(r.headers.get("x-ebp-estimated") || 0), none = Number(r.headers.get("x-ebp-without-price") || 0);
      return r.blob().then(function (blob) { return { blob: blob, inc: inc, est: est, none: none }; });
    })
    .then(function (x) {
      var a = document.createElement("a"), url = URL.createObjectURL(x.blob), d = new Date();
      var pad = function (n) { return (n < 10 ? "0" : "") + n; };
      a.href = url; a.download = prefix + ($("acct-cur").value || "").toLowerCase() + "-" + d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate()) + ".csv";
      document.body.appendChild(a); a.click(); document.body.removeChild(a);
      setTimeout(function () { URL.revokeObjectURL(url); }, 10000);
      var msg = "Your file is downloading.";
      if (x.inc !== null) {
        msg += " " + x.inc + (x.inc === "1" ? " payment" : " payments") + " in it.";
        if (x.est) msg += " " + x.est + (x.est === 1 ? " of them has" : " of them have") + " an estimated value (a good-faith guess, labelled in the file): please check " + (x.est === 1 ? "it" : "them") + " against your own records.";
        if (x.none) msg += " " + x.none + (x.none === 1 ? " payment has" : " payments have") + " no bitcoin price on record within 3 days, so " + (x.none === 1 ? "its" : "their") + " amount is blank and the row says to look the price up: please fill " + (x.none === 1 ? "it" : "them") + " in by hand.";
      }
      say("acct-msg", msg);
    })
    .catch(function (e) { say("acct-msg", e.message, true); })
    .then(function () { b.disabled = false; });
}
// Get help: the doctor report. Shown here only; the owner copies it if they want.
$("doc-go").addEventListener("click", function () {
  var b = $("doc-go"); b.disabled = true; $("doc-msg").className = "msg hidden";
  fetch("/api/v1/admin/doctor", { credentials: "same-origin" })
    .catch(function () { throw new Error("Can't reach your server right now. Try again in a minute."); })
    .then(function (r) {
      if (r.status === 401) { signedOut(); throw new Error("Please sign in again."); }
      if (!r.ok) throw new Error("The server could not make the report (error " + r.status + ").");
      return r.text();
    })
    .then(function (t) {
      var ta = $("doc-text"); ta.value = t; ta.classList.remove("hidden"); $("doc-btns").classList.remove("hidden");
      say("doc-msg", "Here it is. Read it, then copy it into your message.");
    })
    .catch(function (e) { say("doc-msg", e.message, true); })
    .then(function () { b.disabled = false; });
});
$("doc-copy").addEventListener("click", function () {
  var t = $("doc-text").value;
  (navigator.clipboard ? navigator.clipboard.writeText(t) : Promise.reject())
    .then(function () { say("doc-msg", "Copied."); })
    .catch(function () { $("doc-text").select(); say("doc-msg", "Select the text and copy it (your browser did not allow copying here)."); });
});
$("doc-save").addEventListener("click", function () {
  var blob = new Blob([$("doc-text").value], { type: "text/plain" }), url = URL.createObjectURL(blob), a = document.createElement("a");
  var d = new Date(), pad = function (n) { return (n < 10 ? "0" : "") + n; };
  a.href = url; a.download = "ebp-doctor-report-" + d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate()) + ".txt";
  document.body.appendChild(a); a.click(); document.body.removeChild(a);
  setTimeout(function () { URL.revokeObjectURL(url); }, 10000);
});
$("acct-qb").addEventListener("click", function () { acctDownload("acct-qb", "quickbooks.csv", "ebp-quickbooks-"); });
$("acct-xero").addEventListener("click", function () { acctDownload("acct-xero", "xero.csv", "ebp-xero-"); });
$("acct-month").addEventListener("click", function () { acctDownload("acct-month", "monthly.csv", "ebp-monthly-statement-"); });
$("tcsv-go").addEventListener("click", function () { downloadCsv("tcsv-go", "tcsv-msg", "/api/v1/admin/settlements.csv", "ebp-transfers-"); });

var ALERT_WHY = {
  invoice_closed: "money arrived for an order that was already paid or closed (the customer may have paid twice) \u2014 refund the extra or handle it by hand",
  invoice_expired: "money arrived after the payment window closed \u2014 fulfill the order by hand or refund",
  paid_after_expiry: "money arrived after the payment window closed \u2014 fulfill the order by hand or refund",
  topup_window_closed: "a top-up arrived too late to count toward the order \u2014 refund it or fulfill by hand",
  could_not_be_recorded: "money arrived for this order but could not be counted toward it, so the order was not marked paid. The money is in your wallet. Fulfill the order by hand or refund it",
  onchain_rail_disabled: "money arrived by regular (on-chain) Bitcoin, which this shop does not accept. It was not counted toward any order. Refund it or handle it by hand"
};

// The same reasons for an invoice made on the Invoices tab: no shop order to fulfill.
var INV_ALERT_WHY = {
  paid_after_expiry: "this invoice was paid after its 24 hours ran out. The money is in your wallet and the invoice shows it. If you are happy with it, mark it handled; if not, refund your customer",
  invoice_expired: "this invoice was paid after its 24 hours ran out. The money is in your wallet and the invoice shows it. If you are happy with it, mark it handled; if not, refund your customer",
  invoice_closed: "money arrived for an invoice that was already paid or cancelled (your customer may have paid twice). The money is in your wallet and the invoice shows it. Refund the extra or mark it handled",
  topup_window_closed: "the rest of a part-paid invoice arrived too late to count. The money is in your wallet and the invoice shows it. If you are happy with it, mark it handled",
  could_not_be_recorded: "money arrived for this invoice but could not be counted toward it. The money is in your wallet and the invoice shows it. Mark it handled once you have sorted it out with your customer"
};

// Pay Page checkouts use a 15-minute payment window (not the 24-hour manual invoice window).
var PL_ALERT_WHY = {
  paid_after_expiry: "this Pay Page payment arrived after its 15-minute payment window ran out. The money is in your wallet. Fulfill the order or refund your buyer, then mark it handled",
  invoice_expired: "this Pay Page payment arrived after its 15-minute payment window ran out. The money is in your wallet. Fulfill the order or refund your buyer, then mark it handled",
  invoice_closed: "money arrived for a Pay Page payment that was already paid or closed (the buyer may have paid twice). The money is in your wallet. Refund the extra or mark it handled",
  topup_window_closed: "the rest of a part-paid Pay Page payment arrived too late to count. The money is in your wallet. Fulfill the order or refund your buyer, then mark it handled",
  could_not_be_recorded: "money arrived for this Pay Page payment but could not be counted toward it. The money is in your wallet. Sort it out with your buyer, then mark it handled"
};

// Money at an address of this server that belongs to no invoice or order.
var OTHER_WHY = {
  exit_fees: "You sent this to the address shown for the emergency withdrawal's fee money. It stays on the server to pay network fees; nothing to do",
  unknown_address: "This arrived at an address of your server that belongs to no invoice or order, for example a payment to an old address after a restore, or money someone sent you directly. It is in your wallet and was not counted toward anything. If you know where it came from, mark it handled"
};

var UNMATCHED_HANDLED_PAGE = 5;

function renderUnmatchedCard(p, allRows) {
  var c = el("div", "", "card");
  c.appendChild(row(fmtSats(p.amount_sats) + " · " + ({ ark: "Ark", onchain: "regular Bitcoin", lightning: "Lightning" }[p.rail] || p.rail), p.resolved_at ? "handled" : "open", p.resolved_at ? "ok" : "bad"));
  if (p.source === "none") {
    c.appendChild(el("div", p.reason === "exit_fees" ? "Fee money for the emergency withdrawal" : "Money from elsewhere", "pd"));
    c.appendChild(el("div", (OTHER_WHY[p.reason] || String(p.reason).replace(/_/g, " ")) + " · " + when(p.detected_at), "muted"));
  } else if (p.source === "manual") {
    c.appendChild(el("div", "Invoice " + (p.invoice_number || "") + (p.customer_name ? " · " + p.customer_name : ""), "pd"));
    c.appendChild(el("div", "Why: " + (INV_ALERT_WHY[p.reason] || ALERT_WHY[p.reason] || String(p.reason).replace(/_/g, " ")) + " · " + when(p.detected_at), "muted"));
  } else if (p.source === "pay_link") {
    var plDesc = "Pay Page" + (p.pay_link_title ? ": " + p.pay_link_title : "") + (p.pay_link_qty > 1 ? " × " + p.pay_link_qty : "");
    c.appendChild(el("div", plDesc, "pd"));
    var plContact = formatBuyerContact(p.buyer_contact);
    if (plContact) {
      var cRow = el("div", "", "ord-contact");
      if (p.invoice_id) cRow.setAttribute("data-alert-contact", p.invoice_id);
      cRow.appendChild(el("span", "Contact: " + plContact));
      var cErr = el("span", "", "bad hidden");
      var copyBtn = el("button", "Copy contact", "small");
      copyBtn.type = "button";
      copyBtn.addEventListener("click", function () {
        var orig = copyBtn.getAttribute("data-orig-label") || copyBtn.textContent;
        copyBtn.setAttribute("data-orig-label", orig);
        cErr.classList.add("hidden");
        plCopyText(
          plContact,
          function () {
            copyBtn.textContent = "\u2713 Copied!";
            setTimeout(function () { copyBtn.textContent = orig; }, 1800);
          },
          function () {
            cErr.textContent = "Could not copy automatically. Copy the contact above manually.";
            cErr.classList.remove("hidden");
          }
        );
      });
      cRow.appendChild(copyBtn);
      if (p.invoice_id) {
        var clrBtn = el("button", "Clear contact", "small");
        clrBtn.type = "button";
        clrBtn.setAttribute("data-alert-clear-contact", p.invoice_id);
        clrBtn.addEventListener("click", function () {
          askConfirm({
            title: "Delete buyer contact?",
            body: "This permanently erases the buyer's email/handle from this server and cannot be undone (otherwise it auto-deletes after 90 days).",
            cancel: "Keep it",
            ok: "Delete contact"
          }).then(function (yes) {
            if (!yes) return;
            clrBtn.disabled = true; cErr.classList.add("hidden");
            api("DELETE", "/api/v1/admin/invoices/" + encodeURIComponent(p.invoice_id) + "/contact")
              .then(function () {
                p.buyer_contact = null;
                if (Array.isArray(allRows)) {
                  allRows.forEach(function (rowItem) {
                    if (rowItem && rowItem.invoice_id === p.invoice_id) rowItem.buyer_contact = null;
                  });
                }
                var uBox = $("unmatched");
                if (uBox) {
                  uBox.querySelectorAll("[data-alert-contact]").forEach(function (node) {
                    if (node.getAttribute("data-alert-contact") === p.invoice_id) node.remove();
                  });
                } else {
                  cRow.remove();
                }
                delete FRESH.payLinks;
                delete FRESH.orders;
              })
              .catch(function (err) { clrBtn.disabled = false; cErr.textContent = err.message || "Could not clear contact."; cErr.classList.remove("hidden"); });
          });
        });
        cRow.appendChild(clrBtn);
      }
      cRow.appendChild(cErr);
      c.appendChild(cRow);
    }
    c.appendChild(el("div", "Why: " + (PL_ALERT_WHY[p.reason] || INV_ALERT_WHY[p.reason] || ALERT_WHY[p.reason] || String(p.reason).replace(/_/g, " ")) + " · " + when(p.detected_at), "muted"));
  } else {
    c.appendChild(el("div", "Why: " + (ALERT_WHY[p.reason] || String(p.reason).replace(/_/g, " ")) + " · " + when(p.detected_at) + (p.order_id ? " · order " + p.order_id : ""), "muted"));
  }
  if (!p.resolved_at) {
    var err = el("p", "", "msg bad hidden");
    var b = el("button", "Mark as handled", "small"); b.type = "button"; b.style.marginTop = "8px";
    b.addEventListener("click", function () {
      b.disabled = true; err.classList.add("hidden");
      api("POST", "/api/v1/unmatched-payments/" + encodeURIComponent(p.id) + "/resolve", {})
        .then(loadAlerts)
        .catch(function (e) { b.disabled = false; err.textContent = e.message || "Could not mark handled. Try again."; err.classList.remove("hidden"); });
    });
    c.appendChild(b);
    c.appendChild(err);
  }
  return c;
}

function loadAlerts() {
  renderSoundCard();
  var g = ++GEN.alerts;
  api("GET", "/api/v1/unmatched-payments?limit=500").then(function (list) {
    if (g !== GEN.alerts) return;
    var u = $("unmatched"); clear(u);
    var open = [];
    var handled = [];
    list.forEach(function (p) {
      if (p.resolved_at) handled.push(p);
      else open.push(p);
    });
    if (open.length) {
      open.forEach(function (p) { u.appendChild(renderUnmatchedCard(p, list)); });
    } else {
      u.appendChild(el("div", "Nothing here — good.", "card muted"));
    }
    if (handled.length) {
      var fold = el("details", "", "fold");
      fold.id = "fold-handled-unmatched";
      var sum = el("summary");
      var fx = el("span", "", "fx");
      fx.appendChild(el("span", "Past handled payments (" + handled.length + ")", "ft"));
      fx.appendChild(el("span", "Already sorted out — kept for your records.", "fs"));
      sum.appendChild(fx);
      fold.appendChild(sum);
      var body = el("div");
      fold.appendChild(body);
      var page = 0;
      var totalPages = Math.max(1, Math.ceil(handled.length / UNMATCHED_HANDLED_PAGE));
      function drawHandledPage() {
        clear(body);
        var start = page * UNMATCHED_HANDLED_PAGE;
        handled.slice(start, start + UNMATCHED_HANDLED_PAGE).forEach(function (p) {
          body.appendChild(renderUnmatchedCard(p, list));
        });
        if (totalPages > 1) {
          var bar = el("div", "", "pager");
          bar.style.cssText = "display:flex;justify-content:space-between;align-items:center;margin-top:12px";
          var prev = el("button", "← Newer", "small"); prev.type = "button"; prev.disabled = page === 0;
          prev.addEventListener("click", function () { if (page > 0) { page--; drawHandledPage(); } });
          var label = el("span", "Page " + (page + 1) + " of " + totalPages, "muted"); label.style.fontSize = "14px";
          var next = el("button", "Older →", "small"); next.type = "button"; next.disabled = page + 1 >= totalPages;
          next.addEventListener("click", function () { if (page + 1 < totalPages) { page++; drawHandledPage(); } });
          bar.appendChild(prev); bar.appendChild(label); bar.appendChild(next);
          body.appendChild(bar);
        }
      }
      drawHandledPage();
      u.appendChild(fold);
    }
    var badge = $("alert-badge");
    if (badge) { badge.textContent = String(open.length); badge.classList.toggle("hidden", !open.length); }
  }).catch(function (e) { if (g !== GEN.alerts) return; $("unmatched").textContent = e.message; });
}

function loadDeliveries() {
  var g = ++GEN.deliveries;
  api("GET", "/api/v1/webhook-deliveries?" + pageQuery("deliveries")).then(function (list) {
    if (g !== GEN.deliveries) return;
    if (pageGone("deliveries", list.length, loadDeliveries)) return;
    var d = $("deliveries"); clear(d);
    list.slice(0, PAGE_SIZE.deliveries).forEach(function (x) {
      var isDeleted = !!(x.endpoint_id && x.endpoint_active === null);
      var isPaused = !!(x.endpoint_id && x.endpoint_active === false);
      var who = x.endpoint_label ? " [" + x.endpoint_label + "]" : (isDeleted ? " [deleted webhook]" : (x.endpoint_id ? " [custom]" : ""));
      var statusLabel = (x.status === "pending" && isPaused) ? "paused" : x.status;
      var r = row(x.event + who + " · " + when(x.created_at), statusLabel, x.status === "delivered" ? "ok" : x.status === "failed" ? "bad" : isPaused ? "warn" : "");
      var canRetryNow = x.status === "pending" && !!x.last_error;
      if ((x.status === "failed" || x.status === "delivered" || canRetryNow) && !isDeleted && !isPaused) {
        var b = el("button", canRetryNow ? "Retry now" : "Resend", "small"); b.type = "button"; b.style.marginLeft = "8px";
        b.addEventListener("click", function () {
          b.disabled = true;
          api("POST", "/api/v1/webhook-deliveries/" + encodeURIComponent(x.id) + "/resend", {}).then(function () {
            say("deliveries-msg", x.endpoint_id ? "Queued. It will be sent again within a few seconds." : "Queued. It will be sent to your shop again within a few seconds.");
            loadDeliveries();
          }).catch(function (e) { b.disabled = false; say("deliveries-msg", "Could not queue it: " + e.message, true); });
        });
        r.appendChild(b);
      }
      d.appendChild(r);
      if (x.status === "failed" && x.last_error) {
        d.appendChild(el("div", String(x.last_error).slice(0, 140), "muted"));
      } else if (x.status === "pending" && isPaused) {
        d.appendChild(el("div", "Waiting while this webhook is paused — will send when resumed.", "muted"));
      } else if (x.status === "pending" && x.last_error) {
        var att = x.attempts ? "Attempt " + x.attempts + "/6 · retrying — " : "Retrying — ";
        d.appendChild(el("div", att + String(x.last_error).slice(0, 140), "muted"));
      }
    });
    if (!list.length) d.appendChild(el("span", "No notifications sent yet.", "muted"));
    if (PAGE.deliveries === 0 && $("deliv-fold-sub")) {
      var failedShown = list.slice(0, PAGE_SIZE.deliveries).filter(function (x) {
        return x.status === "failed" && !(x.endpoint_id && x.endpoint_active === null);
      }).length;
      $("deliv-fold-sub").textContent = failedShown
        ? failedShown + " failed " + (failedShown === 1 ? "notification" : "notifications") + " on page 1 — tap to inspect or resend."
        : "Recent payment notifications sent to your shop and custom tools.";
    }
    pagerFor(d, "deliveries", list.length, loadDeliveries);
  }).catch(function (e) { if (g === GEN.deliveries) $("deliveries").textContent = e.message; });
}

function hookStepUpReady() {
  var pwEl = $("hook-pw"), codeEl = $("hook-code");
  var pwVal = pwEl ? pwEl.value : "";
  var codeVal = codeEl ? codeEl.value.trim() : "";
  if (!pwVal && codeVal.indexOf("pkf:") !== 0) {
    say("hook-msg", "Enter your admin password (or approve with your passkey) first.", true);
    focusStepUpField(pwEl, codeEl);
    return null;
  }
  return { admin_password: pwVal, code: codeVal };
}
function hook(body, doneMsg) {
  var creds = hookStepUpReady();
  if (!creds) return;
  body.admin_password = creds.admin_password;
  body.code = creds.code;
  api("PUT", "/api/v1/stores/webhook", body).then(function (r) {
    if ($("hook-pw")) $("hook-pw").value = "";
    if ($("hook-code")) $("hook-code").value = "";
    resetPkInputs();
    say("hook-msg", doneMsg);
    updateConnectSubtitles(body.url !== null, null);
    var box = $("hook-secret-box");
    if (r && r.webhook_secret) { $("hook-secret").textContent = r.webhook_secret; box.classList.remove("hidden"); } else box.classList.add("hidden");
  }).catch(function (e) { say("hook-msg", e.message, true); });
}
$("hook-save").addEventListener("click", function () { var u = $("hook-url").value.trim(); if (!u) return say("hook-msg", "Enter your shop's webhook address first.", true); hook({ url: u }, "Saved."); });
$("hook-rotate").addEventListener("click", function () {
  var u = $("hook-url").value.trim(); if (!u) return say("hook-msg", "Enter the webhook address first.", true);
  if (!hookStepUpReady()) return;
  askConfirm({ title: "Make a new signing secret?", body: "The current secret stops working immediately. Your WooCommerce site (a different website from this admin page) will not hear about payments until the new secret is pasted into its Bitcoin settings.", cancel: "Keep current", ok: "Make new secret" })
    .then(function (yes) { if (yes) hook({ url: u, rotate_secret: true }, "New secret made. Update your shop with it."); });
});
$("hook-off").addEventListener("click", function () {
  if (!hookStepUpReady()) return;
  askConfirm({ title: "Turn off payment notifications?", body: "This payment server will stop telling your WooCommerce site (a different website from this admin page) when a payment arrives, so paid orders there will stay unpaid until you save the address again.", cancel: "Keep on", ok: "Turn off" })
    .then(function (yes) { if (yes) hook({ url: null }, "Notifications turned off."); });
});

$("hook-test").addEventListener("click", function () {
  var btn = $("hook-test"); btn.disabled = true;
  say("test-msg", "Sending…");
  api("POST", "/api/v1/stores/webhook/test", {}).then(function () {
    var epoch = SESSION_EPOCH;
    var tries = 0;
    (function check() {
      if (epoch !== SESSION_EPOCH || !csrf) { btn.disabled = false; return; }
      api("GET", "/api/v1/webhook-deliveries?limit=10").then(function (list) {
        if (epoch !== SESSION_EPOCH || !csrf) { btn.disabled = false; return; }
        var t = null;
        for (var i = 0; i < list.length; i++) if (list[i].event === "webhook.test" && !list[i].endpoint_id) { t = list[i]; break; }
        if (t && t.status === "delivered") { say("test-msg", "Your shop received the test. You're connected."); celebrate("dad", "Now we\u2019re cookin\u2019!", "Your shop received the test \u2014 you\u2019re connected."); btn.disabled = false; PAGE.deliveries = 0; loadDeliveries(); return; }
        if (t && t.status === "failed") { say("test-msg", "Your shop did not accept it" + (t.last_error ? " (" + String(t.last_error).slice(0, 120) + ")" : "") + ". Check the address and the signing secret.", true); btn.disabled = false; PAGE.deliveries = 0; loadDeliveries(); return; }
        if (++tries > 15) { say("test-msg", "No answer yet. It keeps retrying; see Notification log below.", true); btn.disabled = false; PAGE.deliveries = 0; loadDeliveries(); return; }
        if (t && t.attempts > 0 && t.last_error) say("test-msg", "Not there yet, retrying… (" + String(t.last_error).slice(0, 80) + ")", true);
        setTimeout(check, 2000);
      }).catch(function (e) { if (epoch === SESSION_EPOCH && csrf) say("test-msg", e.message, true); btn.disabled = false; });
    })();
  }).catch(function (e) { say("test-msg", e.message, true); btn.disabled = false; });
});

function focusStepUpField(pwEl, codeEl) {
  var target = null;
  if (pwEl && !pwEl.classList.contains("pkf-hide")) target = pwEl;
  else if (codeEl && codeEl.nextElementSibling && codeEl.nextElementSibling.classList.contains("pkuse")) target = codeEl.nextElementSibling.querySelector(".pkbtn") || codeEl;
  else target = pwEl || codeEl;
  if (target) try { target.focus(); } catch (e) {}
}
function showCustomHookSecret(secret, label, epId) {
  var box = $("wh-secret-box");
  if (!box) return;
  var copyBtn = box.querySelector('button[data-copy="wh-secret"]');
  if (copyBtn) copyBtn.textContent = "Copy";
  var note = $("wh-secret-note");
  if (secret) {
    customHookSecretEpId = epId || null;
    if (note) note.textContent = "Signing secret" + (label ? " for " + label : "") + " — shown once. Save it in your password manager and paste it into your receiver:";
    $("wh-secret").textContent = secret;
    box.classList.remove("hidden");
    try { box.scrollIntoView({ behavior: "smooth", block: "nearest" }); } catch (e) {}
  } else {
    customHookSecretEpId = null;
    $("wh-secret").textContent = "";
    box.classList.add("hidden");
  }
}
function loadCustomWebhooks() {
  var box = $("wh-list");
  if (!box) return;
  var g = ++GEN.customHooks;
  var epoch = SESSION_EPOCH;
  api("GET", "/api/v1/admin/webhook-endpoints").then(function (r) {
    if (g !== GEN.customHooks || epoch !== SESSION_EPOCH || !csrf) return;
    clear(box);
    var eps = (r && r.endpoints) || [];
    var activeCount = eps.filter(function (ep) { return ep.active; }).length;
    updateConnectSubtitles(null, activeCount, eps.length);
    var max = (r && r.max_endpoints) || 5;
    var addBtn = $("wh-add");
    if (addBtn) addBtn.disabled = eps.length >= max;
    if (eps.length >= max) {
      box.appendChild(el("p", "You have reached the limit of " + max + " custom webhooks. Delete one before adding another.", "muted"));
    }
    if (!eps.length) {
      box.appendChild(el("p", "No custom webhooks saved yet.", "muted"));
      return;
    }
    eps.forEach(function (ep) {
      var item = el("div", "", "pl-item");
      var head = el("div", "", "pl-item-head");
      head.appendChild(el("strong", ep.label));
      if (!ep.active) head.appendChild(el("span", "Paused", "st st-warn"));
      item.appendChild(head);
      item.appendChild(el("div", ep.url, "muted pl-url"));
      item.appendChild(el("div", "Events: " + (ep.events || []).join(", "), "muted"));
      var acts = el("div", "", "btns");
      if (ep.active) {
        acts.appendChild(button("Test", function (btn) {
          btn.disabled = true;
          say("wh-msg", "Sending test notification to " + ep.label + "…");
          api("POST", "/api/v1/admin/webhook-endpoints/" + encodeURIComponent(ep.id) + "/test", {})
            .then(function (res) {
              var epoch = SESSION_EPOCH;
              var targetId = res && res.delivery_id;
              PAGE.deliveries = 0;
              loadDeliveries();
              var tries = 0;
              (function check() {
                if (epoch !== SESSION_EPOCH || !csrf) { btn.disabled = false; return; }
                api("GET", "/api/v1/webhook-deliveries?limit=10").then(function (list) {
                  if (epoch !== SESSION_EPOCH || !csrf) { btn.disabled = false; return; }
                  var t = null;
                  for (var i = 0; i < list.length; i++) {
                    if (targetId ? list[i].id === targetId : (list[i].event === "webhook.test" && list[i].endpoint_id === ep.id)) {
                      t = list[i];
                      break;
                    }
                  }
                  if (t && t.status === "delivered") { say("wh-msg", ep.label + " received the test notification."); btn.disabled = false; PAGE.deliveries = 0; loadDeliveries(); return; }
                  if (t && t.status === "failed") { say("wh-msg", ep.label + " rejected the test" + (t.last_error ? " (" + String(t.last_error).slice(0, 120) + ")" : "") + ".", true); btn.disabled = false; PAGE.deliveries = 0; loadDeliveries(); return; }
                  if (++tries > 6) { say("wh-msg", "Test queued for " + ep.label + ". Check the Notification log below.", false); btn.disabled = false; PAGE.deliveries = 0; loadDeliveries(); return; }
                  if (t && t.attempts > 0 && t.last_error) say("wh-msg", ep.label + " has not accepted it yet, retrying… (" + String(t.last_error).slice(0, 80) + ")", true);
                  setTimeout(check, 2000);
                }).catch(function (e) { if (epoch === SESSION_EPOCH && csrf) { say("wh-msg", (e && e.message) || "Could not check test delivery status.", true); PAGE.deliveries = 0; loadDeliveries(); } btn.disabled = false; });
              })();
            })
            .catch(function (e) { say("wh-msg", e.message, true); btn.disabled = false; });
        }, "small primary"));
      }
      acts.appendChild(button(ep.active ? "Pause" : "Resume", function (btn) {
        btn.disabled = true;
        api("POST", "/api/v1/admin/webhook-endpoints/" + encodeURIComponent(ep.id) + "/toggle", { active: !ep.active })
          .then(function () {
            say("wh-msg", ep.active ? "Webhook paused. Events while paused wait until you resume." : "Webhook resumed.");
            loadCustomWebhooks();
            loadDeliveries();
          })
          .catch(function (e) { say("wh-msg", e.message, true); })
          .then(function () { btn.disabled = false; });
      }, "small"));
      acts.appendChild(button("New secret", function (btn) {
        var pwEl = $("wh-pw"), codeEl = $("wh-code");
        var pwVal = pwEl ? pwEl.value : "";
        var codeVal = codeEl ? codeEl.value.trim() : "";
        if (!pwVal && codeVal.indexOf("pkf:") !== 0) {
          say("wh-msg", "Enter your admin password above (or approve with your passkey) before making a new signing secret.", true);
          focusStepUpField(pwEl, codeEl);
          return;
        }
        askConfirm({
          title: "Make a new signing secret for \"" + ep.label + "\"?",
          body: "The current secret stops working right away. Update your receiver with the new secret.",
          cancel: "Keep current",
          ok: "Make new secret"
        }).then(function (yes) {
          if (!yes) return;
          btn.disabled = true;
          api("POST", "/api/v1/admin/webhook-endpoints/" + encodeURIComponent(ep.id) + "/rotate", { admin_password: pwVal, code: codeVal })
            .then(function (res) {
              if (pwEl) pwEl.value = "";
              if (codeEl) codeEl.value = "";
              resetPkInputs();
              showCustomHookSecret(res && res.webhook_secret, ep.label, ep.id);
              say("wh-msg", "New signing secret created for " + ep.label + ". Copy it below — it is shown once.");
            })
            .catch(function (e) { say("wh-msg", e.message, true); })
            .then(function () { btn.disabled = false; });
        });
      }, "small"));
      acts.appendChild(button("Delete", function (btn) {
        askConfirm({
          title: "Delete \"" + ep.label + "\"?",
          body: "This server will stop sending notifications to this address. Pending deliveries for it will be cleared; past completed logs stay.",
          cancel: "Keep it",
          ok: "Delete webhook"
        }).then(function (yes) {
          if (!yes) return;
          btn.disabled = true;
          api("DELETE", "/api/v1/admin/webhook-endpoints/" + encodeURIComponent(ep.id))
            .then(function () { if (customHookSecretEpId === ep.id) showCustomHookSecret(null); say("wh-msg", "Webhook deleted."); loadCustomWebhooks(); loadDeliveries(); })
            .catch(function (e) { say("wh-msg", e.message, true); })
            .then(function () { btn.disabled = false; });
        });
      }, "small"));
      item.appendChild(acts);
      box.appendChild(item);
    });
  }).catch(function () { retryCard(box, "Could not load custom webhooks.", loadCustomWebhooks); });
}
if ($("wh-add")) {
  $("wh-add").addEventListener("click", function () {
    var btn = $("wh-add");
    var url = ($("wh-url").value || "").trim();
    var label = ($("wh-label").value || "").trim();
    var pwEl = $("wh-pw"), codeEl = $("wh-code");
    var pwVal = pwEl ? pwEl.value : "";
    var codeVal = codeEl ? codeEl.value.trim() : "";
    if (!url) return say("wh-msg", "Enter a webhook address first.", true);
    var events = [];
    if ($("wh-ev-paylink") && $("wh-ev-paylink").checked) events.push("pay_link.paid", "pay_link.overpaid");
    if ($("wh-ev-invoice") && $("wh-ev-invoice").checked) events.push("invoice.paid", "invoice.overpaid");
    if (!events.length) return say("wh-msg", "Choose at least one event to send.", true);
    if (!pwVal && codeVal.indexOf("pkf:") !== 0) {
      say("wh-msg", "Enter your admin password (or approve with your passkey) first.", true);
      focusStepUpField(pwEl, codeEl);
      return;
    }
    btn.disabled = true;
    api("POST", "/api/v1/admin/webhook-endpoints", { label: label, url: url, events: events, admin_password: pwVal, code: codeVal })
      .then(function (res) {
        $("wh-label").value = "";
        $("wh-url").value = "";
        if (pwEl) pwEl.value = "";
        if (codeEl) codeEl.value = "";
        resetPkInputs();
        var savedLabel = (res && res.endpoint && res.endpoint.label) || label;
        var savedId = res && res.endpoint && res.endpoint.id;
        showCustomHookSecret(res && res.webhook_secret, savedLabel, savedId);
        say("wh-msg", "Webhook saved. Copy the signing secret below — it is shown once.");
        loadCustomWebhooks();
      })
      .catch(function (e) { say("wh-msg", e.message, true); })
      .then(function () { btn.disabled = false; });
  });
}

$("rotate").addEventListener("click", function () {
  var pwEl = $("rot-pw"), codeEl = $("rot-code");
  var pwVal = pwEl ? pwEl.value : "";
  var codeVal = codeEl ? codeEl.value.trim() : "";
  if (!pwVal && codeVal.indexOf("pkf:") !== 0) {
    say("rotate-msg", "Enter your admin password (or approve with your passkey) first.", true);
    focusStepUpField(pwEl, codeEl);
    return;
  }
  askConfirm({ title: "Make a new API key?", body: "The current key stops working immediately, so your WooCommerce site (a different website from this admin page) cannot take payments until the new key is pasted into its Bitcoin settings. The new key is shown only once.", cancel: "Keep current", ok: "Make new key" }).then(function (yes) {
    if (!yes) return;
    api("POST", "/api/v1/stores/rotate-key", { admin_password: pwVal, code: codeVal }).then(function (r) {
      if (pwEl) pwEl.value = "";
      if (codeEl) codeEl.value = "";
      resetPkInputs();
      $("newkey").textContent = r.api_key || ""; $("key-box").classList.remove("hidden"); say("rotate-msg", "Done. Copy the key now — it can't be shown again.");
    }).catch(function (e) { say("rotate-msg", e.message, true); });
  });
});

$("pw-save").addEventListener("click", function () {
  var btn = $("pw-save"); btn.disabled = true;
  api("POST", "/admin/password", { current: $("pw-cur").value, "new": $("pw-new").value, code: $("pw-code").value }).then(function () {
    $("pw-cur").value = ""; $("pw-new").value = ""; pwChanged = true; signedOut();
  }).catch(function (e) { say("pw-msg", e.message, true); }).then(function () { btn.disabled = false; });
});

$("bk-go").addEventListener("click", function () {
  if (!$("bk-admin").value) { say("bk-msg", "Type your admin password first.", true); return; }
  var btn = $("bk-go"); btn.disabled = true; say("bk-msg", "Preparing your backup… this can take a few seconds.");
  var included = false;
  fetch("/admin/backup", { method: "POST", credentials: "same-origin",
    headers: { "content-type": "application/json", "x-ebp-csrf": csrf },
    body: JSON.stringify({ admin_password: $("bk-admin").value, code: $("bk-code").value }) })
    .then(function (r) {
      if (!r.ok) return r.text().then(function (t) {
        var j = null; try { j = JSON.parse(t); } catch (e) {}
        if (r.status === 401) { signedOut(); throw new Error("Please sign in again."); }
        throw new Error((j && j.error && j.error.message) || (j && j.message) || ("Backup failed (" + r.status + ")"));
      });
      included = r.headers.get("x-ebp-wallet-included") === "true";
      // Named by this computer's own clock, like the spreadsheet downloads: a readable day and time.
      var d = new Date(), pad = function (n) { return (n < 10 ? "0" : "") + n; };
      var when = d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate()) + "-" + pad(d.getHours()) + pad(d.getMinutes());
      return r.blob().then(function (b) { return { blob: b, name: "ebp-backup-" + when + ".ebpbackup" }; });
    })
    .then(function (f) {
      var a = document.createElement("a");
      a.href = URL.createObjectURL(f.blob); a.download = f.name;
      document.body.appendChild(a); a.click(); a.remove();
      setTimeout(function () { URL.revokeObjectURL(a.href); }, 10000);
      $("bk-admin").value = ""; $("bk-code").value = "";
      say("bk-msg", "Saved as " + f.name + ". " + (included ? "It includes your wallet files." : "Your wallet runs outside this app, so its files are NOT inside; your recovery words are its backup.") + " Keep it somewhere safe, away from this server.");
      celebrate("mech", "Fortress secured!", "Your encrypted backup is downloaded and safe.");
    })
    .catch(function (e) { say("bk-msg", e.message, true); })
    .then(function () { btn.disabled = false; resetPkInputs(); });
});

$("ck-go").addEventListener("click", function () {
  var f = $("ck-file").files[0], pw = $("ck-pw").value;
  if (!f) { say("ck-msg", "Choose the backup file first.", true); return; }
  if (!pw) { say("ck-msg", "Type the password for that backup.", true); return; }
  var btn = $("ck-go"); btn.disabled = true; say("ck-msg", "Opening the backup\u2026 this can take a few seconds.");
  var pwBytes = new TextEncoder().encode(pw);
  var head = new Uint8Array(4); new DataView(head.buffer).setUint32(0, pwBytes.length, false);
  fetch("/admin/backup/check", { method: "POST", credentials: "same-origin",
    headers: { "content-type": "application/octet-stream", "x-ebp-csrf": csrf },
    body: new Blob([head, pwBytes, f]) })
    .then(function (r) {
      return r.text().then(function (t) {
        var j = null; try { j = JSON.parse(t); } catch (e) {}
        if (r.status === 401) { signedOut(); throw new Error("Please sign in again."); }
        if (r.status === 413) throw new Error("That file is too large to be one of this app\u2019s backups.");
        if (!r.ok) throw new Error((j && j.error && j.error.message) || (j && j.message) || ("Check failed (" + r.status + ")"));
        return j;
      });
    })
    .then(function (j) {
      $("ck-pw").value = "";
      var holds = [j.has_database ? "your order history and settings" : null, j.has_key ? "the key that protects them" : null, j.wallet_included ? "your wallet files" : null].filter(Boolean).join(", ");
      say("ck-msg", "This backup is good. It opens and holds " + j.file_count + " files: " + holds + "." + (j.wallet_included ? "" : " Your wallet runs outside this app, so its files are not inside; your recovery words are its backup."));
      celebrate("mech", "Backup verified!", "Rock solid \u2014 every file inside opened cleanly.");
    })
    .catch(function (e) { say("ck-msg", e.message, true); })
    .then(function () { btn.disabled = false; });
});

// What "Move my money now" tells the owner. Money that could not be part of the send is named
// with its amount and the reason, so it never looks like part of the till went missing.
function sweepMessage(r) {
  if (r && typeof r.message === "string" && r.message) return r.message;
  var why = { renewing: " are being renewed by the Ark server and are locked for now.", collecting: " from a Lightning payment is still being collected.", confirming: " is waiting for network confirmations." };
  var rest = (r.held_back || []).filter(function (h) { return why[h.kind] && Number(h.sats) > 0; }).map(function (h) { return fmtSats(h.sats) + why[h.kind]; });
  var tail = rest.length ? " " + rest.join(" ") + " Try again in a few minutes to move the rest." : "";
  if (r.swept_sats) return "Sent " + fmtSats(r.swept_sats) + " to your payout address. It can take a few minutes to arrive." + (rest.length ? " Not included:" + tail : "");
  if (rest.length) return "Nothing could be moved right now." + tail;
  return r.note || "Nothing to move right now.";
}
$("sweep-go").addEventListener("click", function () {
  askConfirm({ title: "Move your money now?", body: "Everything in the till is sent to your payout address now.", cancel: "Not now", ok: "Move it", danger: false }).then(function (yes) {
    if (!yes) return;
    $("sweep-go").disabled = true;
    api("POST", "/admin/sweep", {}).then(function (r) {
      say("sweep-msg", sweepMessage(r));
      if (r && Number(r.swept_sats) > 0) {
        SWEEP_CELEBRATED_AT = Date.now();
        celebrate("cat", "Cha-ching! " + fmtSats(r.swept_sats) + " swept!", "Bitcoin pouring straight into your wallet.");
      }
    }).catch(function (e) { say("sweep-msg", e.message, true); }).then(function () { $("sweep-go").disabled = false; });
  });
});

function loadPayout() {
  var g = ++GEN.payout;
  api("GET", "/api/v1/payout").then(function (p) {
    if (g !== GEN.payout) return;
    // Where it goes now: a type pill and the address in groups of four (easier to check
    // against your wallet). The groups are spaced by style only, so a copy has no spaces.
    var pillTxt = { ark: "Ark", onchain: "On-chain" }, kp = $("po-kind-pill"), now = $("po-now");
    clear(now);
    if (p.address) {
      String(p.address).match(/.{1,4}/g).forEach(function (g) { now.appendChild(el("span", g, "chunk")); });
      kp.textContent = (p.display && p.display.kind_label) || pillTxt[p.kind] || p.kind; kp.classList.remove("hidden");
    } else {
      now.textContent = "No payout address yet. Money stays on this server until you add one.";
      kp.classList.add("hidden");
    }
    PO.live = !!p.live;
    PO.savedKind = p.kind || "";
    PO.locked = !!p.set_by_server_config;
    PO.pool = p.pool || null;
    renderPoKinds();
    renderPoPool();
    $("sweep-box").classList.toggle("hidden", !p.address);
    $("min-box").classList.toggle("hidden", !p.address);
    $("fold-when").classList.toggle("hidden", !p.address);
    $("fold-send-now").classList.toggle("hidden", !p.address);
    if (p.address) {
      minKind = p.kind === "onchain" ? "onchain" : "ark";
      minFloor = p.sweep_min_floor_sats || 1500;
      smallCoin = p.small_coin_sats || 1300;
      exitMin = p.exit_min_sats || 50000;
      var sm = p.sweep_min_sats || minFloor;
      $("min-sub").textContent = "The server sends your money on once the till holds " + fmtSats(sm) + (p.sweep_min_is_custom ? " (your setting)." : ".");
      $("min-now").textContent = "The server sends all of the money in the till to your payout address once it holds at least " + fmtSats(sm) + (p.sweep_min_is_custom ? " (your setting)" : " (the default, which is also the lowest we allow)") + ". Changing it needs your admin password and takes effect right away; it cannot send money anywhere new.";
      $("min-why").textContent = (p.display && p.display.min_why) || (minKind === "onchain"
        ? "We recommend much more than the lowest amount: every on-chain withdrawal pays a network fee that can be high and changes a lot from day to day, so fewer, bigger withdrawals cost far less. It is your decision. If you expect small amounts, an Ark payout address is almost free to send to."
        : plainSats(minFloor) + " is the lowest to ensure reliability.");
      $("min-new").min = String(minFloor);
      $("min-reset").classList.toggle("hidden", !p.sweep_min_is_custom);
      $("sweep-small").textContent = smallCoin.toLocaleString("en-US");
    }
    var pend = p.pending_address;
    $("po-pending").classList.toggle("hidden", !pend);
    $("po-cancel-box").classList.toggle("hidden", !pend);
    if (pend) { var m = $("po-pending"); m.className = "msg bad"; m.textContent = "A change to " + pend + " takes effect " + when(p.pending_effective_at * 1000) + ". Until then the current address is used."; }
    $("po-form").classList.toggle("hidden", !!p.set_by_server_config);
    if (p.set_by_server_config) $("po-now").textContent += " (set in the server's configuration; change it there)";
  }).catch(function (e) { $("po-now").textContent = e.message; });
}
// Step 1 of the payout form: two cards, Ark or on-chain. Pasting an address picks the
// matching card by itself, so the card shown can never disagree with the address.
var PO = { kind: "ark", live: false, savedKind: "", locked: false, pool: null, csvText: "" };
function shortAddr(a) {
  var s = String(a || "");
  return s.length > 16 ? s.slice(0, 8) + "\u2026" + s.slice(-6) : s;
}
function renderPoPool() {
  var fold = $("po-pool-fold"), banner = $("po-pool-banner"), detail = $("po-pool-detail"), clearBtn = $("po-pool-clear");
  if (!fold) return;
  var pool = PO.pool || { active_total: 0, active_remaining: 0, active_used: 0, pending_count: 0 };
  var hasPool = (pool.active_total > 0) || (pool.pending_count > 0);
  var showAdvanced = !PO.locked && (PO.kind === "onchain" || PO.savedKind === "onchain" || hasPool);
  fold.classList.toggle("hidden", !showAdvanced);
  if (clearBtn) clearBtn.classList.toggle("hidden", !hasPool);

  if (banner) {
    clear(banner);
    if (!hasPool) {
      banner.className = "hidden";
    } else {
      banner.className = "";
      var pendingDue = pool.pending_count > 0 && pool.pending_effective_at && (pool.pending_effective_at * 1000 <= Date.now());
      var activeErr = (typeof pool.active_decrypt_error === "boolean") ? pool.active_decrypt_error : (!!pool.decrypt_error && !(pendingDue && pool.active_remaining > 0));
      var pendingErr = (typeof pool.pending_decrypt_error === "boolean") ? pool.pending_decrypt_error : (!!pool.decrypt_error && pendingDue);
      if (pool.decrypt_error || activeErr || pendingErr) {
        var deText = (activeErr && pendingErr)
          ? "Your saved and pending on-chain address lists could not be read (the server encryption key may have changed). Automatic payouts are using your fallback address above until you clear these lists or upload a new CSV."
          : (pendingErr && !activeErr)
            ? (pool.active_remaining > 0
                ? "Your pending on-chain address list could not be read (the server encryption key may have changed). Your current address list is still active; cancel the pending list below or upload a new CSV."
                : (pool.exhausted
                    ? "Your pending on-chain address list could not be read (the server encryption key may have changed). Your current address list is readable but used up (payouts are using your fallback address above); cancel the pending list below or upload a new CSV."
                    : "Your pending on-chain address list could not be read (the server encryption key may have changed). Automatic payouts are using your fallback address above; cancel the pending list below or upload a new CSV."))
            : "Your saved on-chain address list could not be read (the server encryption key may have changed). Automatic payouts are using your fallback address above until you remove this list or upload a new CSV.";
        var de = el("p", deText, "msg bad");
        banner.appendChild(de);
      } else if (pool.exhausted) {
        var ex = el("p", "Fresh address list used up (0 of " + pool.active_total + " left). On-chain payouts are using your fallback address above until you upload a new CSV.", "msg warn");
        banner.appendChild(ex);
      } else if (pool.low) {
        var lw = el("p", "Fresh address list running low: " + pool.active_remaining + " of " + pool.active_total + " left" + (pool.next_address ? " (next: " + shortAddr(pool.next_address) + ")" : "") + ". Upload a new CSV soon.", "msg warn");
        banner.appendChild(lw);
      } else if (pool.active_total > 0) {
        var ok = el("p", "Fresh address list active: " + pool.active_remaining + " of " + pool.active_total + " unused" + (pool.next_address ? " · next payout: " + shortAddr(pool.next_address) : "") + ".", "muted");
        banner.appendChild(ok);
      }
      if (pool.pending_count > 0) {
        if (!pendingErr) {
          var pm = el("p", "A new list of " + pool.pending_count + " fresh addresses takes effect " + when(pool.pending_effective_at * 1000) + ".", "msg bad");
          banner.appendChild(pm);
        }
        var cb = el("button", "Cancel pending address list", "small"); cb.type = "button"; cb.id = "po-pool-cancel";
        cb.addEventListener("click", function () {
          cb.disabled = true;
          api("POST", "/admin/payout/pool/cancel", {}).then(function () {
            say("po-pool-msg", "Cancelled the pending address list.");
            loadPayout();
          }).catch(function (e) { cb.disabled = false; say("po-pool-msg", e.message, true); });
        });
        var cwrap = el("div", "", "btns"); cwrap.appendChild(cb);
        banner.appendChild(cwrap);
      }
    }
  }
  if (detail) {
    if (pool.active_total > 0) {
      detail.textContent = "Currently loaded: " + pool.active_remaining + " unused of " + pool.active_total + " (" + pool.active_used + " used). Uploading a new CSV replaces this list after the safety delay.";
    } else {
      detail.textContent = "No address list uploaded yet.";
    }
  }
}
function poKindOf(addr) {
  var a = String(addr || "").trim().toLowerCase();
  if (/^t?ark1/.test(a)) return "ark";
  if (/^(bc1|tb1|bcrt1)/.test(a) || /^[123mn][1-9a-hj-np-z]{25,34}$/i.test(String(addr || "").trim())) return "onchain";
  return "";
}
function renderPoKinds() {
  var box = $("po-kinds"); clear(box);
  var cards = [
    ["ark", "Ark", "Recommended", ["Instant and almost free.", "Only a little is kept on this server.", PO.live ? "Needs an Ark wallet set to ark.second.tech, such as Noah or Ark\u00e9." : "On this play-money server: an Ark wallet on signet."]],
    ["onchain", "On-chain Bitcoin", "", ["Works with any Bitcoin wallet.", "Waits for network fees to be low; each send is at least 50,000 sats.", "By default every payout goes to one address; for better privacy you can upload a CSV of fresh addresses below."]]
  ];
  cards.forEach(function (c) {
    var on = PO.kind === c[0], b = el("button", "", "po-kind" + (on ? " on" : ""));
    b.type = "button"; b.setAttribute("role", "radio"); b.setAttribute("aria-checked", on ? "true" : "false"); b.id = "po-kind-" + c[0];
    var t = el("span", "", "pk-title"); t.appendChild(el("span", "", "pk-tick")); t.appendChild(document.createTextNode(c[1]));
    if (c[2]) t.appendChild(el("span", c[2], "pk-rec"));
    b.appendChild(t);
    var ul = el("ul", "", "pk-list"); c[3].forEach(function (x) { ul.appendChild(el("li", x)); }); b.appendChild(ul);
    b.addEventListener("click", function () { PO.kind = c[0]; $("po-switched").className = "msg hidden"; renderPoKinds(); renderPoPool(); });
    b.addEventListener("keydown", function (e) {
      if (e.key !== "ArrowLeft" && e.key !== "ArrowRight" && e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
      e.preventDefault();
      var next = c[0] === "ark" ? "onchain" : "ark";
      PO.kind = next;
      $("po-switched").className = "msg hidden";
      renderPoKinds();
      renderPoPool();
      var target = $("po-kind-" + next);
      if (target) target.focus();
    });
    box.appendChild(b);
  });
  var ex = PO.kind === "ark" ? (PO.live ? "ark1" : "tark1") : (PO.live ? "bc1 (older wallets: 1 or 3)" : "tb1");
  $("po-addr-label").textContent = PO.kind === "ark" ? "Your Ark address" : "Your Bitcoin address";
  $("po-addr").placeholder = PO.kind === "ark" ? (PO.live ? "ark1\u2026" : "tark1\u2026") : (PO.live ? "bc1\u2026" : "tb1\u2026");
  $("po-hint").textContent = "It starts with " + ex + ". Use a wallet you control, not an exchange deposit address.";
}
$("po-addr").addEventListener("input", function () {
  var k = poKindOf($("po-addr").value), m = $("po-switched");
  if (k && k !== PO.kind) {
    PO.kind = k; renderPoKinds(); renderPoPool();
    m.textContent = k === "ark" ? "This is an Ark address, so Ark is now selected." : "This is an on-chain Bitcoin address, so On-chain Bitcoin is now selected.";
    m.className = "msg warn";
  } else if (!k) { m.className = "msg hidden"; }
});
if ($("po-pool-file")) {
  $("po-pool-file").addEventListener("change", function () {
    var f = this.files && this.files[0];
    PO.csvText = "";
    if (!f) { $("po-pool-file-info").textContent = ""; return; }
    if (f.size > 512 * 1024) {
      $("po-pool-file-info").textContent = "";
      say("po-pool-msg", "That file is larger than 512 KB. Split it into smaller batches.", true);
      return;
    }
    var reader = new FileReader();
    reader.onload = function () {
      PO.csvText = String(reader.result || "");
      $("po-pool-file-info").textContent = "Selected: " + f.name + " (" + Math.max(1, Math.round(f.size / 1024)) + " KB)";
      $("po-pool-msg").className = "msg hidden";
    };
    reader.onerror = function () {
      say("po-pool-msg", "Could not read that file.", true);
    };
    reader.readAsText(f);
  });
}
if ($("po-pool-go")) {
  $("po-pool-go").addEventListener("click", function () {
    if (!PO.csvText.trim()) { say("po-pool-msg", "Choose a CSV file of Bitcoin addresses first.", true); return; }
    var btn = $("po-pool-go"); btn.disabled = true;
    say("po-pool-msg", "Checking every address…");
    api("POST", "/admin/payout/pool/upload", {
      csv: PO.csvText,
      admin_password: $("po-pool-pw").value,
      code: $("po-pool-code").value
    }).then(function (r) {
      PO.csvText = "";
      if ($("po-pool-file")) $("po-pool-file").value = "";
      $("po-pool-file-info").textContent = "";
      $("po-pool-pw").value = ""; $("po-pool-code").value = "";
      var dup = r.duplicates_skipped ? " (" + r.duplicates_skipped + " duplicate" + (r.duplicates_skipped === 1 ? "" : "s") + " skipped)" : "";
      say("po-pool-msg", r.applied_now
        ? "Loaded " + r.uploaded + " fresh on-chain address" + (r.uploaded === 1 ? "" : "es") + dup + ". Each on-chain payout will use the next one."
        : "Queued " + r.uploaded + " fresh on-chain address" + (r.uploaded === 1 ? "" : "es") + dup + ". For safety it takes effect in about " + r.change_delay_hours + " hours; you can cancel until then.");
      loadPayout();
    }).catch(function (e) { say("po-pool-msg", e.message, true); }).then(function () { btn.disabled = false; });
  });
}
if ($("po-pool-clear")) {
  $("po-pool-clear").addEventListener("click", function () {
    var pw = $("po-pool-pw").value;
    var code = $("po-pool-code").value;
    if (!pw && !code) { say("po-pool-msg", "Confirm with your passkey or admin password above first to remove the address list.", true); return; }
    askConfirm({
      title: "Remove on-chain address list?",
      body: "Future on-chain payouts will go back to your single saved payout address.",
      cancel: "Keep list",
      ok: "Remove list"
    }).then(function (yes) {
      if (!yes) return;
      var btn = $("po-pool-clear"); btn.disabled = true;
      api("POST", "/admin/payout/pool/clear", {
        admin_password: $("po-pool-pw").value,
        code: $("po-pool-code").value
      }).then(function () {
        $("po-pool-pw").value = ""; $("po-pool-code").value = "";
        say("po-pool-msg", "Address list removed. Payouts will use your single saved address.");
        loadPayout();
      }).catch(function (e) { say("po-pool-msg", e.message, true); }).then(function () { btn.disabled = false; });
    });
  });
}
$("po-go").addEventListener("click", function () {
  var b = $("po-go"); b.disabled = true;
  api("POST", "/admin/payout", { address: $("po-addr").value, admin_password: $("po-pw").value, code: $("po-code").value }).then(function (r) {
    $("po-addr").value = ""; $("po-pw").value = ""; $("po-code").value = ""; $("po-switched").className = "msg hidden";
    say("po-msg", r.applied_now ? "Saved. Payouts now go to the new address." : "Saved. For safety it takes effect in about " + r.change_delay_hours + " hours; you can cancel until then. If you are having any issues, you can also use \"Pause new payments\" under Safety below.");
    celebrate("judge", "Case closed!", r.applied_now ? "Your payout address is locked in." : "New payout address queued safely.");
    loadPayout();
  }).catch(function (e) { say("po-msg", e.message, true); }).then(function () { b.disabled = false; });
});
function saveMin(value, btn) {
  btn.disabled = true;
  api("POST", "/admin/payout/min", { kind: minKind, min_sats: value, admin_password: $("min-pw").value, code: $("min-code").value }).then(function (r) {
    $("min-new").value = ""; $("min-usd").textContent = ""; $("min-pw").value = ""; $("min-code").value = "";
    say("min-msg", value === null ? "Saved. Back to the default: " + plainSats(r.sweep_min_floor_sats) + "." : "Saved. The server now sends everything once the till holds at least " + plainSats(r.sweep_min_sats) + "." + (minWarn(value) ? " " + minWarn(value) : ""));
    loadPayout();
  }).catch(function (e) { say("min-msg", e.message, true); }).then(function () { btn.disabled = false; });
}
$("min-go").addEventListener("click", function () {
  clearTimeout(minTimer);
  var raw = $("min-new").value.trim();
  var n = Number(raw);
  if (!raw || !Number.isInteger(n) || n < 1) { say("min-msg", "Type a whole number of sats, for example " + (minKind === "onchain" ? "100000" : "3000") + ".", true); return; }
  if (n < minFloor) { say("min-msg", floorWhy(minKind, n), true); return; }
  saveMin(n, $("min-go"));
});
$("min-reset").addEventListener("click", function () { saveMin(null, $("min-reset")); });
$("po-cancel").addEventListener("click", function () {
  api("POST", "/admin/payout/cancel", {}).then(function () { say("po-msg", "Cancelled. Nothing changed."); loadPayout(); }).catch(function (e) { say("po-msg", e.message, true); });
});

// ---- Pause new payments (added because of the PHP2Shell bugs that can take over a PHP shop; see docs/dev/SHOP_COMPROMISE.md) ----
// Counts the owner's own pause/resume clicks, so a slower, older answer from the
// start-up session check can never overwrite what they just did.
var pauseClicks = 0;
function setPaused(p, btn, code, msgEl) {
  if (btn) btn.disabled = true;
  pauseClicks++;
  api("POST", "/admin/pause", { paused: p, code: code || "" }).then(function () { paused = p; renderPause(); })
    .catch(function (e) {
      if (msgEl) { msgEl.className = "msg bad"; msgEl.textContent = e.message; } else say("pause-msg", e.message, true);
      if (btn) btn.disabled = false;
    });
}
// The Resume button, with a code box that shows only while two-step sign-in is on.
// (Pausing never asks for a code: it is the emergency button.)
function resumeRow() {
  var w = el("div");
  var cw = el("div"); cw.className = "needcode" + (twofaOn ? "" : " hidden");
  var lab = el("label", "Code from your authenticator app"); var inp = document.createElement("input");
  inp.type = "text"; inp.inputMode = "numeric"; inp.autocomplete = "off"; inp.placeholder = "6 digits";
  inp.id = "resume-code-" + (++resumeBoxes); lab.setAttribute("for", inp.id);
  cw.appendChild(lab); cw.appendChild(inp); w.appendChild(cw);
  var msg = el("p", "", "msg hidden");
  var b = el("div", "", "btns");
  b.appendChild(button("Resume payments", function (btn) { msg.className = "msg hidden"; setPaused(false, btn, inp.value, msg); }, "primary"));
  w.appendChild(b); w.appendChild(msg);
  return w;
}
var resumeBoxes = 0;
function renderPause() {
  var box = $("pause-card"), top = $("paused-card"); clear(box); clear(top);
  top.classList.toggle("hidden", !paused);
  if (paused) {
    top.appendChild(el("strong", "New Bitcoin payments are paused", "bad"));
    top.appendChild(el("p", "Customers can't start a new Bitcoin payment. Payments already started still finish.", "muted"));
    top.appendChild(resumeRow());
    box.appendChild(el("p", "Paused. Customers can't start new Bitcoin payments; ones already started still finish.", "muted"));
    box.appendChild(resumeRow());
  } else {
    box.appendChild(el("p", "Bitcoin payments are on. If you think your shop was hacked, or something looks wrong, pause here first: customers can't start a new Bitcoin payment (ones already started still finish). You can resume any time.", "muted"));
    var pb = el("div", "", "btns"); pb.appendChild(button("Pause new payments", function (b) { setPaused(true, b); })); box.appendChild(pb);
  }
  var m = el("p", "", "msg hidden"); m.id = "pause-msg"; box.appendChild(m);
}

// ---- Limit the shop's key to the shop's address ----
function loadKeylock() {
  api("POST", "/admin/keylock/status", {}).then(showKeylock).catch(function () {});
}
function showKeylock(r) {
  if (document.activeElement !== $("kl-addr")) $("kl-addr").value = (r.addresses || []).join(", ");
  var b = $("kl-blocked");
  if (r.last_blocked_address) { b.textContent = "A request with your shop key from " + r.last_blocked_address + " (" + when(r.last_blocked_at * 1000) + ") was refused. If that is your shop, add this address."; b.classList.remove("hidden"); }
  else b.classList.add("hidden");
}
$("kl-save").addEventListener("click", function () {
  var btn = $("kl-save"); btn.disabled = true;
  api("POST", "/admin/keylock/save", { addresses: $("kl-addr").value, code: $("kl-code").value }).then(function (r) {
    $("kl-code").value = "";
    showKeylock(r);
    say("kl-msg", (r.addresses || []).length ? "Saved. Only these addresses can use your shop's key. Test your shop checkout now." : "Saved. No limit: the key works from anywhere.");
  }).catch(function (e) { say("kl-msg", e.message, true); }).then(function () { btn.disabled = false; });
});

// ---- Two-step sign-in ----
function applyTwofa(on, declined) {
  twofaOn = on; twofaDeclined = declined;
  var f = document.querySelectorAll(".needcode");
  for (var i = 0; i < f.length; i++) f[i].classList.toggle("hidden", !on);
}
function loadTwofa() {
  var g = ++GEN.twofa;
  var clicksAtStart = pauseClicks;
  return fetch("/admin/session", { credentials: "same-origin" }).then(function (r) { if (!r.ok) throw new Error("session"); return r.json(); }).then(function (s) {
    if (g !== GEN.twofa || !csrf || !s || !s.authenticated) return;
    applyTwofa(!!s.twofa, !!s.twofa_declined);
    passkeysOn = !!s.passkeys; passkeyFirstOn = !!s.passkey_first; passkeyFirstLogin = !!s.passkey_first_login; decoratePasskeyInputs();
    if (clicksAtStart === pauseClicks) { paused = !!s.paused; renderPause(); }
    renderPrompt();
    if (!twofaBusy && !$("v-set").classList.contains("hidden")) renderTwofaCard();
  }).catch(function () { if (g === GEN.twofa) delete FRESH.twofa; });
}
var twofaBusy = false;
function field(id, label, type, ph) {
  var w = el("div");
  var l = el("label", label); l.setAttribute("for", id); w.appendChild(l);
  var i = document.createElement("input"); i.id = id; i.type = type === "tel" ? "text" : (type || "text"); i.autocomplete = "off"; i.spellcheck = false;
  if (type === "tel") { i.inputMode = "numeric"; i.autocomplete = "one-time-code"; i.autocapitalize = "none"; }
  if (ph) i.placeholder = ph;
  w.appendChild(i); return w;
}
function button(text, fn, cls) { var b = el("button", text); b.type = "button"; if (cls) b.className = cls; b.addEventListener("click", function () { fn(b); }); return b; }
var LESS_SECURE = "Password only is less secure: anyone who learns your password can sign in and change where your money goes. You can turn on two-step sign-in any time in Settings.";

// Opens the two-step sign-in form in Settings (used by every "Turn on" button below).
function goTurnOnTwofa() { show("set"); openFold("twofa-card"); startTwofaForm(); $("twofa-card").scrollIntoView(); }

function renderPrompt() {
  var box = $("twofa-prompt"); clear(box);
  if (twofaOn || !csrf) { box.classList.add("hidden"); return; }
  if (twofaDeclined) {
    // They chose "password only" once. On a real-money server the reminder stays on Home, calm and
    // without a Skip button: it only goes away when two-step sign-in is on. Test servers are left alone.
    if (EBP_MODE !== "live") { box.classList.add("hidden"); return; }
    box.classList.remove("hidden");
    box.appendChild(el("strong", "Only your password protects this server"));
    box.appendChild(el("p", "This server holds real money. Anyone who learns your password can sign in here (a changed payout address still waits 24 hours before it takes effect). Two-step sign-in adds a 6-digit code from an app on your phone. It takes about two minutes.", "muted"));
    var rb = el("div", "", "btns");
    rb.appendChild(button("Turn on two-step sign-in", goTurnOnTwofa, "primary"));
    box.appendChild(rb);
    return;
  }
  box.classList.remove("hidden");
  box.appendChild(el("strong", "Add a second lock to your account"));
  box.appendChild(el("p", "Right now only your password protects this page. With two-step sign-in you also type a 6-digit code from an app on your phone, so someone who finds out your password still can't get in or change where your money goes. It takes about two minutes.", "muted"));
  var btns = el("div", "", "btns");
  btns.appendChild(button("Turn on (recommended)", goTurnOnTwofa, "primary"));
  btns.appendChild(button("Skip, use password only", function () {
    clear(box);
    box.appendChild(el("strong", "Use password only?"));
    var w = el("p", LESS_SECURE, "muted warnbox"); box.appendChild(w);
    var b2 = el("div", "", "btns");
    b2.appendChild(button("Turn on instead (recommended)", goTurnOnTwofa, "primary"));
    b2.appendChild(button("Skip anyway", function (b) {
      b.disabled = true;
      api("POST", "/admin/2fa/skip", {}).then(function () { applyTwofa(false, true); renderPrompt(); renderTwofaCard(); }).catch(function (e) { b.disabled = false; w.textContent = e.message; });
    }));
    box.appendChild(b2);
  }));
  box.appendChild(btns);
}

function renderTwofaCard() {
  var box = $("twofa-card"); clear(box);
  if (twofaOn) {
    box.appendChild(el("p", "On. Signing in needs your password and a second step: a 6-digit code from your authenticator app, or a passkey if you add one below. Changing your payout address, password or downloading a backup asks for it too.", "muted"));
    box.appendChild(el("p", "What is the difference? An app code is 6 numbers your phone app makes every 30 seconds, and you type them in. A passkey is a saved key in your password manager, phone or security key, and you approve it with a tap or a fingerprint instead of typing. Either one, together with your password, is two-step sign-in. Your backup codes work for both.", "muted"));
    box.appendChild(el("strong", "Authenticator app code"));
    var left = el("p", "", "muted"); box.appendChild(left);
    var passkeyNote = el("p", "", "muted hidden"); box.appendChild(passkeyNote);
    api("POST", "/admin/2fa/status", {}).then(function (s) {
      left.textContent = "Backup codes left: " + s.recovery_left + " of 10.";
      if (s.passkeys > 0) { passkeyNote.textContent = "To turn the app code off, first turn off your passkeys below: passkeys need it."; passkeyNote.classList.remove("hidden"); }
    }).catch(function () {});
    var out = el("div"); box.appendChild(out);
    var reveal = el("div", "", "btns");
    box.appendChild(reveal).appendChild(button("Turn off app code", function () {
      // The form below has its own confirm button, so this one goes away (a second
      // button next to it looked like two ways to do the same thing).
      reveal.classList.add("hidden");
      clear(out);
      out.appendChild(el("p", "This stops asking for the 6-digit code. If you have passkeys, turn those off first. With nothing left, anyone who learns your password can sign in and change where your money goes.", "muted warnbox"));
      out.appendChild(field("tf-off-pw", "Admin password", "password"));
      out.appendChild(field("tf-off-code", "Code from your authenticator app (or a backup code)", "tel", "6 digits"));
      var b = el("div", "", "btns");
      b.appendChild(button("Turn off app code", function (btn) {
        btn.disabled = true;
        api("POST", "/admin/2fa/disable", { admin_password: $("tf-off-pw").value, code: $("tf-off-code").value })
          .then(function () { applyTwofa(false, true); renderPrompt(); renderTwofaCard(); })
          .catch(function (e) { say("tf-msg", e.message, true); btn.disabled = false; });
      }));
      b.appendChild(button("Cancel", function () { renderTwofaCard(); }));
      out.appendChild(b);
      var m = el("p", "", "msg hidden"); m.id = "tf-msg"; out.appendChild(m);
    }));
    var pk = el("div", "", "passkeys"); pk.id = "pk-box"; box.appendChild(pk);
    loadPasskeys();
    return;
  }
  box.appendChild(el("p", twofaDeclined ? "Off (password only). Anyone who learns your password can sign in. Turn it on to also require a 6-digit code from an app on your phone." : "Off. Turn it on to also require a 6-digit code from an app on your phone when you sign in.", "muted"));
  box.appendChild(el("p", "Passkeys (a tap or fingerprint instead of typing a code) can be added once the app code is on.", "muted"));
  box.appendChild(el("div", "", "btns")).appendChild(button("Turn on", startTwofaForm, "primary"));
}

// ---- Passkeys (beta) ----
function passkeysCanSignIn() { return !!(window.PublicKeyCredential && navigator.credentials && navigator.credentials.get); }
function requestOptions(o) {
  return { publicKey: {
    challenge: b64uToBuf(o.challenge), rpId: o.rpId, timeout: o.timeout, userVerification: o.userVerification,
    allowCredentials: (o.allowCredentials || []).map(function (c) { return { type: c.type, id: b64uToBuf(c.id) }; })
  } };
}
function assertionBody(challenge, cred) {
  return {
    challenge: challenge, id: cred.id,
    client_data_json: bufToB64u(cred.response.clientDataJSON),
    authenticator_data: bufToB64u(cred.response.authenticatorData),
    signature: bufToB64u(cred.response.signature)
  };
}
function passkeyUseErrorText(e) {
  var n = e && e.name;
  if (n === "NotAllowedError") return "The passkey was cancelled or timed out. You can try again, or type your app code instead.";
  return (e && e.message) || "That did not work.";
}
// Sign in: one-tap passkey-first sign-in (no password needed when passkey-first is on).
$("login-pk-first-btn").addEventListener("click", function () {
  var m = $("login-err"); m.classList.add("hidden");
  var moved = $("login-pk-first-moved"); moved.classList.add("hidden");
  var btn = $("login-pk-first-btn"); btn.disabled = true;
  var options;
  api("POST", "/admin/login/passkey/begin", {}).then(function (r) {
    if (r.passkey_domain_moved) {
      moved.textContent = "You moved to a new web address, so passkeys from your old address won't work here. Sign in with your password and 6-digit authenticator app code (or a backup code) below, then add a new passkey under Settings → Two-step sign-in.";
      moved.classList.remove("hidden");
      $("login-form").classList.remove("hidden");
      $("login-pw-toggle").classList.add("hidden");
    }
    options = r.options;
    return navigator.credentials.get(requestOptions(options));
  }).then(function (cred) {
    return api("POST", "/admin/login/passkey/finish", assertionBody(options.challenge, cred));
  }).then(function (r) {
    $("pw").value = ""; $("code").value = ""; $("code-box").classList.add("hidden"); $("login-pk").classList.add("hidden"); $("login-pk-moved").classList.add("hidden"); loginPasskey = null; signedIn(r.csrf);
  }).catch(function (e) {
    m.textContent = passkeyUseErrorText(e);
    m.classList.remove("hidden");
  }).then(function () { btn.disabled = false; });
});
$("login-pw-toggle").addEventListener("click", function () {
  $("login-form").classList.remove("hidden");
  $("login-pw-toggle").classList.add("hidden");
  try { $("pw").focus(); } catch (e) {}
});
// Sign in: the password was right, now the passkey instead of a code.
$("login-pk-btn").addEventListener("click", function () {
  var o = loginPasskey; if (!o) return;
  var m = $("login-err"); m.classList.add("hidden");
  var btn = $("login-pk-btn"); btn.disabled = true;
  navigator.credentials.get(requestOptions(o)).then(function (cred) {
    return api("POST", "/admin/login/passkey", assertionBody(o.challenge, cred));
  }).then(function (r) {
    $("pw").value = ""; $("code").value = ""; $("code-box").classList.add("hidden"); $("login-pk").classList.add("hidden"); $("login-pk-moved").classList.add("hidden"); loginPasskey = null; signedIn(r.csrf);
  }).catch(function (e) {
    m.textContent = passkeyUseErrorText(e) + (/expired/i.test(e && e.message || "") ? " Press Sign in again to start over." : "");
    m.classList.remove("hidden");
  }).then(function () { btn.disabled = false; });
});
// Approve one action: a "Use a passkey instead" button under every code box (or, when
// passkey-first mode is on, a prominent "Approve with passkey" button with password & code
// tucked behind a quiet fallback toggle — except encrypted backup download and password change,
// which always keep their password box visible).
function pkSpecialInputs() { return document.querySelectorAll('input[id$="-code"]:not(#tf-code), input[id^="resume-code-"]'); }
function isPkSpecialInput(node) {
  if (!node || node.nodeType !== 1 || node.tagName !== "INPUT" || !node.id || node.id === "tf-code") return false;
  var id = node.id;
  return id.slice(-5) === "-code" || id.indexOf("resume-code-") === 0;
}
function pairedPasswordForCode(inp) {
  if (!inp || !inp.id || inp.id === "bk-code" || inp.id === "pw-code") return null;
  if (inp.id.slice(-5) !== "-code") return null;
  return $(inp.id.slice(0, -5) + "-pw");
}
function labelForInput(inp) {
  if (!inp || !inp.id) return null;
  var cached = inp._pkLbl;
  if (cached && (cached.isConnected || (cached.isConnected === undefined && cached.parentNode))) return cached;
  var lbl = document.querySelector('label[for="' + inp.id + '"]');
  if (lbl) inp._pkLbl = lbl;
  return lbl;
}
function setFieldHidden(inp, hide) {
  if (!inp) return;
  inp.classList.toggle("pkf-hide", !!hide);
  var lbl = labelForInput(inp);
  if (lbl) lbl.classList.toggle("pkf-hide", !!hide);
}
function syncPkFieldMode(inp) {
  var pw = pairedPasswordForCode(inp);
  var w = inp.nextElementSibling;
  if (!w || !w.classList.contains("pkuse")) {
    setFieldHidden(pw, false);
    setFieldHidden(inp, false);
    return;
  }
  var mainBtn = w.querySelector(".pkbtn");
  var sw = w.querySelector(".pkswitch");
  var hint = w.querySelector(".pkhint");
  var firstMode = !!(passkeyFirstOn && pw);
  var manual = inp.dataset.pkManual === "1";
  if (firstMode && !manual) {
    setFieldHidden(pw, true);
    setFieldHidden(inp, true);
    if (mainBtn) {
      if (mainBtn.textContent !== "Approve with passkey") mainBtn.textContent = "Approve with passkey";
      if (mainBtn.className !== "primary pkbtn") mainBtn.className = "primary pkbtn";
    }
    if (sw) {
      if (sw.textContent !== "Use password & app code instead") sw.textContent = "Use password & app code instead";
      sw.classList.remove("hidden");
    }
    if (hint) hint.classList.add("hidden");
  } else {
    setFieldHidden(pw, false);
    setFieldHidden(inp, false);
    if (mainBtn) {
      if (mainBtn.textContent !== "Use a passkey instead") mainBtn.textContent = "Use a passkey instead";
      if (mainBtn.className !== "small pkbtn") mainBtn.className = "small pkbtn";
    }
    if (sw) {
      if (sw.textContent !== "Use an app code instead") sw.textContent = "Use an app code instead";
      sw.classList.toggle("hidden", !inp.dataset.pk);
    }
    if (hint) hint.classList.remove("hidden");
  }
}
// Back to a normal code box: drops a passkey approval, so an app code (or a backup code) can be typed.
function pkShowCodeBox(inp, clearValue, showManual) {
  if (clearValue) inp.value = "";
  delete inp.dataset.pk; inp.type = inp.dataset.pkType || "text";
  if (showManual) inp.dataset.pkManual = "1";
  var w = inp.nextElementSibling;
  if (w && w.classList.contains("pkuse")) {
    var n = w.querySelector(".pknote");
    if (n) { n.textContent = ""; n.classList.add("hidden"); }
  }
  syncPkFieldMode(inp);
  try { inp.dispatchEvent(new Event("input", { bubbles: true })); } catch (e) {}
}
function resetPkInputs() {
  var all = document.querySelectorAll("input[data-pk]");
  for (var i = 0; i < all.length; i++) { delete all[i].dataset.pkManual; pkShowCodeBox(all[i], true, false); }
  var notes = document.querySelectorAll(".pkuse .pknote");
  for (var j = 0; j < notes.length; j++) { notes[j].textContent = ""; notes[j].classList.add("hidden"); }
}
function decoratePasskeyInput(inp) {
  if (!inp) return;
  if (!(inp.nextElementSibling && inp.nextElementSibling.classList.contains("pkuse"))) {
    var wrap = el("div", "", "pkuse"), note = el("p", "", "muted pknote hidden");
    var back = button("Use an app code instead", (function (box) { return function () {
      var pw = pairedPasswordForCode(box);
      pkShowCodeBox(box, true, true);
      try { (pw && passkeyFirstOn ? pw : box).focus(); } catch (e) {}
    }; })(inp), "small pkswitch hidden");
    wrap.appendChild(button("Use a passkey instead", pkApprove(inp, note, back), "small pkbtn"));
    wrap.appendChild(back);
    wrap.appendChild(note);
    wrap.appendChild(el("p", "Passkey not working? Type the 6-digit code from your authenticator app (or a backup code) in the box above instead.", "muted pkhint"));
    inp.insertAdjacentElement("afterend", wrap);
    inp.addEventListener("input", function (e) { if (e.isTrusted && e.target.dataset.pk) pkShowCodeBox(e.target, false, false); });
  }
  syncPkFieldMode(inp);
}
function decoratePasskeyInputs() {
  var inputs = pkSpecialInputs();
  if (!passkeysOn || !passkeysCanSignIn()) {
    var gone = document.querySelectorAll(".pkuse");
    for (var g = 0; g < gone.length; g++) gone[g].remove();
    for (var r = 0; r < inputs.length; r++) {
      setFieldHidden(pairedPasswordForCode(inputs[r]), false);
      setFieldHidden(inputs[r], false);
    }
    return;
  }
  for (var i = 0; i < inputs.length; i++) decoratePasskeyInput(inputs[i]);
}
function pkApprove(inp, note, back) {
  return function (btn) {
    note.classList.remove("hidden"); note.textContent = "Waiting for your passkey…";
    btn.disabled = true;
    var options;
    api("POST", "/admin/passkeys/stepup/begin", {}).then(function (r) {
      options = r.options;
      return navigator.credentials.get(requestOptions(options));
    }).then(function (cred) {
      return api("POST", "/admin/passkeys/stepup/finish", assertionBody(options.challenge, cred));
    }).then(function (r) {
      inp.dataset.pkType = inp.type === "password" ? "text" : inp.type;
      var prefix = r.prefix || "pk:";
      inp.value = prefix + r.ticket; inp.type = "password"; inp.dataset.pk = "1";
      note.textContent = prefix === "pkf:" && pairedPasswordForCode(inp)
        ? "Passkey approved. Press the action button below to continue (valid for two minutes)."
        : "Passkey approved. It works for one action, for two minutes.";
      back.classList.remove("hidden");
      try { inp.dispatchEvent(new Event("input", { bubbles: true })); } catch (e) {}
    }).catch(function (e) { note.textContent = passkeyUseErrorText(e) + (e && e.name === "NotAllowedError" ? "" : " You can also use your password and app code instead."); })
      .then(function () { btn.disabled = false; });
  };
}
try {
  new MutationObserver(function (mutations) {
    if (!passkeysOn || !passkeysCanSignIn()) return;
    var found = null;
    for (var m = 0; m < mutations.length; m++) {
      var added = mutations[m].addedNodes;
      for (var a = 0; a < added.length; a++) {
        var node = added[a];
        if (!node || node.nodeType !== 1) continue;
        if (node.classList && node.classList.contains("pkuse")) continue;
        if (isPkSpecialInput(node)) {
          if (!found) found = [];
          if (found.indexOf(node) === -1) found.push(node);
        } else if (node.firstElementChild) {
          var inps = node.getElementsByTagName("input");
          for (var k = 0; k < inps.length; k++) {
            if (isPkSpecialInput(inps[k])) {
              if (!found) found = [];
              if (found.indexOf(inps[k]) === -1) found.push(inps[k]);
            }
          }
        }
      }
    }
    if (!found) return;
    for (var i = 0; i < found.length; i++) decoratePasskeyInput(found[i]);
  }).observe(document.body, { childList: true, subtree: true });
} catch (e) {}
function b64uToBuf(s) {
  s = String(s).replace(/-/g, "+").replace(/_/g, "/");
  while (s.length % 4) s += "=";
  var bin = atob(s), a = new Uint8Array(bin.length);
  for (var i = 0; i < bin.length; i++) a[i] = bin.charCodeAt(i);
  return a.buffer;
}
function bufToB64u(buf) {
  var a = new Uint8Array(buf), s = "";
  for (var i = 0; i < a.length; i++) s += String.fromCharCode(a[i]);
  return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}
function passkeysSupported() { return !!(window.PublicKeyCredential && navigator.credentials && navigator.credentials.create); }
function creationOptions(o) {
  return { publicKey: {
    challenge: b64uToBuf(o.challenge), rp: o.rp,
    user: { id: b64uToBuf(o.user.id), name: o.user.name, displayName: o.user.displayName },
    pubKeyCredParams: o.pubKeyCredParams, timeout: o.timeout, attestation: o.attestation,
    authenticatorSelection: o.authenticatorSelection,
    excludeCredentials: (o.excludeCredentials || []).map(function (c) { return { type: c.type, id: b64uToBuf(c.id) }; })
  } };
}
function passkeyErrorText(e) {
  var n = e && e.name;
  if (n === "NotAllowedError") return "The passkey was cancelled or timed out. Nothing was added.";
  if (n === "InvalidStateError") return "This passkey is already added.";
  if (n === "NotSupportedError") return "Your browser or device cannot make this kind of passkey.";
  return (e && e.message) || "That did not work.";
}
function loadPasskeys() {
  var box = $("pk-box"); if (!box) return Promise.resolve();
  return api("POST", "/admin/passkeys/status", {}).then(function (d) { renderPasskeys(d || {}); })
    .catch(function () { clear(box); box.appendChild(el("p", "Passkeys could not be loaded. Reload the page to try again.", "muted")); });
}
function pkFormButtons(go, label, again) {
  var b = el("div", "", "btns");
  b.appendChild(button(label, go, "primary"));
  b.appendChild(button("Cancel", again));
  return b;
}
function renderPasskeys(d) {
  var box = $("pk-box"); if (!box) return; clear(box);
  var keys = d.passkeys || [];
  passkeysOn = keys.length > 0;
  passkeyFirstOn = !!d.passkey_first;
  passkeyFirstLogin = passkeyFirstOn;
  decoratePasskeyInputs();
  box.appendChild(el("strong", "Passkeys (beta)"));
  if (d.unavailable) { box.appendChild(el("p", "Passkeys cannot be used on this server's address. " + d.unavailable, "muted")); return; }
  if (!passkeysSupported()) { box.appendChild(el("p", "This browser cannot make passkeys. Use Google Chrome or Brave.", "muted")); return; }
  box.appendChild(el("p", keys.length ? "These passkeys can be used with your password to sign in. Add a second one on another device or in another place, in case one is lost." : "None yet. A passkey can live in your password manager (for example Bitwarden), on your phone, or on a security key.", "muted"));
  var list = el("div", "", "pklist");
  keys.forEach(function (k) {
    var r = el("div", "", "row pkrow");
    var what = k.synced ? "kept in a password manager or your account (works on your other devices)" : "only on the device that made it";
    r.appendChild(el("span", k.name + " · " + what + " · " + (k.last_used_at ? "last used " + when(new Date(k.last_used_at * 1000).toISOString()) : "not used yet")));
    r.appendChild(button("Remove", function () { showPasskeyRemove(k); }, "small"));
    list.appendChild(r);
  });
  box.appendChild(list);
  var btns = el("div", "", "btns"); box.appendChild(btns);
  if (keys.length < (d.max || 10)) btns.appendChild(button("Add a passkey", showPasskeyAdd, "primary"));
  if (keys.length) btns.appendChild(button("Turn off passkeys", showPasskeysOff));
  if (keys.length) {
    var pf = el("div", "", "pkf-box"); pf.id = "pk-first-box";
    var head = el("div", "", "pkf-head");
    head.appendChild(el("strong", "Passkey-only sign-in & approvals"));
    if (passkeyFirstOn) head.appendChild(pill("paid", "On"));
    pf.appendChild(head);
    pf.appendChild(el("p", passkeyFirstOn
      ? "On — you can sign in and approve protected actions with just your passkey (fingerprint, face, or device PIN). Your password and app code still work anytime as a fallback, and downloading an encrypted backup still asks for your password to lock the file."
      : "Sign in and approve protected actions with just your passkey (fingerprint, face, or device PIN) instead of typing your password every time. Your password and app code still work as a fallback, and downloading an encrypted backup still asks for your password to lock the file.", "muted"));
    var pfb = el("div", "", "btns");
    pfb.appendChild(button(passkeyFirstOn ? "Turn off passkey-only" : "Turn on passkey-only", function () { showPasskeyModeForm(!passkeyFirstOn); }, passkeyFirstOn ? "" : "primary"));
    pf.appendChild(pfb);
    box.appendChild(pf);
  }
  var m = el("p", "", "msg hidden"); m.id = "pk-msg"; box.appendChild(m);
}
function showPasskeyModeForm(turnOn) {
  var box = $("pk-box"); clear(box);
  box.appendChild(el("strong", turnOn ? "Turn on passkey-only sign-in & approvals" : "Turn off passkey-only sign-in & approvals"));
  box.appendChild(el("p", turnOn
    ? "Confirm it is you. Once turned on, signing in and approving protected actions only needs your passkey (with your device's fingerprint, face, or PIN). Your password and app code always stay available as a fallback."
    : "Confirm it is you. Signing in and protected actions will go back to asking for your password plus your passkey or 6-digit app code.", "muted"));
  box.appendChild(field("pk-pw", "Admin password", "password"));
  box.appendChild(field("pk-code", "Code from your authenticator app (or a backup code)", "tel", "6 digits"));
  box.appendChild(pkFormButtons(function (btn) {
    btn.disabled = true;
    api("POST", "/admin/passkeys/mode", { passkey_first: turnOn, admin_password: $("pk-pw").value, code: $("pk-code").value })
      .then(function () {
        return loadPasskeys().then(function () {
          if ($("pk-msg")) say("pk-msg", turnOn ? "Passkey-only sign-in & approvals turned on." : "Passkey-only sign-in & approvals turned off.", false);
        });
      })
      .catch(function (e) { say("pk-msg", e.message, true); btn.disabled = false; });
  }, turnOn ? "Turn on passkey-only" : "Turn off passkey-only", loadPasskeys));
  var m = el("p", "", "msg hidden"); m.id = "pk-msg"; box.appendChild(m);
}
function showPasskeyAdd() {
  var box = $("pk-box"); clear(box);
  box.appendChild(el("strong", "Add a passkey"));
  box.appendChild(el("p", "First confirm it is you. Then your browser asks where to keep the passkey (for example Bitwarden or your phone) and you approve it.", "muted"));
  box.appendChild(field("pk-pw", "Admin password", "password"));
  box.appendChild(field("pk-code", "Code from your authenticator app (or a backup code)", "tel", "6 digits"));
  box.appendChild(field("pk-name", "A name for this passkey, so you can tell them apart", "text", "For example: Bitwarden on my laptop"));
  box.appendChild(pkFormButtons(function (btn) {
    btn.disabled = true;
    var challenge = "";
    api("POST", "/admin/passkeys/begin", { admin_password: $("pk-pw").value, code: $("pk-code").value }).then(function (r) {
      challenge = r.options.challenge;
      return navigator.credentials.create(creationOptions(r.options));
    }).then(function (cred) {
      return api("POST", "/admin/passkeys/finish", {
        challenge: challenge, id: bufToB64u(cred.rawId), name: $("pk-name").value,
        client_data_json: bufToB64u(cred.response.clientDataJSON),
        attestation_object: bufToB64u(cred.response.attestationObject)
      });
    }).then(function () {
      return loadPasskeys().then(function () {
        if ($("pk-msg")) say("pk-msg", "Passkey added. Test it by signing out and back in once you can, and keep your backup codes.", false);
      });
    })
      .catch(function (e) { say("pk-msg", passkeyErrorText(e), true); btn.disabled = false; });
  }, "Add passkey", loadPasskeys));
  var m = el("p", "", "msg hidden"); m.id = "pk-msg"; box.appendChild(m);
}
function showPasskeyRemove(k) {
  var box = $("pk-box"); clear(box);
  box.appendChild(el("strong", "Remove " + k.name + "?"));
  box.appendChild(el("p", "This passkey will no longer work for signing in. Your other passkeys and your app code are not affected.", "muted"));
  box.appendChild(field("pk-pw", "Admin password", "password"));
  box.appendChild(field("pk-code", "Code from your authenticator app (or a backup code)", "tel", "6 digits"));
  box.appendChild(pkFormButtons(function (btn) {
    btn.disabled = true;
    api("POST", "/admin/passkeys/remove", { admin_password: $("pk-pw").value, code: $("pk-code").value, id: k.id })
      .then(function () { loadPasskeys(); })
      .catch(function (e) { say("pk-msg", e.message, true); btn.disabled = false; });
  }, "Remove passkey", loadPasskeys));
  var m = el("p", "", "msg hidden"); m.id = "pk-msg"; box.appendChild(m);
}
function showPasskeysOff() {
  var box = $("pk-box"); clear(box);
  box.appendChild(el("strong", "Turn off passkeys"));
  box.appendChild(el("p", "This removes all your passkeys. Signing in will go back to your password plus the 6-digit code from your authenticator app (or a backup code). Your app code stays on.", "muted"));
  box.appendChild(field("pk-pw", "Admin password", "password"));
  box.appendChild(field("pk-code", "Code from your authenticator app (or a backup code)", "tel", "6 digits"));
  box.appendChild(pkFormButtons(function (btn) {
    btn.disabled = true;
    api("POST", "/admin/passkeys/disable", { admin_password: $("pk-pw").value, code: $("pk-code").value })
      .then(function () { renderTwofaCard(); })
      .catch(function (e) { say("pk-msg", e.message, true); btn.disabled = false; });
  }, "Turn off passkeys", loadPasskeys));
  var m = el("p", "", "msg hidden"); m.id = "pk-msg"; box.appendChild(m);
}

function startTwofaForm() {
  twofaBusy = true;
  var box = $("twofa-card"); clear(box);
  box.appendChild(el("p", "First, confirm it's you.", "muted"));
  box.appendChild(field("tf-pw", "Admin password", "password"));
  var b = el("div", "", "btns");
  b.appendChild(button("Continue", function (btn) {
    btn.disabled = true;
    api("POST", "/admin/2fa/start", { admin_password: $("tf-pw").value }).then(function (r) { showTwofaSetup(r); })
      .catch(function (e) { say("tf-msg", e.message, true); btn.disabled = false; });
  }, "primary"));
  b.appendChild(button("Cancel", function () { twofaBusy = false; renderTwofaCard(); }));
  box.appendChild(b);
  var m = el("p", "", "msg hidden"); m.id = "tf-msg"; box.appendChild(m);
}

function showTwofaSetup(r) {
  var box = $("twofa-card"); clear(box);
  box.appendChild(el("p", "1. Install an authenticator app on your phone if you don't have one (for example Google Authenticator, Microsoft Authenticator, Authy or 1Password).", "muted"));
  box.appendChild(el("p", "2. In the app, add a new account. Scan this picture, or type the key under it.", "muted"));
  var qr = el("div", "", "qrbox");
  try {
    var img = document.createElement("img"); img.alt = "QR code to add this account to your authenticator app";
    img.src = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(window.ebpQrSvg(r.uri));
    qr.appendChild(img);
  } catch (e) {}
  box.appendChild(qr);
  var key = el("div", r.secret.replace(/(.{4})/g, "$1 ").trim(), "secret"); key.id = "tf-key"; box.appendChild(key);
  var row2 = el("div", "", "btns");
  var copy = el("button", "Copy key", "small"); copy.type = "button"; copy.setAttribute("data-copy", "tf-key"); row2.appendChild(copy);
  var open = el("a", "Open in my authenticator app"); open.href = r.uri; row2.appendChild(open);
  box.appendChild(row2);
  box.appendChild(el("p", "3. Type the 6-digit code the app now shows (it changes every 30 seconds).", "muted"));
  box.appendChild(field("tf-code", "6-digit code", "tel", "6 digits"));
  var b = el("div", "", "btns");
  b.appendChild(button("Turn on two-step sign-in", function (btn) {
    btn.disabled = true;
    api("POST", "/admin/2fa/confirm", { code: $("tf-code").value }).then(function (res) { applyTwofa(true, false); showRecovery(res.recovery_codes); renderPrompt(); })
      .catch(function (e) { say("tf-msg", e.message, true); btn.disabled = false; });
  }, "primary"));
  b.appendChild(button("Cancel", function () { twofaBusy = false; renderTwofaCard(); }));
  box.appendChild(b);
  var m = el("p", "", "msg hidden"); m.id = "tf-msg"; box.appendChild(m);
}

function showRecovery(codes) {
  var box = $("twofa-card"); clear(box);
  box.appendChild(el("strong", "Two-step sign-in is on."));
  box.appendChild(el("p", "Save these 10 backup codes somewhere safe, like your password manager. If you lose your phone, each one lets you sign in once. They are shown only now.", "muted"));
  var c = el("div", codes.join("\n"), "secret codes"); c.id = "tf-codes"; box.appendChild(c);
  var b = el("div", "", "btns");
  var copy = el("button", "Copy codes", "small"); copy.type = "button"; copy.setAttribute("data-copy", "tf-codes"); b.appendChild(copy);
  b.appendChild(button("I saved them", function () { twofaBusy = false; renderTwofaCard(); }, "primary"));
  box.appendChild(b);
}

function loadAudit() {
  var g = ++GEN.audit;
  api("GET", "/api/v1/audit-log?" + pageQuery("audit")).then(function (list) {
    if (g !== GEN.audit) return;
    if (pageGone("audit", list.length, loadAudit)) return;
    var a = $("audit"); clear(a);
    list.slice(0, PAGE_SIZE.audit).forEach(function (x) {
      var r = row(String(x.action).replace(/[._]/g, " "), when(x.created_at));
      // For an update, also say exactly which version (and image digest) was checked or approved,
      // so the owner can compare it afterwards with what the page showed. Only these two kinds of
      // line show their detail: it holds nothing but a version and a digest the server checked.
      if ((x.action === "admin.update_checked" || x.action === "admin.update_approved") && x.detail) {
        var w = document.createElement("div");
        w.appendChild(r);
        var d = el("div", String(x.detail), "muted");
        d.style.overflowWrap = "anywhere";
        w.appendChild(d);
        a.appendChild(w);
      } else a.appendChild(r);
    });
    if (!list.length) a.appendChild(el("span", "Nothing yet.", "muted"));
    pagerFor(a, "audit", list.length, loadAudit);
  }).catch(function (e) { if (g === GEN.audit) $("audit").textContent = e.message; });
}

// ---- Emergency withdrawal (Settings). Folded away; nothing starts on its own.
var exState = null, exTimer = null, exAddrShown = "", exAddrBusy = false, exInflight = false, exLastAt = 0;

// A quick look at the address while typing. It cannot check the ending of an address
// (the server does that when you press Start, before anything is spent), but it
// catches the common mistakes at once: an Ark address, a test address on real money
// (or the other way round), a silent payment address, or something that is not an address.
function exCheckDest(raw) {
  var v = (raw || "").trim(), l = v.toLowerCase();
  var live = EBP_MODE === "live", test = EBP_MODE === "test";
  var example = live ? " It starts with bc1, 1 or 3." : test ? " On this play-money server it starts with tb1." : "";
  if (!v) return { ok: false, empty: true, text: "Type the regular Bitcoin (on-chain) address where the money should go." + example };
  if (/^t?ark1/.test(l)) return { ok: false, text: "That is an Ark address. An emergency withdrawal leaves Ark, so it needs a regular Bitcoin (on-chain) address." + example };
  if (/^t?sp1/.test(l)) return { ok: false, text: "Silent payment addresses cannot be used here. Use a regular Bitcoin (on-chain) address." + example };
  if (live && (/^(tb1|bcrt1)/.test(l) || /^[mn2][1-9A-HJ-NP-Za-km-z]{25,34}$/.test(v))) return { ok: false, text: "That is a test-network address, but this server uses real Bitcoin." + example };
  if (test && (/^bc1/.test(l) || /^[13][1-9A-HJ-NP-Za-km-z]{25,34}$/.test(v))) return { ok: false, text: "That is a real-Bitcoin address, but this server uses play money." + example };
  var bech = /^(bc1|tb1|bcrt1)[a-z0-9]{8,87}$/.test(l);
  var legacy = /^[13mn2][1-9A-HJ-NP-Za-km-z]{25,34}$/.test(v);
  if (!bech && !legacy) return { ok: false, text: "That does not look like a Bitcoin address. Copy it again from your wallet, all of it." + example };
  return { ok: true, text: "Looks like a regular Bitcoin address. The server checks it fully when you press Start, before anything is spent." };
}
function exChecklist() {
  var s = exState, box = $("ex-checks"); if (!s) return;
  var d = exCheckDest($("ex-dest").value);
  var needed = s.deposit_needed_sats;
  var waiting = s.onchain_pending_sats > 0 && s.fee && (s.onchain_confirmed_sats || 0) + s.onchain_pending_sats >= s.fee.broadcast_sat;
  var items = [
    { ok: needed === 0 && s.fundable !== false, text: needed === 0 && s.fundable === false ? "Fee money is on the server, but the wallet does not count it as usable yet. This page tries again every minute."
      : needed === 0 ? "Fee money is on the server and confirmed."
      : needed == null ? "The fee money needed could not be worked out just now. This page tries again every minute."
      : waiting ? "Fee money was sent and is waiting for 1 confirmation. This can take a while; nothing else is needed."
      : "Fee money: send at least " + fmtSats(needed) + " more to the address in Step 1." },
    { ok: d.ok, text: d.text },
    { ok: $("ex-code").value.indexOf("pkf:") === 0 || !!$("ex-pw").value, text: $("ex-code").value.indexOf("pkf:") === 0 ? "Approved with passkey." : ($("ex-pw").value ? "Admin password typed." : "Type your admin password.") },
    { ok: !!$("ex-code").value.trim(), text: $("ex-code").value.indexOf("pkf:") === 0 ? "Passkey approval ready." : ($("ex-code").value.trim() ? "Code typed." : "Type the code from your authenticator app.") },
    { ok: $("ex-ok").checked, text: $("ex-ok").checked ? "You confirmed you understand." : "Tick the box above the button." }
  ];
  var left = items.filter(function (i) { return !i.ok; }).length;
  clear(box);
  var head = el("p", left ? "The button stays grey until these are done (" + left + " to go):" : "Everything is ready. Pressing the button starts the withdrawal.", left ? "muted" : "ok");
  box.appendChild(head);
  items.forEach(function (i) { box.appendChild(el("div", (i.ok ? "\u2713 " : "\u2717 ") + i.text, i.ok ? "ok" : "warn")); });
}
function exReady() {
  var s = exState;
  var d = exCheckDest($("ex-dest").value);
  var note = $("ex-dest-note");
  note.textContent = d.empty ? "A regular Bitcoin (on-chain) address, not an Ark address, from a wallet you hold outside this server. The money is sent straight there." : d.text;
  note.className = "msg " + (d.empty ? "muted" : d.ok ? "ok" : "bad");
  var pkFirstOk = $("ex-code").value.indexOf("pkf:") === 0;
  $("ex-start").disabled = !(s && s.allowed && s.two_step_on && s.deposit_needed_sats === 0 && s.fundable !== false && !s.in_progress_since && !(s.live || []).length &&
    $("ex-ok").checked && (pkFirstOk || ($("ex-pw").value && $("ex-code").value.trim())) && d.ok);
  exChecklist();
}
function exFetchAddr() {
  if (exAddrBusy) return; exAddrBusy = true;
  $("ex-get-addr").classList.add("hidden");
  api("POST", "/admin/exit/deposit-address", {}).then(function (r) {
    exAddrShown = r.address;
    $("ex-addr").textContent = r.address;
    var q = $("ex-qr"); clear(q);
    try {
      var img = document.createElement("img"); img.alt = "QR code for the deposit address";
      img.src = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(window.ebpQrSvg("bitcoin:" + r.address));
      q.appendChild(img);
    } catch (e) {}
  }).catch(function (e) {
    $("ex-addr").textContent = "Could not get the address: " + e.message;
    $("ex-get-addr").classList.remove("hidden");
  }).then(function () { exAddrBusy = false; });
}
var exPrepared = false;
var exFoldOpened = false;
// The start section stays folded until it is needed. It holds the address, password and code
// fields too, so it opens by itself while a withdrawal is running (Send needs them).
// While the emergency withdrawal is on, the row is always listed (title and one line, like the
// rest of Settings); inside it says why it cannot be started yet, if that is so.
function syncStartFold(opted, running) {
  var fold = $("ex-start-fold");
  fold.classList.toggle("hidden", !(opted || running));
  if (running && !exFoldOpened) { fold.open = true; exFoldOpened = true; }
}
// The status answer comes from the wallet and can take a few seconds. Until the first answer the
// section says so, instead of showing only the warning box.
function exLoaded() { var l = $("ex-loading"); if (l) l.classList.add("hidden"); }
function loadExit(force) {
  if (!force && (exInflight || (exLastAt && Date.now() - exLastAt < 10000))) return;
  exInflight = true;
  api("POST", "/admin/exit/status", {}).then(function (s) {
    exInflight = false;
    exLastAt = Date.now();
    exLoaded();
    exState = s;
    var f = $("ex-facts"); clear(f);
    // The emergency withdrawal is opt-in: off until the owner turns it on. One
    // that is already running always shows, whatever the switch says.
    var opted = !!s.opted_in;
    var liveError = !!s.live_error;
    var runningNow = !!s.in_progress_since || (s.live || []).length > 0;
    var showExit = opted || runningNow || liveError;
    reserveFloor = s.reserve_floor_sats || 5000;
    $("ex-off-box").classList.toggle("hidden", showExit);
    $("ex-on-box").classList.toggle("hidden", !opted);
    $("ex-off-fold").classList.toggle("hidden", !opted);
    $("ex-facts-box").classList.toggle("hidden", !showExit);
    $("exo-floor").textContent = reserveFloor.toLocaleString("en-US");
    $("exo-twostep").classList.toggle("hidden", !!s.two_step_on);
    $("exo-state").textContent = "Turned on. The server keeps at least " + plainSats(reserveFloor) + " of regular Bitcoin for the network fees and never sends that part out" + (s.onchain_confirmed_sats == null ? ". Could not check the fee money balance right now." : (s.onchain_confirmed_sats >= reserveFloor ? ". It has " + plainSats(s.onchain_confirmed_sats) + " now: enough." : ". It has " + plainSats(s.onchain_confirmed_sats) + " now: please add " + plainSats(s.reserve_short_sats == null ? reserveFloor - s.onchain_confirmed_sats : s.reserve_short_sats) + " more (see below).")) ;
    $("exo-state").className = "msg " + (s.onchain_confirmed_sats == null || s.onchain_confirmed_sats < reserveFloor ? "warn" : "ok");
    if (!showExit) {
      $("ex-refusal").className = "msg hidden";
      $("ex-deposit").classList.add("hidden");
      $("ex-start-box").classList.add("hidden");
      $("ex-running").classList.add("hidden");
      $("ex-auth").classList.add("hidden");
      $("ex-left-box").classList.toggle("hidden", !(s.onchain_confirmed_sats > 0));
      $("ex-left-note").textContent = "This takes back all of the fee money on the server (the regular Bitcoin set aside for fees), sending it to the address you typed.";
      $("ex-left").textContent = "Send leftover to my address";
      if (!$("ex-dest").value && s.destination) $("ex-dest").value = s.destination;
      if (!$("exl-dest").value && s.destination) $("exl-dest").value = s.destination;
      syncStartFold(false, false);
      exReady();
      return;
    }
    f.appendChild(row("Ark money on this server", s.ark_sats == null ? "unknown" : fmtSats(s.ark_sats)));
    f.appendChild(row("Network fees to take it out (estimate)", s.fee ? fmtSats(s.fee.total_sat) : "unknown"));
    f.appendChild(row("Fee money on the server (confirmed)", s.onchain_confirmed_sats == null ? "unknown" : fmtSats(s.onchain_confirmed_sats) + (s.onchain_pending_sats ? " (+" + fmtSats(s.onchain_pending_sats) + " waiting for a confirmation)" : "")));
    f.appendChild(row("Must start before", s.deadline ? when(s.deadline * 1000) : "unknown"));
    f.appendChild(row("Ark server answering right now", s.asp_connected === true ? "yes" : s.asp_connected === false ? "no" : "unknown"));
    var live = s.live || [];
    var running = !!s.in_progress_since || live.length > 0;
    var r = $("ex-refusal");
    if (!running && !s.two_step_on) { r.textContent = "Turn on two-step sign-in (under Safety below) first: an emergency withdrawal needs your password and a code from your authenticator app."; r.className = "msg bad"; }
    else if (!running && s.refusal) { r.textContent = s.refusal; r.className = s.unpriceable ? "msg warn" : "msg bad"; }
    else { r.className = "msg hidden"; }
    r.title = s.unpriceable ? "Coins that arrived over Lightning cannot be priced for an emergency withdrawal until a refresh turns them into standard coins. A refresh costs at most a few hundred sats and nothing leaves your server." : "";
    if (s.unpriceable && !running && !exPrepared && !s.preparing_since) {
      exPrepared = true;
      api("POST", "/admin/exit/prepare", {}).then(function () { setTimeout(function () { loadExit(true); }, 3000); }).catch(function () {});
    }
    var canGo = !running && s.allowed && s.two_step_on;
    // Fee money can be set aside ahead of time, even when a withdrawal is not
    // allowed right now (not enough on the server, fee unknown), but not on
    // servers where the withdrawal is switched off.
    var fund = !running && !s.switched_off && !canGo;
    $("ex-deposit").classList.toggle("hidden", !(canGo || fund));
    if (fund) {
      var tgt = s.reserve_target_sats || 5000;
      var cfKnown = s.onchain_confirmed_sats != null;
      var cf = cfKnown ? s.onchain_confirmed_sats : 0, pd = s.onchain_pending_sats || 0;
      var short = cfKnown ? Math.max(0, tgt - cf) : null;
      $("ex-fund-title").textContent = "Keep fee money on the server";
      var frows = $("ex-fee-rows"); clear(frows);
      frows.appendChild(row("On the server now (confirmed)", cfKnown ? fmtSats(cf) : "unknown"));
      if (pd > 0) frows.appendChild(row("Sent, waiting for 1 confirmation", fmtSats(pd)));
      frows.appendChild(row("Still to send", !cfKnown ? "unknown" : (short > 0 ? fmtSats(short) : "nothing")));
      var fv = $("ex-fee-verdict");
      if (!cfKnown) { fv.textContent = "Could not check the fee money on the server right now. This page checks again every minute."; fv.className = "msg warn"; }
      else if (short === 0) { fv.textContent = "\u2713 Set aside: the fee money is on the server and confirmed."; fv.className = "msg ok"; }
      else if (cf + pd >= tgt) { fv.textContent = "Sent, waiting for 1 confirmation. This page checks again every minute."; fv.className = "msg warn"; }
      else { fv.textContent = "Please send " + fmtSats(short) + " to the address below, so an emergency withdrawal can be paid for."; fv.className = "msg warn"; }
      var fn = $("ex-deposit-need");
      fn.textContent = "";
      $("ex-addr-box").classList.toggle("hidden", !(cfKnown && short > 0));
      if (cfKnown && short > 0 && !exAddrShown) exFetchAddr();
    } else if (canGo) {
      $("ex-fund-title").textContent = "Step 1: put the fee money on the server";
      $("ex-deposit-need").title = "";
    }
    if (canGo && s.fee) {
      var cfKnown2 = s.onchain_confirmed_sats != null;
      var neededKnown = cfKnown2 && s.deposit_needed_sats != null;
      var needed = neededKnown ? s.deposit_needed_sats : null, conf = cfKnown2 ? s.onchain_confirmed_sats : 0, pend = s.onchain_pending_sats || 0;
      var rows = $("ex-fee-rows"); clear(rows);
      rows.appendChild(row("Fee money the server needs", fmtSats(s.fee.broadcast_sat)));
      rows.appendChild(row("On the server now (confirmed)", cfKnown2 ? fmtSats(conf) : "unknown"));
      if (pend > 0) rows.appendChild(row("Sent, waiting for 1 confirmation", fmtSats(pend)));
      rows.appendChild(row("Still to send", !neededKnown ? "unknown" : (needed > 0 ? fmtSats(needed) : "nothing")));
      var v = $("ex-fee-verdict");
      if (!neededKnown) { v.textContent = "Could not check the fee money on the server right now. This page checks again every minute."; v.className = "msg warn"; }
      else if (needed === 0 && s.fundable === false) { v.textContent = "Not usable yet: the wallet does not count the fee money as usable. This page checks again every minute."; v.className = "msg warn"; }
      else if (needed === 0) { v.textContent = "\u2713 Enough: the fee money is on the server and confirmed."; v.className = "msg ok"; }
      else if (conf + pend >= s.fee.broadcast_sat) { v.textContent = "\u2717 Not confirmed yet: the money was sent and is waiting for 1 confirmation. This page checks again every minute."; v.className = "msg warn"; }
      else { v.textContent = "\u2717 Not enough yet: send at least " + fmtSats(needed) + " more to the address below."; v.className = "msg warn"; }
      $("ex-deposit-need").textContent = (neededKnown && needed > 0)
        ? "The fees are paid from the server's own Bitcoin balance, which is normally empty. Send from any wallet or exchange, then wait for 1 confirmation. (The final step's fee, about " + fmtSats(s.fee.claim_sat) + ", comes out of the money itself.)"
        : "";
      $("ex-addr-box").classList.toggle("hidden", !(neededKnown && needed > 0));
      if (neededKnown && needed > 0 && !exAddrShown) exFetchAddr();
    }
    $("ex-start-box").classList.toggle("hidden", !canGo);
    $("ex-auth").classList.toggle("hidden", !(canGo || running || liveError));
    $("ex-dest").placeholder = EBP_MODE === "live" ? "bc1\u2026" : EBP_MODE === "test" ? "tb1\u2026" : "";
    if (!$("ex-dest").value && s.destination) $("ex-dest").value = s.destination;
    if (!$("exl-dest").value && s.destination) $("exl-dest").value = s.destination;
    $("ex-running").classList.toggle("hidden", !(running || liveError));
    var list = $("ex-list"); clear(list);
    if (s.in_progress_since) list.appendChild(row("Started", when(s.in_progress_since * 1000)));
    if (liveError) list.appendChild(row("Live withdrawal status", "Could not read live withdrawal status from the wallet right now; try again in a moment."));
    live.forEach(function (e) { list.appendChild(row("Coin " + e.vtxo_id.slice(0, 10) + "…", e.words)); });
    if (liveError) $("ex-claim").classList.remove("hidden");
    else $("ex-claim").classList.toggle("hidden", !s.claimable);
    // The fee money can be taken back. While the withdrawal is turned on, only what
    // is above the floor goes (the server works out the fee); off, all of it.
    var canBack = s.onchain_confirmed_sats > (opted ? reserveFloor : 0);
    $("ex-left-box").classList.toggle("hidden", running || !(opted || canBack));
    $("ex-left").disabled = !canBack;
    $("ex-left-note").textContent = opted
      ? "This sends back the fee money above " + plainSats(reserveFloor) + " to the address you typed (the network fee comes out of it). At least " + plainSats(reserveFloor) + " stays here while the emergency withdrawal is turned on; turn it off to take all of it back."
      : "This takes back all of the fee money on the server (the regular Bitcoin set aside for fees), sending it to the address you typed.";
    if (opted && !canBack) $("ex-left-note").textContent = "The server keeps " + plainSats(reserveFloor) + " of fee money for an emergency withdrawal, and there is nothing above that to take back right now.";
    $("ex-left").textContent = opted ? "Send back what is above " + plainSats(reserveFloor) : "Send leftover to my address";
    var why = $("ex-start-why");
    if (!running && !canGo) {
      why.textContent = (r.className.indexOf("hidden") < 0 && r.textContent) ? r.textContent : "Not available right now: it needs the fee money set aside and Ark money on the server to take out.";
      why.className = "msg warn";
    } else { why.className = "msg warn hidden"; }
    var nx = $("ex-next"), cfm = s.onchain_confirmed_sats, pnd = s.onchain_pending_sats || 0;
    if (running) { nx.textContent = "Next step: a withdrawal is running. Leave the server on and download a fresh backup (under Backups below). Open \u201CStart an emergency withdrawal\u201D below to follow it."; nx.className = "msg warn"; }
    else if (liveError) { nx.textContent = "Could not read live withdrawal status from the wallet right now. Try again in a moment before starting or claiming a withdrawal."; nx.className = "msg warn"; }
    else if (!s.two_step_on) { nx.textContent = "Next step: turn on two-step sign-in (under Safety below). An emergency withdrawal needs your password and a code."; nx.className = "msg warn"; }
    else if (cfm == null) { nx.textContent = "Could not check the fee money on the server right now. This page checks again every minute."; nx.className = "msg warn"; }
    else if (cfm < reserveFloor && cfm + pnd >= reserveFloor) { nx.textContent = "Next step: wait. Your fee money was sent and is waiting for 1 confirmation. Nothing else to do."; nx.className = "msg warn"; }
    else if (cfm < reserveFloor) { nx.textContent = "Next step: send at least " + plainSats(reserveFloor - cfm) + " of fee money to the address below."; nx.className = "msg warn"; }
    else { nx.textContent = "You are set. Nothing more to do now. If you ever need it, open \u201CStart an emergency withdrawal\u201D at the bottom."; nx.className = "msg ok"; }
    syncStartFold(opted, running);
    exReady();
  }).catch(function (e) { exInflight = false; exLoaded(); say("exo-msg", e.message, true); });
}
$("ex-box").addEventListener("toggle", function () {
  if (exTimer) { clearInterval(exTimer); exTimer = null; }
  if ($("ex-box").open) {
    loadExit(false);
    exTimer = setInterval(function () { if (!document.hidden && $("ex-box").open) loadExit(true); }, 60000);
  }
});
["ex-ok", "ex-pw", "ex-code", "ex-dest"].forEach(function (id) { $(id).addEventListener("input", exReady); $(id).addEventListener("change", exReady); });
$("ex-get-addr").addEventListener("click", exFetchAddr);
function exAction(path, extra, button, pre) {
  pre = pre || "ex";
  var body = { admin_password: $(pre + "-pw").value, code: $(pre + "-code").value.trim(), destination: $(pre + "-dest").value.trim() };
  for (var k in extra) body[k] = extra[k];
  button.disabled = true;
  return api("POST", path, body).then(function (r) {
    $(pre + "-pw").value = ""; $(pre + "-code").value = "";
    say(pre === "ex" ? "ex-msg" : "exl-msg", r.message || "Done.");
    loadExit(true);
  }).catch(function (e) { say(pre === "ex" ? "ex-msg" : "exl-msg", e.message, true); }).then(function () { button.disabled = false; exReady(); });
}
$("ex-start").addEventListener("click", function () { exAction("/admin/exit/start", { understood: $("ex-ok").checked }, $("ex-start")); });
$("ex-stop").addEventListener("click", function () {
  askConfirm({ title: "Stop the emergency withdrawal?", body: "Exits that can still be stopped are stopped. Any that are too far along carry on, and network fees already paid are not returned.", cancel: "Keep going", ok: "Stop" })
    .then(function (yes) { if (yes) exAction("/admin/exit/cancel", {}, $("ex-stop")); });
});
$("ex-claim").addEventListener("click", function () { exAction("/admin/exit/claim", {}, $("ex-claim")); });
$("ex-left").addEventListener("click", function () { exAction("/admin/exit/leftover", {}, $("ex-left"), "exl"); });
// Turning the emergency withdrawal on or off (it is off until the owner turns it on).
function exOptIn(on, pwId, codeId, btn) {
  btn.disabled = true;
  api("POST", "/admin/exit/optin", { on: on, admin_password: $(pwId).value, code: $(codeId).value.trim() }).then(function (r) {
    $(pwId).value = ""; $(codeId).value = "";
    say("exo-msg", r.message || "Done.");
    loadExit(true); loadPayout();
  }).catch(function (e) { say("exo-msg", e.message, true); }).then(function () { btn.disabled = false; });
}
$("exo-on").addEventListener("click", function () { exOptIn(true, "exo-pw", "exo-code", $("exo-on")); });
$("exo-off-go").addEventListener("click", function () {
  askConfirm({ title: "Turn off the emergency withdrawal?", body: "Everything will be sent on to your payout address as usual, and the fee money can be taken back. You can turn it on again any time.", cancel: "Keep it on", ok: "Turn off" })
    .then(function (yes) { if (yes) exOptIn(false, "exoff-pw", "exoff-code", $("exo-off-go")); });
});

// ---- Invoices (in testing; docs/dev/INVOICES.md). Off until turned on in the Get Paid tab.
// The owner makes an invoice, then copies or shares the text or a picture of it.
// Nothing here is sent anywhere by EBP; the picture is drawn in this browser.
var INV = { enabled: false, s: null, cur: null, qTimer: null, watch: null };
var INV_WARN_T = "Send this privately.";
var INV_WARN = "EBP cannot stop an email or chat message from being read or changed on the way. Someone who gets into your account or your customer's could swap in their own payment details. We recommend an encrypted email provider such as Proton Mail or an encrypted messenger such as Signal. For a large amount, confirm the amount and the last few characters of the address with your customer another way, for example by phone.";
var INV_STATUS = { pending: "Open", paid: "Paid", overpaid: "Paid (a little extra)", underpaid: "Part paid", expired: "Expired", cancelled: "Cancelled" };

var invDualMode = false;
var invRequestedFold = null;
function plOversoldCount() {
  if (!PL || !PL.links) return 0;
  return PL.links.filter(function (l) {
    return l && l.stock_limit !== null && l.stock_limit !== undefined && (l.sold_count || 0) > l.stock_limit;
  }).length;
}
function plHasOversoldLink() {
  return plOversoldCount() > 0;
}
function plNeedsAttentionWhenOff() {
  return !!(PL && ((PL.ordersOpenCount || 0) > 0
    || (PL.orders && PL.orders.some(function (o) { return o && !o.handled_at; }))
    || plHasOversoldLink()
    || !!PL.ordersErr
    || !!PL.loadErr));
}
function updateInvTab() {
  var plShow = PL.enabled || plNeedsAttentionWhenOff();
  var both = INV.enabled && plShow;
  var single = INV.enabled !== plShow;
  if ($("inv-page-title")) $("inv-page-title").textContent = "Get Paid";
  if ($("inv-page-sub")) {
    $("inv-page-sub").textContent = both
      ? "Shareable pay pages & one-page stores, or one-time invoices for a specific customer. Tap one to open it."
      : (INV.enabled
          ? "Make a one-time invoice for a customer and send it by email or chat."
          : (PL.enabled
              ? "Shareable pages for tips, donations, or a one-page store. Drop a link on any website or social bio."
              : (plShow
                  ? (PL.loadErr
                      ? "Could not load Pay Pages right now — try again below."
                      : "Pay Pages are currently off, but you still have store orders or oversold items to resolve below.")
                  : "Make a one-time invoice for a customer, or share a pay page for tips, donations, or a one-page store. Turn on either one below.")));
  }
  if ($("v-inv")) $("v-inv").classList.toggle("single-view", single);
  var plAttention = plNeedsAttentionWhenOff();
  if ($("pl-fold-sub")) {
    var attnParts = [];
    if (PL.ordersOpenCount > 0) attnParts.push(PL.ordersOpenCount + (PL.ordersOpenCount === 1 ? " order to fulfill" : " orders to fulfill"));
    var oversoldN = plOversoldCount();
    if (oversoldN > 0) attnParts.push(oversoldN + " oversold");
    $("pl-fold-sub").textContent = attnParts.length
      ? attnParts.join(" \u00b7 ") + " \u2014 tap to review."
      : "Shareable pages for tips, donations, or a one-page store.";
  }
  var fm = $("fold-manual-inv"), fl = $("fold-inv-links");
  if (fm) {
    fm.classList.toggle("hidden", !INV.enabled);
    if ((single && INV.enabled) || (INV.enabled && invRequestedFold === "fold-manual-inv")) fm.open = true;
    else if (!INV.enabled || (both && !invDualMode && invRequestedFold !== "fold-manual-inv")) fm.open = false;
  }
  if (fl) {
    fl.classList.toggle("hidden", !plShow);
    if ((single && plShow) || (plShow && invRequestedFold === "fold-inv-links") || (both && !invDualMode && !invRequestedFold && plAttention)) fl.open = true;
    else if (!plShow || (both && !invDualMode && invRequestedFold !== "fold-inv-links")) fl.open = false;
  }
  if (both) invRequestedFold = null;
  invDualMode = both;
  renderInvSettings();
  renderPayLinksSettings();
}
function loadInvSettings() {
  return api("GET", "/api/v1/admin/invoices/settings").then(function (s) {
    INV.s = s; INV.enabled = !!s.enabled;
    if (!INV.enabled) invStopWatch();
    var wantManualButOff = !INV.enabled && invRequestedFold === "fold-manual-inv"
      && $("v-inv") && !$("v-inv").classList.contains("hidden");
    updateInvTab();
    if (wantManualButOff) {
      invRequestedFold = null;
      show("orders");
    }
    // sats first, then each currency the server has a recent price for.
    var unit = $("inv-unit"), keepUnit = unit.value;
    clear(unit);
    var so = el("option", "sats"); so.value = "sats"; unit.appendChild(so);
    (s.currencies || []).forEach(function (c) { var o = el("option", c); o.value = c; unit.appendChild(o); });
    unit.value = Array.prototype.some.call(unit.options, function (o) { return o.value === keepUnit; }) ? keepUnit : "sats";
    if (!$("inv-num").value || $("inv-num").getAttribute("data-auto") === "1") { $("inv-num").value = s.next_number || ""; $("inv-num").setAttribute("data-auto", "1"); }
    var dl = $("inv-names"); clear(dl);
    (s.customer_names || []).forEach(function (n) { var o = el("option"); o.value = n; dl.appendChild(o); });
    return s;
  }).catch(function () { delete FRESH.invSettings; });
}
function renderInvSettings() {
  var box = $("inv-set");
  if (!box) return;
  clear(box);
  box.appendChild(el("h3", "Invoices"));
  box.appendChild(el("p", INV.enabled
    ? "Invoices are on. Invoices already sent still get paid if you turn this off."
    : "Make an invoice for a customer who is not using your shop (a job, a market stall, a friend), then send it yourself by email or chat.", "muted"));
  var b = el("div", "", "btns");
  b.appendChild(button(INV.enabled ? "Turn invoices off" : "Turn invoices on", function (btn) {
    var turningOn = !INV.enabled;
    btn.disabled = true;
    api("POST", "/api/v1/admin/invoices/enabled", { enabled: turningOn })
      .then(function () {
        if (turningOn) celebrate("surfer", "Invoices are live!", "Congrats — ready to ride the Bitcoin wave.");
        return loadInvSettings();
      })
      .catch(function (e) { say("inv-set-msg", e.message, true); })
      .then(function () { btn.disabled = false; });
  }, INV.enabled ? "" : "primary"));
  box.appendChild(b);
  var m = el("p", "", "msg hidden"); m.id = "inv-set-msg"; box.appendChild(m);
}

var PL = { enabled: false, base: "", accent: null, links: [], orders: [], loadErr: "", ordersErr: "", ordMsg: "", ordersOpenCount: 0, ordersOpenPage: 0, ordersHandledPage: 0, ordersHandledOpen: false, createKind: "simple", creating: false, tpl: null, buttonFor: null, editingFor: null, waitlistFor: null, waitlistData: {}, waitlistPage: 0, buttonLabels: {}, msg: "", msgErr: false };
var MAX_PAY_LINK_PHOTOS = 5;
var MAX_PAY_LINK_QUESTIONS = 5;
function updateInvBadge(n) {
  var count = Number(n || 0);
  if (!isFinite(count) || count < 0) count = 0;
  var b = $("inv-badge");
  if (!b) return;
  b.textContent = String(count);
  b.classList.toggle("hidden", !count);
}
function plIsStoreLink(l) {
  return !!(l && (
    l.kind === "store"
    || l.require_contact
    || l.shipping_amount
    || l.shipping_note
    || (l.stock_limit !== null && l.stock_limit !== undefined)
    || l.allow_quantity
    || (Array.isArray(l.custom_questions) && l.custom_questions.length > 0)
    || (l.opens_at !== null && l.opens_at !== undefined)
    || l.allow_waitlist
  ));
}
function plImageVersions(l) {
  if (!l) return [];
  var raw = Array.isArray(l.image_versions) && l.image_versions.length
    ? l.image_versions
    : (l.image_version ? [l.image_version] : []);
  var out = [];
  for (var i = 0; i < raw.length && out.length < MAX_PAY_LINK_PHOTOS; i++) {
    var v = raw[i];
    if (typeof v === "string" && /^[0-9a-f]{1,32}$/.test(v)) out.push(v);
  }
  return out;
}
function plSafeSlotUrl(l, idx, ver) {
  if (!l || !l.id || !ver || !/^[0-9a-f]{1,32}$/.test(ver)) return null;
  var base = "/api/v1/admin/pay-links/" + encodeURIComponent(l.id) + "/image";
  return idx === 0 ? (base + "?v=" + ver) : (base + "?n=" + String(idx) + "&v=" + ver);
}
function plSafeThumbUrl(l) {
  var vers = plImageVersions(l);
  return vers.length ? plSafeSlotUrl(l, 0, vers[0]) : null;
}
function plRenderAnswersBlock(answers, cls, showItemTitle) {
  if (!Array.isArray(answers) || !answers.length) return null;
  var box = el("div", "", cls || "pl-ord-answers");
  var multiSlug = !!showItemTitle;
  if (!multiSlug) {
    var firstSlug = null;
    for (var k = 0; k < answers.length; k++) {
      var s = answers[k] && answers[k].item_slug;
      if (s) {
        if (firstSlug === null) firstSlug = s;
        else if (firstSlug !== s) { multiSlug = true; break; }
      }
    }
  }
  var count = 0;
  answers.forEach(function (a) {
    if (!a || !a.label || !a.value) return;
    var row = el("div");
    var prefix = (multiSlug && a.item_title) ? (String(a.item_title) + " \u2014 ") : "";
    row.appendChild(el("strong", prefix + String(a.label) + ": "));
    row.appendChild(document.createTextNode(String(a.value)));
    box.appendChild(row);
    count++;
  });
  return count ? box : null;
}
function plBuildOptionalToggle(opts) {
  var group = el("div", "", "pl-opt-group");
  var lab = el("label", "", "ack");
  var chk = document.createElement("input");
  chk.type = "checkbox";
  chk.checked = !!opts.checked;
  if (opts.id) chk.id = opts.id;
  if (opts.dataAttr) chk.setAttribute(opts.dataAttr, opts.dataVal || "1");
  lab.appendChild(chk);
  lab.appendChild(el("span", opts.label));
  group.appendChild(lab);
  if (opts.subtitle) {
    group.appendChild(el("div", opts.subtitle, "pl-opt-sub"));
  }
  var body = null;
  if (opts.withBody) {
    body = el("div", "", "pl-opt-body" + (chk.checked ? "" : " hidden"));
    if (opts.bodyId) body.id = opts.bodyId;
    if (opts.bodyAttr) body.setAttribute(opts.bodyAttr, opts.dataVal || "1");
    group.appendChild(body);
  }
  return { group: group, chk: chk, body: body };
}
function plBuildQuestionsEditor(initialQuestions, scopeKey, onChange) {
  var wrap = el("div", "", "pl-q-editor");
  wrap.setAttribute("data-pl-q-editor", scopeKey || "create");
  var rowsHost = el("div", "", "pl-q-editor");
  wrap.appendChild(rowsHost);
  var rows = [];

  var addBtn = button("+ Add question", function () {
    if (rows.length >= MAX_PAY_LINK_QUESTIONS) return;
    addRow({ id: "", label: "", kind: "text", required: false, options: [] });
    if (onChange) onChange();
  }, "small");
  addBtn.setAttribute("data-pl-q-add", scopeKey || "create");
  var foot = el("div", "", "btns");
  foot.appendChild(addBtn);
  var hint = el("span", "Up to 5 optional or required checkout prompts (e.g. T-shirt size, engraving text).", "muted");
  foot.appendChild(hint);
  wrap.appendChild(foot);

  function syncAddBtn() {
    addBtn.disabled = rows.length >= MAX_PAY_LINK_QUESTIONS;
    addBtn.textContent = rows.length >= MAX_PAY_LINK_QUESTIONS
      ? "Max 5 questions reached"
      : "+ Add question";
    rows.forEach(function (r, idx) {
      var n = String(idx + 1);
      r.el.setAttribute("data-pl-q-row", String(idx));
      r.lblIn.setAttribute("aria-label", "Question " + n + " label");
      r.kindSel.setAttribute("aria-label", "Question " + n + " answer type");
      r.optsIn.setAttribute("aria-label", "Question " + n + " dropdown choices");
      if (r.remBtn) r.remBtn.setAttribute("aria-label", "Remove question " + n);
    });
  }

  function addRow(q) {
    var rowEl = el("div", "", "pl-q-row");
    rowEl.setAttribute("data-pl-q-row", String(rows.length));
    var top = el("div", "", "pl-q-row-top");
    var lblIn = document.createElement("input");
    lblIn.type = "text";
    lblIn.maxLength = 60;
    lblIn.autocomplete = "off";
    lblIn.placeholder = "Question label (e.g. T-shirt size)";
    lblIn.value = (q && q.label) ? String(q.label) : "";
    lblIn.setAttribute("data-pl-q-label", "1");

    var kindSel = document.createElement("select");
    kindSel.setAttribute("data-pl-q-kind", "1");
    var oText = el("option", "Short text"); oText.value = "text";
    var oSel = el("option", "Dropdown choices"); oSel.value = "select";
    kindSel.appendChild(oText);
    kindSel.appendChild(oSel);
    kindSel.value = (q && q.kind === "select") ? "select" : "text";
    top.appendChild(lblIn);
    top.appendChild(kindSel);
    rowEl.appendChild(top);

    var optsIn = document.createElement("input");
    optsIn.type = "text";
    optsIn.autocomplete = "off";
    optsIn.placeholder = "Choices, comma-separated (up to 12, max 40 chars each \u2014 e.g. S, M, L, XL)";
    optsIn.value = (q && Array.isArray(q.options)) ? q.options.join(", ") : "";
    optsIn.setAttribute("data-pl-q-options", "1");
    optsIn.classList.toggle("hidden", kindSel.value !== "select");
    rowEl.appendChild(optsIn);

    var rowFoot = el("div", "", "pl-q-row-foot");
    var reqLab = el("label", "", "ack");
    var reqIn = document.createElement("input");
    reqIn.type = "checkbox";
    reqIn.checked = !!(q && q.required);
    reqIn.setAttribute("data-pl-q-req", "1");
    reqLab.appendChild(reqIn);
    reqLab.appendChild(el("span", "Required"));
    rowFoot.appendChild(reqLab);

    var model = {
      id: (q && q.id) ? String(q.id) : "",
      el: rowEl,
      lblIn: lblIn,
      kindSel: kindSel,
      optsIn: optsIn,
      reqIn: reqIn,
      remBtn: null
    };
    var remBtn = button("Remove", function () {
      var idx = rows.indexOf(model);
      if (idx >= 0) rows.splice(idx, 1);
      rowEl.remove();
      syncAddBtn();
      if (onChange) onChange();
    }, "small");
    remBtn.setAttribute("data-pl-q-remove", "1");
    model.remBtn = remBtn;
    rowFoot.appendChild(remBtn);
    rowEl.appendChild(rowFoot);

    kindSel.addEventListener("change", function () {
      optsIn.classList.toggle("hidden", kindSel.value !== "select");
      if (onChange) onChange();
    });
    lblIn.addEventListener("input", function () { if (onChange) onChange(); });
    optsIn.addEventListener("input", function () { if (onChange) onChange(); });
    reqIn.addEventListener("change", function () { if (onChange) onChange(); });

    rows.push(model);
    rowsHost.appendChild(rowEl);
    syncAddBtn();
  }

  wrap.appendChild(el("div", "Answers are stored with order records (never shown on public receipts) \u2014 keep to order details like size or pickup day, not sensitive personal info.", "muted"));

  if (Array.isArray(initialQuestions)) {
    initialQuestions.slice(0, MAX_PAY_LINK_QUESTIONS).forEach(addRow);
  }
  syncAddBtn();

  return {
    el: wrap,
    hasAny: function () { return rows.length > 0; },
    ensureOneRow: function () {
      if (!rows.length) addRow(null);
    },
    snapshot: function () {
      return rows.map(function (r) {
        return {
          id: r.id || "",
          label: r.lblIn.value,
          kind: r.kindSel.value === "select" ? "select" : "text",
          options: r.optsIn.value.split(",").map(function (s) { return s.trim(); }).filter(Boolean),
          required: !!r.reqIn.checked
        };
      });
    },
    restore: function (list) {
      rows = [];
      clear(rowsHost);
      if (Array.isArray(list)) {
        list.slice(0, MAX_PAY_LINK_QUESTIONS).forEach(addRow);
      }
      syncAddBtn();
    },
    clearAll: function () {
      rows = [];
      clear(rowsHost);
      syncAddBtn();
    },
    read: function () {
      var out = [];
      for (var i = 0; i < rows.length; i++) {
        var r = rows[i];
        var label = r.lblIn.value.trim();
        if (!label) {
          return { ok: false, error: "Enter a label for each checkout question (or remove empty ones)." };
        }
        var kind = r.kindSel.value === "select" ? "select" : "text";
        var options = [];
        if (kind === "select") {
          var seen = {};
          r.optsIn.value.split(",").forEach(function (part) {
            var opt = part.trim();
            if (!opt) return;
            var key = opt.toLowerCase();
            if (!seen[key]) { seen[key] = true; options.push(opt); }
          });
          if (options.length < 2) {
            return { ok: false, error: "Enter at least 2 comma-separated choices for \u201c" + label + "\u201d." };
          }
          if (options.length > 12) {
            return { ok: false, error: "Each dropdown question can have at most 12 choices." };
          }
        }
        var item = {
          label: label,
          kind: kind,
          required: !!r.reqIn.checked,
          options: options
        };
        if (r.id) item.id = r.id;
        out.push(item);
      }
      return { ok: true, questions: out };
    }
  };
}
function plHasBadInput(inp) {
  return !!(inp && inp.validity && inp.validity.badInput);
}
function plParseStrictInt(inp, allowBlank, defaultVal, min, max) {
  if (plHasBadInput(inp)) return NaN;
  var raw = String((inp && inp.value) || "").trim();
  if (raw === "") return allowBlank ? defaultVal : NaN;
  var re = min < 0 ? /^-?\d+$/ : /^\d+$/;
  if (!re.test(raw)) return NaN;
  var n = Number(raw);
  if (!Number.isSafeInteger(n) || n < min || n > max) return NaN;
  return n;
}
function plEpochToLocalInput(sec) {
  if (typeof sec !== "number" || !isFinite(sec) || sec <= 0) return "";
  var d = new Date(sec * 1000);
  if (isNaN(d.getTime())) return "";
  var pad = function (n) { return (n < 10 ? "0" : "") + n; };
  return d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate()) + "T" + pad(d.getHours()) + ":" + pad(d.getMinutes());
}
function plLocalInputToEpoch(val) {
  var s = String(val || "").trim();
  if (!s) return null;
  var m = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2}))?$/.exec(s);
  if (m) {
    var d = new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]), Number(m[4]), Number(m[5]), Number(m[6] || 0));
    var ms = d.getTime();
    if (!isFinite(ms) || ms <= 0) return NaN;
    return Math.floor(ms / 1000);
  }
  var parsed = Date.parse(s);
  if (!isFinite(parsed) || parsed <= 0) return NaN;
  return Math.floor(parsed / 1000);
}
function plParseCloseInput(inp, initialVal, initialEpoch) {
  if (plHasBadInput(inp)) return NaN;
  var val = String((inp && inp.value) || "");
  if (initialVal !== undefined && val === initialVal) {
    return initialEpoch !== undefined ? initialEpoch : null;
  }
  return plLocalInputToEpoch(val);
}
function plFormatCloseDate(sec) {
  if (typeof sec !== "number" || !isFinite(sec) || sec <= 0) return "";
  var d = new Date(sec * 1000);
  if (isNaN(d.getTime())) return "";
  try {
    return d.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
  } catch (e) {
    return d.toLocaleString();
  }
}
function plUploadImage(linkId, file, preShrunkBody, querySuffix) {
  var prep = preShrunkBody ? Promise.resolve(preShrunkBody) : shrinkPayLinkPhoto(file);
  var url = "/api/v1/admin/pay-links/" + encodeURIComponent(linkId) + "/image" + (querySuffix || "");
  return prep
    .then(function (body) {
      return fetch(url, {
        method: "POST",
        credentials: "same-origin",
        headers: { "content-type": "application/octet-stream", "x-ebp-csrf": csrf },
        body: body
      });
    })
    .then(function (r) {
      return r.text().then(function (t) {
        var j = null; try { j = JSON.parse(t); } catch (e) {}
        if (r.status === 401) {
          signedOut();
          var e401 = new Error("Please sign in again.");
          e401.status = 401;
          throw e401;
        }
        if (r.status === 413) {
          var e413 = new Error("That picture is too big. Use one under 250 KB.");
          e413.status = 413;
          throw e413;
        }
        if (!r.ok) {
          var eBad = new Error((j && j.error && j.error.message) || "The photo was not saved. Try again.");
          eBad.status = r.status;
          throw eBad;
        }
        return j;
      });
    })
    .catch(function (err) {
      if (err && err.status) throw err;
      if (err instanceof TypeError) {
        throw new Error("Could not reach the server to save the photo. Try again.");
      }
      throw err;
    });
}
function plDeleteImage(linkId, slot) {
  var suffix = (slot !== undefined && slot !== null) ? ("?slot=" + encodeURIComponent(String(slot))) : "";
  return api("DELETE", "/api/v1/admin/pay-links/" + encodeURIComponent(linkId) + "/image" + suffix);
}
function plReorderImages(linkId, order) {
  return api("POST", "/api/v1/admin/pay-links/" + encodeURIComponent(linkId) + "/images/reorder", { order: order });
}
var PL_TEMPLATES = [
  { id: "coffee", kind: "simple", name: "Tip / Coffee", desc: "Quick buttons + custom amount & note", title: "Buy me a coffee", slug: "coffee", custom: true, note: true },
  { id: "donate", kind: "simple", name: "Donation", desc: "Quick buttons + custom amount & note", title: "Support my work", slug: "donate", custom: true, note: true },
  { id: "fixed", kind: "store", name: "Fixed price", desc: "One set price for a product, service, or ticket", title: "", slug: "", custom: false, note: true }
];
function plTemplateAmounts(tplId, currency) {
  var c = String(currency || "USD").toUpperCase();
  if (c === "SATS") {
    if (tplId === "coffee") return { presets: "5000, 10000, 25000", fixed: "" };
    if (tplId === "donate") return { presets: "10000, 25000, 100000", fixed: "" };
    if (tplId === "fixed") return { presets: "", fixed: "25000" };
  } else if (c === "JPY") {
    if (tplId === "coffee") return { presets: "500, 1000, 2000", fixed: "" };
    if (tplId === "donate") return { presets: "1000, 3000, 10000", fixed: "" };
    if (tplId === "fixed") return { presets: "", fixed: "3000" };
  } else {
    if (tplId === "coffee") return { presets: "3, 5, 10", fixed: "" };
    if (tplId === "donate") return { presets: "5, 15, 50", fixed: "" };
    if (tplId === "fixed") return { presets: "", fixed: "25" };
  }
  return { presets: "", fixed: "" };
}
function plPresetsPlaceholder(currency) {
  var c = String(currency || "USD").toUpperCase();
  if (c === "SATS") return "5000, 10000, 25000";
  if (c === "JPY") return "500, 1000, 2000";
  return "3, 5, 10";
}
function plFixedPlaceholder(currency) {
  var c = String(currency || "USD").toUpperCase();
  if (c === "SATS") return "25000";
  if (c === "JPY") return "3000";
  return "25";
}
function plShippingPlaceholder(currency) {
  var c = String(currency || "USD").toUpperCase();
  if (c === "SATS") return "2000";
  if (c === "JPY") return "500";
  return "5.00";
}
function plFormatShipping(currency, amt) {
  var c = String(currency || "").toUpperCase();
  var formatted = plFormatAmt(c, amt);
  if (!formatted) return "";
  return c === "SATS" ? (formatted + " sats") : (c + " " + formatted);
}
function plFormatAmt(currency, amt) {
  var c = String(currency || "").toUpperCase();
  var t = String(amt == null ? "" : amt).trim();
  if (!t) return t;
  if (c === "SATS") return /^\d+$/.test(t) ? Number(t).toLocaleString("en-US") : t;
  if (c === "JPY") return t;
  var m = /^(\d+)(?:\.(\d{1,2}))?$/.exec(t);
  if (!m) return t;
  var whole = m[1].replace(/^0+/, "") || "0";
  var frac = m[2] == null ? "00" : (m[2].length === 1 ? m[2] + "0" : m[2]);
  return whole + "." + frac;
}
function plCopyText(text, onOk, onErr) {
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(text).then(
      function () { if (onOk) onOk(); },
      function () {
        if (copyFallback(text)) { if (onOk) onOk(); }
        else if (onErr) onErr();
      }
    );
  } else if (copyFallback(text)) {
    if (onOk) onOk();
  } else if (onErr) {
    onErr();
  }
}
function plCopyUrl(url, btn) {
  plCopyText(
    url,
    function () {
      say("pl-msg", "Link copied.");
      if (btn) {
        var orig = btn.getAttribute("data-orig-label") || btn.textContent;
        btn.setAttribute("data-orig-label", orig);
        btn.textContent = "\u2713 Copied!";
        setTimeout(function () { btn.textContent = orig; }, 1800);
      }
    },
    function () { say("pl-msg", "Your browser could not copy. Copy this address manually: " + url, true); }
  );
}
function plShareUrl(title, text, url, btn) {
  if (typeof navigator.share !== "function") return plCopyUrl(url, btn);
  var data = { url: url };
  if (title) data.title = title;
  if (text) data.text = text;
  navigator.share(data).catch(function (e) {
    if (e && e.name === "AbortError") return;
    plCopyUrl(url, btn);
  });
}
function plSlugify(text) {
  return String(text || "").toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 48);
}
function plPriceSummary(l) {
  if (l.fixed_amount) return l.currency + " " + plFormatAmt(l.currency, l.fixed_amount);
  var parts = [];
  if (l.presets && l.presets.length) {
    parts.push(l.presets.map(function (p) { return plFormatAmt(l.currency, p); }).join(", "));
  }
  if (l.allow_custom) parts.push("custom amount");
  return l.currency + " · " + (parts.length ? parts.join(" + ") : "flexible");
}
function plOpenLink(url, label) {
  if (!/^https?:\/\//i.test(url)) return null;
  var a = el("a", label, "btn small");
  a.href = url; a.target = "_blank"; a.rel = "noopener noreferrer";
  return a;
}
function plEscapeHtml(s) {
  return String(s == null ? "" : s)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}
function plCleanButtonLabel(raw) {
  var s = String(raw == null ? "" : raw).replace(/[\u0000-\u001f\u007f]/g, "").replace(/\s+/g, " ").trim();
  if (!s) return "Pay with Bitcoin";
  return s.slice(0, 60);
}
function plButtonColors() {
  var bg = (PL.accent && /^#[0-9a-f]{6}$/i.test(PL.accent)) ? PL.accent.toLowerCase() : "#ff8a00";
  return { bg: bg, fg: wcagOnAccent(bg) };
}
function plButtonHtml(url, slug, label) {
  var c = plButtonColors();
  var text = plEscapeHtml(plCleanButtonLabel(label));
  var safeSlug = String(slug || "").replace(/[^a-z0-9-]/g, "");
  return "<a href=\"" + plEscapeHtml(url) + "\" target=\"_blank\" rel=\"noopener noreferrer\" data-ebp-pay=\"" + safeSlug +
    "\" style=\"display:inline-block;padding:12px 20px;background:" + c.bg + ";color:" + c.fg +
    ";font-family:system-ui,-apple-system,sans-serif;font-weight:600;font-size:16px;line-height:1.2;border-radius:10px;text-decoration:none\">" +
    text + "</a>";
}
function plButtonPanelEmbed(base, url, slug, label) {
  var c = plButtonColors();
  var text = plEscapeHtml(plCleanButtonLabel(label));
  var safeSlug = String(slug || "").replace(/[^a-z0-9-]/g, "");
  var btn = "<a href=\"" + plEscapeHtml(url) + "\" target=\"_blank\" rel=\"noopener noreferrer\" data-ebp-pay=\"" + safeSlug +
    "\" data-ebp-mode=\"panel\" data-ebp-color=\"" + c.bg +
    "\" style=\"display:inline-block;padding:12px 20px;background:" + c.bg + ";color:" + c.fg +
    ";font-family:system-ui,-apple-system,sans-serif;font-weight:600;font-size:16px;line-height:1.2;border-radius:10px;text-decoration:none\">" +
    text + "</a>";
  return btn + "\n<script src=\"" + plEscapeHtml(base + "/assets/embed.js") + "\" defer></script>";
}
function plButtonMarkdown(url, label) {
  var text = plCleanButtonLabel(label).replace(/[\\[\]]/g, "\\$&");
  return "[" + text + "](" + url + ")";
}
function plCopySnippet(text, okMsg, btn) {
  function flashBtn() {
    if (!btn) return;
    var orig = btn.getAttribute("data-orig-label") || btn.textContent;
    btn.setAttribute("data-orig-label", orig);
    btn.textContent = "\u2713 Copied!";
    setTimeout(function () { btn.textContent = orig; }, 1800);
  }
  plCopyText(
    text,
    function () { say("pl-msg", okMsg); flashBtn(); },
    function () { say("pl-msg", "Your browser could not copy. Select and copy the snippet above manually.", true); }
  );
}
function plIsLocalBase(base) {
  var s = String(base || "");
  if (/^https?:\/\/(localhost|0\.0\.0\.0|127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.|\[::1\]|\[f[cd][0-9a-f]{2}:|\[fe80:|[^/:?#]+\.(local|lan|home\.arpa|internal)(?=[:/?#]|$))/i.test(s)) return true;
  var m = /^https?:\/\/([^/:?#]+)/i.exec(s);
  return !!(m && m[1].indexOf(".") < 0 && m[1].indexOf("[") < 0);
}
function plIsPlainHttpNonLoopback(base) {
  var s = String(base || "");
  return /^http:\/\//i.test(s) && !/^http:\/\/(localhost|127\.|\[::1\])(?=[:/?#]|$)/i.test(s);
}
function renderPayLinksSettings() {
  var sbox = $("pay-links-card");
  if (!sbox) return;
  clear(sbox);
  sbox.appendChild(el("h3", "Pay Pages"));
  if (!PL.enabled && PL.loadErr) {
    sbox.appendChild(el("p", "Could not check whether Pay Pages are on right now. Use Try again below to retry.", "muted"));
    var em = el("p", "", "msg hidden"); em.id = "pl-set-msg"; sbox.appendChild(em);
    return;
  }
  sbox.appendChild(el("p", PL.enabled
    ? "Pay Pages are on. Turning this off makes /pay pages stop working right away."
    : "Create shareable pages for tips, donations, or fixed prices (like /pay/coffee) that you can paste into any website, button, or social bio — no shop plugin needed. Off until you turn it on.", "muted"));
  var tb = el("div", "", "btns");
  tb.appendChild(button(PL.enabled ? "Turn Pay Pages off" : "Turn Pay Pages on", function (btn) {
    var turningOn = !PL.enabled;
    var doToggle = function () {
      btn.disabled = true;
      api("POST", "/api/v1/admin/pay-links/enabled", { enabled: turningOn })
        .then(function () {
          if (turningOn) celebrate("cool", "Pay Pages are live!", "Congrats — share your link and get paid in Bitcoin.");
          return loadPayLinks(true);
        })
        .catch(function (e) { say("pl-set-msg", e.message, true); })
        .then(function () { btn.disabled = false; });
    };
    if (!turningOn) {
      askConfirm({
        title: "Turn Pay Pages off?",
        body: "Your /pay pages will stop accepting new payments right away. Past payments and any open Orders to fulfill stay accessible here.",
        cancel: "Keep on",
        ok: "Turn off"
      }).then(function (yes) { if (yes) doToggle(); });
    } else {
      doToggle();
    }
  }, PL.enabled ? "" : "primary"));
  sbox.appendChild(tb);
  var sm = el("p", "", "msg hidden"); sm.id = "pl-set-msg"; sbox.appendChild(sm);
}
function loadPayLinks(force) {
  var g = ++GEN.payLinks;
  var ordersReq = api("GET", "/api/v1/admin/pay-links/orders")
    .then(function (ord) { return { ok: true, data: ord }; })
    .catch(function (err) { return { ok: false, err: (err && err.message) || "Could not load store orders right now." }; });
  return Promise.all([api("GET", "/api/v1/admin/pay-links"), ordersReq]).then(function (pair) {
    if (g !== GEN.payLinks) return;
    var r = pair[0], ordWrap = pair[1];
    PL.loadErr = "";
    PL.enabled = !!r.enabled;
    PL.base = (r.public_base || location.origin).replace(/\/$/, "");
    PL.accent = (r.accent && /^#[0-9a-f]{6}$/i.test(r.accent)) ? r.accent.toLowerCase() : null;
    PL.links = r.links || [];
    if (ordWrap && ordWrap.ok && ordWrap.data && Array.isArray(ordWrap.data.orders)) {
      PL.ordersErr = "";
      PL.orders = ordWrap.data.orders;
      PL.ordersOpenCount = typeof ordWrap.data.open_count === "number"
        ? ordWrap.data.open_count
        : PL.orders.filter(function (o) { return !o.handled_at; }).length;
      updateInvBadge(PL.ordersOpenCount);
    } else if (ordWrap && !ordWrap.ok) {
      PL.ordersErr = ordWrap.err;
      delete FRESH.payLinks;
    }
    if (PL.buttonFor && !PL.links.some(function (x) { return x.id === PL.buttonFor && x.active; })) {
      PL.buttonFor = null;
    }
    if (PL.editingFor && !PL.links.some(function (x) { return x.id === PL.editingFor; })) {
      PL.editingFor = null;
    }
    if (PL.waitlistFor && !PL.links.some(function (x) { return x.id === PL.waitlistFor; })) {
      PL.waitlistFor = null;
    }
    var pendingOffMsg = (!PL.enabled && !plNeedsAttentionWhenOff() && PL.msg) ? { text: PL.msg, err: PL.msgErr } : null;
    if (pendingOffMsg) { PL.msg = ""; PL.msgErr = false; }
    updateInvTab();
    // Never wipe an open creation form, website-button editor, waitlist drawer, or edit/restock drawer
    // if a background refresh finishes while the owner is working. Explicit mutations
    // pass force=true so the list and message always redraw.
    if (PL.enabled && PL.creating && $("pl-create-card") && $("pl-list-wrap")) {
      if ($("pl-orders-wrap")) renderPayLinksOrders();
      if (force || (!PL.buttonFor && !PL.editingFor && !PL.waitlistFor)) {
        renderPayLinksList();
        if (PL.msg) {
          var cm = PL.msg, cme = PL.msgErr;
          PL.msg = ""; PL.msgErr = false;
          say("pl-msg", cm, cme);
        }
      }
    } else if (!force && (PL.enabled || plNeedsAttentionWhenOff()) && (PL.buttonFor || PL.editingFor || PL.waitlistFor) && $("pl-list-wrap")) {
      if ($("pl-orders-wrap")) renderPayLinksOrders();
      // Keep the open Website button, Waitlist, or Edit / Restock drawer intact while working.
    } else {
      if (!PL.enabled) { PL.creating = false; PL.tpl = null; PL.buttonFor = null; if (!plNeedsAttentionWhenOff()) { PL.editingFor = null; PL.waitlistFor = null; } }
      renderPayLinks();
    }
    if (pendingOffMsg && $("pl-set-msg")) say("pl-set-msg", pendingOffMsg.text, pendingOffMsg.err);
  }).catch(function (err) {
    if (g !== GEN.payLinks) return;
    delete FRESH.payLinks;
    PL.loadErr = (err && err.message) || "Could not load Pay Pages right now.";
    updateInvTab();
    var box = $("inv-links-body");
    if (box && !box.childNodes.length) {
      renderPayLinks();
    } else if ($("pl-msg")) {
      say("pl-msg", PL.loadErr, true);
    }
  });
}
function plFindOrder(invoiceId) {
  for (var i = 0; i < PL.orders.length; i++) {
    if (PL.orders[i] && PL.orders[i].invoice_id === invoiceId) return PL.orders[i];
  }
  return null;
}
function plBuildOrderCard(o, isHandled) {
  var card = el("div", "", "pl-ord-card");
  card.setAttribute("data-pl-order", o.invoice_id);
  var head = el("div", "", "pl-item-head");
  var qtySuffix = (o.quantity && o.quantity > 1) ? (" \u00d7 " + o.quantity) : "";
  head.appendChild(el("strong", (o.pay_link_title || "One-page store order") + qtySuffix));
  var stLabel = o.status === "overpaid"
    ? (isHandled ? "Processed \u00b7 Overpaid" : "Overpaid")
    : (isHandled ? "Processed" : "Paid");
  var stClass = (o.status === "overpaid" && !isHandled) ? "st st-warn" : (isHandled ? "st" : "st st-ok");
  head.appendChild(el("span", stLabel, stClass));
  card.appendChild(head);

  var paidSats = Number(o.paid_sats || o.amount_sats || 0);
  var expectedSats = Number(o.amount_sats || 0);
  var amtText = (o.status === "overpaid" && expectedSats > 0 && paidSats > expectedSats)
    ? (paidSats.toLocaleString("en-US") + " sats (expected " + expectedSats.toLocaleString("en-US") + ", +" + (paidSats - expectedSats).toLocaleString("en-US") + " sats extra)")
    : (paidSats.toLocaleString("en-US") + " sats");
  var amtParts = [amtText];
  if (o.fiat_amount && o.fiat_currency) {
    amtParts.push(o.fiat_currency + " " + plFormatAmt(o.fiat_currency, o.fiat_amount));
  }
  if (o.shipping_display) {
    amtParts.push("incl. " + o.shipping_display + " shipping");
  }
  if (o.paid_at) amtParts.push(when(o.paid_at));
  if (o.receipt_ref) amtParts.push(o.receipt_ref);
  card.appendChild(el("div", amtParts.join(" \u00b7 "), "muted"));
  if (o.status === "overpaid" && !isHandled) {
    card.appendChild(el("div", "Buyer sent extra \u2014 fulfill as usual, or reach out to refund the difference.", "muted"));
  }

  if (Array.isArray(o.items) && o.items.length > 1) {
    var ul = el("ul", "", "pl-ord-items");
    o.items.forEach(function (it) {
      var li = el("li", "");
      var label = (it.title || it.slug || "Item") + " \u00d7 " + String(it.quantity || 1);
      if (it.line_total_display) label += " \u00b7 " + it.line_total_display;
      li.textContent = label;
      ul.appendChild(li);
    });
    card.appendChild(ul);
  }

  if (isHandled && o.handled_at) {
    card.appendChild(el("div", "Processed " + when(o.handled_at), "muted"));
  }

  var contactText = formatBuyerContact(o.buyer_contact);
  if (contactText) {
    var cRow = el("div", "", "pl-ord-contact");
    cRow.setAttribute("data-pl-order-contact", o.invoice_id);
    cRow.appendChild(el("span", "Contact: " + contactText));
    function makeCopyAction(label, value) {
      return button(label, function (btn) {
        var orig = btn.getAttribute("data-orig-label") || btn.textContent;
        btn.setAttribute("data-orig-label", orig);
        plCopyText(
          value,
          function () {
            btn.textContent = "\u2713 Copied!";
            setTimeout(function () { btn.textContent = orig; }, 1800);
          },
          function () { say("pl-ord-msg", "Could not copy automatically. Copy the contact above manually.", true); }
        );
      }, "small");
    }
    var emailVal = (o.buyer_contact && o.buyer_contact.email) ? String(o.buyer_contact.email).trim() : "";
    var handleVal = (o.buyer_contact && o.buyer_contact.handle) ? String(o.buyer_contact.handle).trim() : "";
    if (emailVal) {
      cRow.appendChild(makeCopyAction("Copy email", emailVal));
      if (/^[^\s@<>"?&#%]+@[^\s@<>"?&#%]+\.[^\s@<>"?&#%]+$/.test(emailVal)) {
        var mailLink = el("a", "Email buyer", "btn small");
        mailLink.href = "mailto:" + encodeURIComponent(emailVal).replace(/%40/g, "@") + "?subject=" + encodeURIComponent("Your order: " + (o.pay_link_title || "Bitcoin payment"));
        cRow.appendChild(mailLink);
      }
    }
    if (handleVal) {
      var hLabel = /^npub1/i.test(handleVal) ? "Copy npub (White Noise)" : "Copy @handle";
      cRow.appendChild(makeCopyAction(hLabel, handleVal));
    }
    if (!emailVal && !handleVal) {
      cRow.appendChild(makeCopyAction("Copy contact", contactText));
    }
    card.appendChild(cRow);
  }
  if (Array.isArray(o.answers) && o.answers.length) {
    var ordAns = plRenderAnswersBlock(o.answers, "pl-ord-answers", Array.isArray(o.items) && o.items.length > 1);
    if (ordAns) card.appendChild(ordAns);
  }
  if (o.note) {
    card.appendChild(el("div", "Note: " + o.note, "pl-ord-note"));
  }

  var acts = el("div", "", "btns");
  if (!isHandled) {
    var doneBtn = button("Mark as processed", function (btn) {
      btn.disabled = true;
      api("POST", "/api/v1/admin/pay-links/orders/" + encodeURIComponent(o.invoice_id) + "/handle", { handled: true, clear_contact: false })
        .then(function (res) {
          var live = plFindOrder(o.invoice_id) || o;
          live.handled_at = new Date().toISOString();
          var localOpen = PL.orders.filter(function (x) { return !x.handled_at; }).length;
          PL.ordersOpenCount = (res && typeof res.open_count === "number")
            ? res.open_count
            : localOpen;
          updateInvBadge(PL.ordersOpenCount);
          delete FRESH.payLinks;
          delete FRESH.home;
          updateInvTab();
          var offDone = !PL.enabled && !plNeedsAttentionWhenOff();
          var doneMsg = contactText
            ? (offDone
                ? "Order marked as processed. Buyer contact auto-deletes after 90 days (or clear it on the Payments tab)."
                : "Order marked as processed. Buyer contact auto-deletes after 90 days (or clear it in Processed orders).")
            : "Order marked as processed.";
          if (offDone) {
            renderPayLinks();
            if ($("pl-set-msg")) say("pl-set-msg", doneMsg);
            return;
          }
          if (PL.ordersOpenCount > localOpen) {
            renderPayLinksOrders(doneMsg);
            PL.ordMsg = doneMsg;
            loadPayLinks(true);
          } else {
            renderPayLinksOrders(doneMsg);
          }
        })
        .catch(function (err) { btn.disabled = false; say("pl-ord-msg", err.message || "Could not update order.", true); });
    }, "small primary");
    doneBtn.setAttribute("data-pl-handle", o.invoice_id);
    acts.appendChild(doneBtn);
  } else {
    var undoBtn = button("Mark unprocessed", function (btn) {
      btn.disabled = true;
      api("POST", "/api/v1/admin/pay-links/orders/" + encodeURIComponent(o.invoice_id) + "/handle", { handled: false, clear_contact: false })
        .then(function (res) {
          var live = plFindOrder(o.invoice_id) || o;
          live.handled_at = null;
          PL.ordersOpenCount = (res && typeof res.open_count === "number")
            ? res.open_count
            : PL.orders.filter(function (x) { return !x.handled_at; }).length;
          updateInvBadge(PL.ordersOpenCount);
          delete FRESH.payLinks;
          delete FRESH.home;
          updateInvTab();
          renderPayLinksOrders("Order moved back to Orders to fulfill.");
        })
        .catch(function (err) { btn.disabled = false; say("pl-ord-msg", err.message || "Could not update order.", true); });
    }, "small");
    undoBtn.setAttribute("data-pl-reopen", o.invoice_id);
    acts.appendChild(undoBtn);
  }
  if (contactText) {
    var clrBtn = button("Clear contact", function (btn) {
      askConfirm({
        title: "Delete buyer contact?",
        body: isHandled
          ? "This permanently deletes the buyer\u2019s email or chat handle from this server. Payment history and amounts stay untouched."
          : "This order is not marked processed yet. Deleting the buyer\u2019s email or chat handle cannot be undone \u2014 make sure you have already saved or used it to fulfill their order.",
        cancel: "Keep contact",
        ok: "Delete contact"
      }).then(function (yes) {
        if (!yes) return;
        btn.disabled = true;
        api("DELETE", "/api/v1/admin/invoices/" + encodeURIComponent(o.invoice_id) + "/contact")
          .then(function () {
            var live = plFindOrder(o.invoice_id) || o;
            live.buyer_contact = null;
            delete FRESH.payLinks;
            delete FRESH.orders;
            delete FRESH.alerts;
            renderPayLinksOrders("Buyer contact deleted.");
          })
          .catch(function (err) { btn.disabled = false; say("pl-ord-msg", err.message || "Could not clear contact.", true); });
      });
    }, "small");
    clrBtn.setAttribute("data-pl-clear-contact", o.invoice_id);
    acts.appendChild(clrBtn);
  }
  card.appendChild(acts);
  return card;
}
function renderPayLinksOrders(flashMsg) {
  var wrap = $("pl-orders-wrap");
  if (!wrap) return;
  clear(wrap);
  if (PL.ordersErr) {
    wrap.appendChild(el("h3", "Orders to fulfill"));
    var errCard = el("div", "", "card");
    errCard.id = "pl-open-orders";
    retryCard(errCard, PL.ordersErr, function () { loadPayLinks(true); });
    wrap.appendChild(errCard);
    return;
  }
  var hasStore = PL.links.some(plIsStoreLink);
  if (!PL.orders.length && !hasStore && !(PL.ordersOpenCount > 0)) return;

  var openOrders = [];
  var handledOrders = [];
  PL.orders.forEach(function (o) {
    if (o.handled_at) handledOrders.push(o);
    else openOrders.push(o);
  });
  var totalOpen = Math.max(openOrders.length, PL.ordersOpenCount || 0);
  var msgText = flashMsg || PL.ordMsg || "";
  PL.ordMsg = "";

  wrap.appendChild(el("h3", totalOpen ? ("Orders to fulfill (" + totalOpen + ")") : "Orders to fulfill"));
  var ordMsg = el("p", msgText, "msg" + (msgText ? " ok" : " hidden"));
  ordMsg.id = "pl-ord-msg";
  if (msgText) ordMsg.setAttribute("role", "status");
  wrap.appendChild(ordMsg);

  var openCard = el("div", "", "card");
  openCard.id = "pl-open-orders";
  var pageSize = 5;
  function buildOrdersPager(page, totalPages, onPage) {
    var bar = el("div", "", "btns");
    bar.style.justifyContent = "space-between";
    bar.style.alignItems = "center";
    var prev = el("button", "\u2190 Newer", "small"); prev.type = "button"; prev.disabled = page === 0;
    prev.addEventListener("click", function () { if (page > 0) onPage(page - 1); });
    var label = el("span", "Page " + (page + 1) + " of " + totalPages, "muted");
    var next = el("button", "Older \u2192", "small"); next.type = "button"; next.disabled = page + 1 >= totalPages;
    next.addEventListener("click", function () { if (page + 1 < totalPages) onPage(page + 1); });
    bar.appendChild(prev); bar.appendChild(label); bar.appendChild(next);
    return bar;
  }
  if (!openOrders.length) {
    PL.ordersOpenPage = 0;
    openCard.appendChild(el("span", totalOpen > 0
      ? "More open orders exist \u2014 refresh to load them."
      : "All caught up \u2014 no orders waiting.", "muted"));
    if (totalOpen > 0) {
      var refBar = el("div", "", "btns");
      refBar.appendChild(button("Refresh orders", function (btn) {
        btn.disabled = true;
        loadPayLinks(true);
      }, "small"));
      openCard.appendChild(refBar);
    }
  } else {
    var openTotalPages = Math.ceil(openOrders.length / pageSize);
    if (PL.ordersOpenPage >= openTotalPages) PL.ordersOpenPage = openTotalPages - 1;
    if (PL.ordersOpenPage < 0) PL.ordersOpenPage = 0;
    function drawOpen() {
      clear(openCard);
      var slice = openOrders.slice(PL.ordersOpenPage * pageSize, (PL.ordersOpenPage + 1) * pageSize);
      slice.forEach(function (o) { openCard.appendChild(plBuildOrderCard(o, false)); });
      if (openTotalPages > 1) {
        openCard.appendChild(buildOrdersPager(PL.ordersOpenPage, openTotalPages, function (nextPage) {
          PL.ordersOpenPage = nextPage;
          drawOpen();
        }));
      }
      if (totalOpen > openOrders.length) {
        openCard.appendChild(el("p", "Showing " + openOrders.length + " of " + totalOpen + " open orders \u2014 more load automatically as you process them.", "muted"));
        var moreBar = el("div", "", "btns");
        moreBar.appendChild(button("Refresh orders", function (btn) {
          btn.disabled = true;
          loadPayLinks(true);
        }, "small"));
        openCard.appendChild(moreBar);
      }
    }
    drawOpen();
  }
  wrap.appendChild(openCard);

  if (handledOrders.length) {
    var fold = document.createElement("details");
    fold.className = "fold";
    fold.id = "fold-handled-pl-orders";
    if (PL.ordersHandledOpen) fold.open = true;
    fold.addEventListener("toggle", function () { PL.ordersHandledOpen = fold.open; });
    var sum = document.createElement("summary");
    var fx = el("span", "", "fx");
    fx.appendChild(el("span", "Processed orders (" + handledOrders.length + ")", "ft"));
    fx.appendChild(el("span", "Orders you have already fulfilled.", "fs"));
    sum.appendChild(fx);
    fold.appendChild(sum);
    var body = el("div", "", "card");
    fold.appendChild(body);
    var totalPages = Math.ceil(handledOrders.length / pageSize);
    if (PL.ordersHandledPage >= totalPages) PL.ordersHandledPage = totalPages - 1;
    if (PL.ordersHandledPage < 0) PL.ordersHandledPage = 0;
    function drawHandled() {
      clear(body);
      var slice = handledOrders.slice(PL.ordersHandledPage * pageSize, (PL.ordersHandledPage + 1) * pageSize);
      slice.forEach(function (o) { body.appendChild(plBuildOrderCard(o, true)); });
      if (totalPages > 1) {
        body.appendChild(buildOrdersPager(PL.ordersHandledPage, totalPages, function (nextPage) {
          PL.ordersHandledPage = nextPage;
          drawHandled();
        }));
      }
    }
    drawHandled();
    wrap.appendChild(fold);
  }
  if (PL.orders.length || totalOpen > 0) {
    var csvBar = el("div", "", "btns btns-gap");
    csvBar.id = "pl-ord-csv-bar";
    if (totalOpen > 0 && (handledOrders.length || PL.orders.length >= 200)) {
      var bOpen = el("button", "Download open orders (CSV)", "");
      bOpen.type = "button"; bOpen.id = "pl-ord-csv-open";
      bOpen.addEventListener("click", function () {
        downloadCsv("pl-ord-csv-open", "pl-ord-csv-msg", "/api/v1/admin/pay-links/orders.csv?scope=open", "ebp-store-orders-open-");
      });
      var bAll = el("button", "Download all orders (CSV)", "");
      bAll.type = "button"; bAll.id = "pl-ord-csv-all";
      bAll.addEventListener("click", function () {
        downloadCsv("pl-ord-csv-all", "pl-ord-csv-msg", "/api/v1/admin/pay-links/orders.csv?scope=all", "ebp-store-orders-");
      });
      csvBar.appendChild(bOpen);
      csvBar.appendChild(bAll);
    } else if (totalOpen > 0) {
      var bOnlyOpen = el("button", "Download orders (CSV)", "");
      bOnlyOpen.type = "button"; bOnlyOpen.id = "pl-ord-csv-open";
      bOnlyOpen.addEventListener("click", function () {
        downloadCsv("pl-ord-csv-open", "pl-ord-csv-msg", "/api/v1/admin/pay-links/orders.csv?scope=open", "ebp-store-orders-open-");
      });
      csvBar.appendChild(bOnlyOpen);
    } else {
      var bOnlyAll = el("button", "Download orders (CSV)", "");
      bOnlyAll.type = "button"; bOnlyAll.id = "pl-ord-csv-all";
      bOnlyAll.addEventListener("click", function () {
        downloadCsv("pl-ord-csv-all", "pl-ord-csv-msg", "/api/v1/admin/pay-links/orders.csv?scope=all", "ebp-store-orders-");
      });
      csvBar.appendChild(bOnlyAll);
    }
    wrap.appendChild(csvBar);
    wrap.appendChild(el("p", "Includes item, quantity, shipping, custom answers, buyer contact, and notes for fulfillment. Bookkeeping files on Payments stay contact-free.", "muted"));
    var csvMsg = el("p", "", "msg hidden");
    csvMsg.id = "pl-ord-csv-msg";
    wrap.appendChild(csvMsg);
  }
  if (PL.orders.length >= 200) {
    wrap.appendChild(el("p", "Showing the 200 most recent store orders here \u2014 download the CSV above for older orders (or view payment history on Payments).", "muted"));
  }
  if (msgText) {
    try {
      var rect = ordMsg.getBoundingClientRect();
      if (rect && rect.top < 0) ordMsg.scrollIntoView({ behavior: "smooth", block: "nearest" });
    } catch (e) {}
  }
}
function renderPayLinksList() {
  var wrap = $("pl-list-wrap");
  if (!wrap) return;
  clear(wrap);
  var nowSec = Math.floor(Date.now() / 1000);
  var listToShow = PL.enabled
    ? PL.links
    : PL.links.filter(function (l) {
        return l && l.stock_limit !== null && l.stock_limit !== undefined && (l.sold_count || 0) > l.stock_limit;
      });
  if (listToShow.length) {
    wrap.appendChild(el("h3", PL.enabled ? "Your pay pages" : "Oversold pay pages"));
    var listCard = el("div", "", "card");
    listToShow.forEach(function (l) {
      var url = PL.base + "/pay/" + l.slug;
      var item = el("div", "", "pl-item");
      item.setAttribute("data-pl-slug", l.slug);
      var head = el("div", "", "pl-item-head");
      var headLeft = el("div", "", "pl-head-left");
      var titleEl = el("strong", l.title);
      function setCardThumb(nextVer, nextVers) {
        if (Array.isArray(nextVers)) {
          l.image_versions = nextVers.slice(0, MAX_PAY_LINK_PHOTOS);
          l.image_version = l.image_versions.length ? l.image_versions[0] : null;
        } else {
          l.image_version = nextVer || null;
          l.image_versions = nextVer ? [nextVer] : [];
        }
        var oldThumb = headLeft.querySelector(".pl-thumb");
        if (oldThumb) oldThumb.remove();
        var nextUrl = plSafeThumbUrl(l);
        if (nextUrl) {
          var img = document.createElement("img");
          img.className = "pl-thumb";
          img.loading = "lazy";
          img.src = nextUrl;
          img.alt = "";
          img.addEventListener("error", function () { img.remove(); });
          headLeft.insertBefore(img, titleEl);
        }
      }
      var initVers = plImageVersions(l);
      headLeft.appendChild(titleEl);
      if (initVers.length) setCardThumb(initVers[0], initVers);
      head.appendChild(headLeft);

      var pills = el("div", "", "pl-head-pills");
      var isStore = plIsStoreLink(l);
      if (isStore) pills.appendChild(el("span", "One-page store", "st"));
      if (!l.active) pills.appendChild(el("span", "Paused", "st st-warn"));
      var isScheduled = l.opens_at !== null && l.opens_at !== undefined && l.opens_at > nowSec;
      if (isScheduled) pills.appendChild(el("span", "Scheduled", "st st-warn"));
      var soldCount = typeof l.sold_count === "number" ? l.sold_count : 0;
      if (l.stock_limit !== null && l.stock_limit !== undefined) {
        if (soldCount > l.stock_limit) {
          pills.appendChild(el("span", "Oversold (" + soldCount + " / " + l.stock_limit + ")", "st st-bad"));
        } else if (soldCount >= l.stock_limit) {
          pills.appendChild(el("span", "Sold out (" + soldCount + " / " + l.stock_limit + ")", "st st-warn"));
        } else {
          pills.appendChild(el("span", soldCount + " / " + l.stock_limit + " sold", "st"));
        }
      } else if (soldCount > 0) {
        pills.appendChild(el("span", soldCount + (isStore ? " sold" : " paid"), "st"));
      }
      if (l.closes_at !== null && l.closes_at !== undefined && l.closes_at <= nowSec) {
        pills.appendChild(el("span", "Closed", "st st-warn"));
      }
      if (initVers.length > 1) {
        pills.appendChild(el("span", initVers.length + " photos", "st"));
      }
      if (l.show_in_directory === false) {
        pills.appendChild(el("span", "Unlisted", "st"));
      }
      if (pills.childNodes.length) head.appendChild(pills);
      item.appendChild(head);

      var sub = "/pay/" + l.slug + " · " + plPriceSummary(l);
      if (l.fixed_amount && l.shipping_amount) sub += " + " + plFormatShipping(l.currency, l.shipping_amount) + " shipping";
      if (l.allow_quantity && l.fixed_amount) sub += " · Qty up to " + (l.max_quantity || 10);
      if (l.require_contact) sub += " · Contact required";
      var qCount = Array.isArray(l.custom_questions) ? l.custom_questions.length : 0;
      if (qCount > 0) sub += " · " + qCount + (qCount === 1 ? " checkout question" : " checkout questions");
      item.appendChild(el("div", sub, "muted"));
      if (l.fixed_amount && l.shipping_note) item.appendChild(el("div", "Shipping note: " + l.shipping_note, "muted"));
      if (l.opens_at !== null && l.opens_at !== undefined) {
        var oLabel = plFormatCloseDate(l.opens_at);
        if (oLabel) item.appendChild(el("div", (l.opens_at > nowSec ? "Drops " : "Opened ") + oLabel, "muted"));
      }
      if (l.closes_at !== null && l.closes_at !== undefined) {
        var cLabel = plFormatCloseDate(l.closes_at);
        if (cLabel) item.appendChild(el("div", (l.closes_at <= nowSec ? "Closed " : "Closes ") + cLabel, "muted"));
      }
      if (l.return_url) item.appendChild(el("div", "Returns to " + l.return_url, "muted"));

      var acts = el("div", "", "btns");
      if (PL.enabled && l.active && typeof navigator.share === "function") {
        acts.appendChild(button("Share", function (btn) {
          plShareUrl(l.title, l.title + " — " + plPriceSummary(l), url, btn);
        }, "small primary"));
      }
      if (PL.enabled) {
        acts.appendChild(button("Copy link", function (btn) { plCopyUrl(url, btn); }, "small"));
      }
      if (PL.enabled && l.active) {
        var openBtn = plOpenLink(url, "Open");
        if (openBtn) acts.appendChild(openBtn);
        var btnOpen = PL.buttonFor === l.id;
        acts.appendChild(button(btnOpen ? "Hide button code" : "Website button", function () {
          PL.buttonFor = (PL.buttonFor === l.id) ? null : l.id;
          if (PL.buttonFor) { PL.editingFor = null; PL.waitlistFor = null; }
          renderPayLinksList();
        }, "small"));
      }
      var wlCount = typeof l.waitlist_count === "number" ? l.waitlist_count : 0;
      if (l.allow_waitlist || wlCount > 0) {
        var wlOpen = PL.waitlistFor === l.id;
        var wlBtn = button(wlOpen ? "Hide waitlist" : ("Waitlist (" + wlCount + ")"), function () {
          PL.waitlistFor = wlOpen ? null : l.id;
          PL.waitlistPage = 0;
          if (PL.waitlistFor) {
            PL.editingFor = null;
            PL.buttonFor = null;
            PL.waitlistData[l.id] = { loading: true, entries: [], err: "" };
            renderPayLinksList();
            var wlEpoch = SESSION_EPOCH;
            api("GET", "/api/v1/admin/pay-links/" + encodeURIComponent(l.id) + "/waitlist")
              .then(function (res) {
                if (wlEpoch !== SESSION_EPOCH || !csrf) return;
                var list = (res && Array.isArray(res.entries)) ? res.entries : [];
                l.waitlist_count = list.length;
                PL.waitlistData[l.id] = { loading: false, entries: list, err: "" };
                if (PL.waitlistFor === l.id) renderPayLinksList();
              })
              .catch(function (err) {
                if (wlEpoch !== SESSION_EPOCH || !csrf) return;
                PL.waitlistData[l.id] = { loading: false, entries: [], err: (err && err.message) || "Could not load waitlist right now." };
                if (PL.waitlistFor === l.id) renderPayLinksList();
              });
          } else {
            renderPayLinksList();
          }
        }, "small");
        wlBtn.setAttribute("data-pl-waitlist-btn", l.slug);
        acts.appendChild(wlBtn);
      }
      var editOpen = PL.editingFor === l.id;
      acts.appendChild(button(editOpen ? "Close editor" : "Edit / Restock", function () {
        PL.editingFor = (PL.editingFor === l.id) ? null : l.id;
        if (PL.editingFor) { PL.buttonFor = null; PL.waitlistFor = null; }
        renderPayLinksList();
      }, "small"));
      acts.appendChild(button(l.active ? "Pause" : "Resume", function (btn) {
        btn.disabled = true;
        api("POST", "/api/v1/admin/pay-links/" + encodeURIComponent(l.id) + "/toggle", { active: !l.active })
          .then(function () { if (l.active && PL.buttonFor === l.id) PL.buttonFor = null; PL.msg = l.active ? "Pay page paused." : "Pay page resumed."; PL.msgErr = false; return loadPayLinks(true); })
          .catch(function (e) { say("pl-msg", e.message, true); })
          .then(function () { btn.disabled = false; });
      }, "small"));
      acts.appendChild(button("Delete", function (btn) {
        askConfirm({
          title: "Delete \"" + l.title + "\"?",
          body: isStore
            ? ("The page /pay/" + l.slug + " will stop working right away. Past payments and any open orders stay in your history and Orders to fulfill.")
            : ("The page /pay/" + l.slug + " will stop working right away. Past payments made through it stay in your history."),
          cancel: "Keep it",
          ok: "Delete pay page"
        }).then(function (yes) {
          if (!yes) return;
          btn.disabled = true;
          api("DELETE", "/api/v1/admin/pay-links/" + encodeURIComponent(l.id))
            .then(function () {
              if (PL.buttonFor === l.id) PL.buttonFor = null;
              if (PL.editingFor === l.id) PL.editingFor = null;
              if (PL.waitlistFor === l.id) PL.waitlistFor = null;
              delete PL.waitlistData[l.id];
              PL.msg = "Pay page deleted."; PL.msgErr = false;
              return loadPayLinks(true);
            })
            .catch(function (e) { say("pl-msg", e.message, true); })
            .then(function () { btn.disabled = false; });
        });
      }, "small"));
      item.appendChild(acts);

      if (PL.waitlistFor === l.id) {
        var wlBox = el("div", "", "pl-wl-box");
        wlBox.setAttribute("data-pl-waitlist-box", l.slug);
        var wlState = PL.waitlistData[l.id] || { loading: false, entries: [], err: "" };
        wlBox.appendChild(el("strong", "Waitlist for \"" + l.title + "\" (" + (wlState.loading ? "\u2026" : wlState.entries.length) + ")"));
        wlBox.appendChild(el("div", "Encrypted at rest on your server and automatically deleted after 90 days. Reach out manually when this item drops or restocks.", "muted"));
        var wlMsg = el("p", "", "msg hidden");
        wlMsg.id = "pl-wl-msg-" + l.id;
        wlBox.appendChild(wlMsg);
        if (wlState.loading) {
          wlBox.appendChild(el("div", "Loading waitlist\u2026", "muted"));
        } else if (wlState.err) {
          wlBox.appendChild(el("div", wlState.err, "bad"));
          var wlRetry = el("div", "", "btns");
          wlRetry.appendChild(button("Try again", function () {
            PL.waitlistData[l.id] = { loading: true, entries: [], err: "" };
            renderPayLinksList();
            var retryEpoch = SESSION_EPOCH;
            api("GET", "/api/v1/admin/pay-links/" + encodeURIComponent(l.id) + "/waitlist")
              .then(function (res) {
                if (retryEpoch !== SESSION_EPOCH || !csrf) return;
                var list = (res && Array.isArray(res.entries)) ? res.entries : [];
                l.waitlist_count = list.length;
                PL.waitlistData[l.id] = { loading: false, entries: list, err: "" };
                if (PL.waitlistFor === l.id) renderPayLinksList();
              })
              .catch(function (err) {
                if (retryEpoch !== SESSION_EPOCH || !csrf) return;
                PL.waitlistData[l.id] = { loading: false, entries: [], err: (err && err.message) || "Could not load waitlist right now." };
                if (PL.waitlistFor === l.id) renderPayLinksList();
              });
          }, "small"));
          wlBox.appendChild(wlRetry);
        } else if (!wlState.entries.length) {
          wlBox.appendChild(el("div", "No one is on this waitlist yet.", "muted"));
          var wlEmptyActs = el("div", "", "btns");
          wlEmptyActs.appendChild(button("Close", function () {
            PL.waitlistFor = null;
            renderPayLinksList();
          }, "small"));
          wlBox.appendChild(wlEmptyActs);
        } else {
          var wlPageSize = 10;
          var wlTotalPages = Math.ceil(wlState.entries.length / wlPageSize);
          if (PL.waitlistPage >= wlTotalPages) PL.waitlistPage = wlTotalPages - 1;
          if (PL.waitlistPage < 0) PL.waitlistPage = 0;
          var wlSlice = wlState.entries.slice(PL.waitlistPage * wlPageSize, (PL.waitlistPage + 1) * wlPageSize);
          wlSlice.forEach(function (entry) {
            var row = el("div", "", "pl-wl-row");
            var info = el("div", "", "pl-wl-contact");
            var contactLabel = formatBuyerContact(entry);
            info.appendChild(el("span", contactLabel || "Contact"));
            if (entry.created_at) info.appendChild(el("span", "Joined " + when(entry.created_at), "muted"));
            row.appendChild(info);
            var rowActs = el("div", "", "pl-wl-acts");
            function mkWlCopy(lbl, val) {
              return button(lbl, function (btn) {
                var orig = btn.getAttribute("data-orig-label") || btn.textContent;
                btn.setAttribute("data-orig-label", orig);
                plCopyText(
                  val,
                  function () {
                    btn.textContent = "\u2713 Copied!";
                    setTimeout(function () { btn.textContent = orig; }, 1800);
                  },
                  function () { say(wlMsg.id, "Could not copy automatically. Copy the contact above manually.", true); }
                );
              }, "small");
            }
            if (entry.email) {
              rowActs.appendChild(mkWlCopy("Copy email", entry.email));
              if (/^[^\s@<>"?&#%]+@[^\s@<>"?&#%]+\.[^\s@<>"?&#%]+$/.test(entry.email)) {
                var mLink = el("a", "Email", "btn small");
                mLink.href = "mailto:" + encodeURIComponent(entry.email).replace(/%40/g, "@") + "?subject=" + encodeURIComponent(l.title + " is available!");
                rowActs.appendChild(mLink);
              }
            }
            if (entry.handle) {
              rowActs.appendChild(mkWlCopy(/^npub1/i.test(entry.handle) ? "Copy npub (White Noise)" : "Copy @handle", entry.handle));
            }
            row.appendChild(rowActs);
            wlBox.appendChild(row);
          });
          if (wlTotalPages > 1) {
            var pBar = el("div", "", "btns");
            var pPrev = el("button", "\u2190 Newer", "small"); pPrev.type = "button"; pPrev.disabled = PL.waitlistPage === 0;
            pPrev.addEventListener("click", function () { if (PL.waitlistPage > 0) { PL.waitlistPage--; renderPayLinksList(); } });
            var pNext = el("button", "Older \u2192", "small"); pNext.type = "button"; pNext.disabled = PL.waitlistPage + 1 >= wlTotalPages;
            pNext.addEventListener("click", function () { if (PL.waitlistPage + 1 < wlTotalPages) { PL.waitlistPage++; renderPayLinksList(); } });
            pBar.appendChild(pPrev);
            pBar.appendChild(el("span", "Page " + (PL.waitlistPage + 1) + " of " + wlTotalPages, "muted"));
            pBar.appendChild(pNext);
            wlBox.appendChild(pBar);
          }
          var wlActs = el("div", "", "btns");
          var csvBtn = button("Download waitlist (CSV)", function () {
            downloadCsv(csvBtn.id, wlMsg.id, "/api/v1/admin/pay-links/" + encodeURIComponent(l.id) + "/waitlist.csv", "ebp-waitlist-" + l.slug + "-");
          }, "small");
          csvBtn.id = "pl-wl-csv-" + l.id;
          csvBtn.setAttribute("data-pl-wl-csv", l.slug);
          wlActs.appendChild(csvBtn);
          var clrWlBtn = button("Clear waitlist", function (btn) {
            askConfirm({
              title: "Clear waitlist for \"" + l.title + "\"?",
              body: "This permanently deletes all " + wlState.entries.length + " waitlist contact(s) for this item from your server. Download the CSV first if you still need them.",
              cancel: "Keep waitlist",
              ok: "Clear waitlist"
            }).then(function (yes) {
              if (!yes) return;
              btn.disabled = true;
              api("DELETE", "/api/v1/admin/pay-links/" + encodeURIComponent(l.id) + "/waitlist")
                .then(function () {
                  l.waitlist_count = 0;
                  PL.waitlistData[l.id] = { loading: false, entries: [], err: "" };
                  if (!l.allow_waitlist) PL.waitlistFor = null;
                  delete FRESH.payLinks;
                  PL.msg = "Waitlist cleared."; PL.msgErr = false;
                  renderPayLinksList();
                  if ($("pl-msg")) say("pl-msg", "Waitlist cleared.");
                })
                .catch(function (err) { btn.disabled = false; say(wlMsg.id, err.message || "Could not clear waitlist.", true); });
            });
          }, "small");
          clrWlBtn.setAttribute("data-pl-wl-clear", l.slug);
          wlActs.appendChild(clrWlBtn);
          wlActs.appendChild(button("Close", function () {
            PL.waitlistFor = null;
            renderPayLinksList();
          }, "small"));
          wlBox.appendChild(wlActs);
        }
        item.appendChild(wlBox);
      }

      if (PL.editingFor === l.id) {
        var ebox = el("div", "", "pl-edit-box");
        ebox.setAttribute("data-pl-edit-box", l.slug);
        ebox.appendChild(el("strong", "Edit or restock \"" + l.title + "\""));
        ebox.appendChild(el("div", l.fixed_amount
          ? "Web address (/pay/" + l.slug + ") and currency (" + l.currency + ") cannot be changed after creation. Price and shipping changes apply to new checkouts only."
          : "Web address (/pay/" + l.slug + ") and currency (" + l.currency + ") cannot be changed after creation.", "muted"));

        var eKind = el("select");
        eKind.setAttribute("data-pl-edit-kind", l.slug);
        var optSimple = el("option", "Simple pay page (tips & donations)"); optSimple.value = "simple";
        var optStore = el("option", "One-page store \u2014 Early testing (orders & phone alerts)"); optStore.value = "store";
        if (!l.fixed_amount) optStore.disabled = true;
        eKind.appendChild(optSimple);
        eKind.appendChild(optStore);
        eKind.value = l.kind === "store" ? "store" : "simple";

        var eTitle = el("input"); eTitle.type = "text"; eTitle.maxLength = 80; eTitle.value = l.title || "";
        eTitle.setAttribute("data-pl-edit-title", l.slug);
        var eFixed = null;
        var eFixedL = null;
        var eShip = null;
        var eShipNote = null;
        if (l.fixed_amount) {
          eFixed = el("input"); eFixed.type = "text"; eFixed.inputMode = "decimal"; eFixed.autocomplete = "off";
          eFixed.value = l.currency === "SATS" ? String(l.fixed_amount) : plFormatAmt(l.currency, l.fixed_amount);
          eFixed.placeholder = plFixedPlaceholder(l.currency);
          eFixed.setAttribute("data-pl-edit-price", l.slug);

          eShip = el("input"); eShip.type = "text"; eShip.inputMode = "decimal"; eShip.autocomplete = "off";
          eShip.value = l.shipping_amount ? (l.currency === "SATS" ? String(l.shipping_amount) : plFormatAmt(l.currency, l.shipping_amount)) : "";
          eShip.placeholder = "Leave blank for none (e.g. " + plShippingPlaceholder(l.currency) + ")";
          eShip.setAttribute("data-pl-edit-shipping", l.slug);

          eShipNote = el("input"); eShipNote.type = "text"; eShipNote.maxLength = 160; eShipNote.autocomplete = "off";
          eShipNote.value = l.shipping_note || "";
          eShipNote.placeholder = "e.g. Continental 48 US states only \u2014 email for elsewhere";
          eShipNote.setAttribute("data-pl-edit-shipping-note", l.slug);
        }
        var eDesc = el("input"); eDesc.type = "text"; eDesc.maxLength = 240; eDesc.value = l.description || "";
        eDesc.setAttribute("data-pl-edit-desc", l.slug);
        var eRet = el("input"); eRet.type = "text"; eRet.inputMode = "url"; eRet.maxLength = 512; eRet.value = l.return_url || "";
        eRet.placeholder = "yoursite.com/thanks (blank for default)";
        eRet.setAttribute("data-pl-edit-return", l.slug);

        var eKindL = el("label", "Pay page type"); eKindL.appendChild(eKind); ebox.appendChild(eKindL);
        var eKindHint = el("div", "", "muted");
        eKindHint.setAttribute("data-pl-edit-kind-hint", l.slug);
        ebox.appendChild(eKindHint);
        var eTitleL = el("label", "Page title"); eTitleL.appendChild(eTitle); ebox.appendChild(eTitleL);
        if (eFixed) {
          eFixedL = el("label", (eKind.value === "store" ? "Price per item (" : "Fixed price (") + l.currency + ")");
          eFixedL.appendChild(eFixed);
          ebox.appendChild(eFixedL);
        }
        if (eShip) {
          var eShipL = el("label", "Flat shipping (" + l.currency + ", optional)");
          eShipL.appendChild(eShip);
          ebox.appendChild(eShipL);
          ebox.appendChild(el("div", "Added once per order \u2014 never multiplied by quantity. In a multi-item cart, only the highest flat shipping fee applies. EBP does not collect street addresses \u2014 after payment, contact the buyer in Orders to fulfill to arrange shipping.", "muted"));
        }
        if (eShipNote) {
          var eShipNoteL = el("label", "Shipping requirements / note (optional)");
          eShipNoteL.appendChild(eShipNote);
          ebox.appendChild(eShipNoteL);
          ebox.appendChild(el("div", "Shown to buyers before they pay (for example, regions you ship to or how to ask about other areas). Leave blank for none.", "muted"));
        }
        var eDescL = el("label", "Description (optional)"); eDescL.appendChild(eDesc); ebox.appendChild(eDescL);
        var eRetL = el("label", "Return page after paying (optional)"); eRetL.appendChild(eRet); ebox.appendChild(eRetL);

        var eNoteWrap = el("label", "", "ack");
        var eNote = el("input"); eNote.type = "checkbox"; eNote.checked = !!l.allow_note;
        eNoteWrap.appendChild(eNote); eNoteWrap.appendChild(el("span", "Allow visitors to include an optional short note"));
        ebox.appendChild(eNoteWrap);

        var eReqContactWrap = el("label", "", "ack");
        var eReqContact = el("input"); eReqContact.type = "checkbox"; eReqContact.checked = !!l.require_contact;
        eReqContact.setAttribute("data-pl-edit-contact", l.slug);
        eReqContactWrap.appendChild(eReqContact);
        eReqContactWrap.appendChild(el("span", "Require buyer contact (email, Nostr npub for White Noise chat, or X @handle)"));
        if (!l.fixed_amount && !l.require_contact) eReqContactWrap.classList.add("hidden");
        ebox.appendChild(eReqContactWrap);

        var eAllowQty = null;
        var eMaxQty = null;
        if (l.fixed_amount) {
          var eQtyWrap = el("label", "", "ack");
          eAllowQty = el("input"); eAllowQty.type = "checkbox"; eAllowQty.checked = !!l.allow_quantity;
          eAllowQty.setAttribute("data-pl-edit-allow-qty", l.slug);
          eQtyWrap.appendChild(eAllowQty); eQtyWrap.appendChild(el("span", "Allow quantity selection"));
          ebox.appendChild(eQtyWrap);
        }

        var eGrid = el("div", "", "pl-edit-grid");
        var eStock = el("input"); eStock.type = "number"; eStock.min = "1"; eStock.max = "1000000"; eStock.step = "1";
        eStock.placeholder = "Unlimited";
        eStock.value = (l.stock_limit !== null && l.stock_limit !== undefined) ? String(l.stock_limit) : "";
        eStock.setAttribute("data-pl-edit-stock", l.slug);
        var eStockWrap = el("div");
        var eStockL = el("label", "Total stock limit"); eStockL.appendChild(eStock); eStockWrap.appendChild(eStockL);
        eStockWrap.appendChild(el("div", "Sold so far: " + soldCount + ". Raise this number to restock, or leave blank for unlimited.", "muted"));
        if (!l.fixed_amount && (l.stock_limit === null || l.stock_limit === undefined)) eStockWrap.classList.add("hidden");
        eGrid.appendChild(eStockWrap);

        var eSort = el("input"); eSort.type = "number"; eSort.min = "-10000"; eSort.max = "10000"; eSort.step = "1";
        eSort.value = String(typeof l.sort_order === "number" ? l.sort_order : 0);
        eSort.setAttribute("data-pl-edit-sort", l.slug);
        var eSortWrap = el("div");
        var eSortL = el("label", "Catalog sort order"); eSortL.appendChild(eSort); eSortWrap.appendChild(eSortL);
        eSortWrap.appendChild(el("div", "Lower numbers appear first on /pay.", "muted"));
        eGrid.appendChild(eSortWrap);

        var syncEditQty = null;
        if (l.fixed_amount) {
          eMaxQty = el("input"); eMaxQty.type = "number"; eMaxQty.min = "1"; eMaxQty.max = "50"; eMaxQty.step = "1";
          eMaxQty.value = String(l.max_quantity || 10);
          eMaxQty.setAttribute("data-pl-edit-max-qty", l.slug);
          var eMaxWrap = el("div");
          var eMaxL = el("label", "Max per order (1–50)"); eMaxL.appendChild(eMaxQty); eMaxWrap.appendChild(eMaxL);
          eGrid.appendChild(eMaxWrap);
          syncEditQty = function () { eMaxQty.disabled = !eAllowQty.checked; };
          syncEditQty();
          eAllowQty.addEventListener("change", syncEditQty);
        }

        var eClose = el("input"); eClose.type = "datetime-local";
        var initialCloseVal = plEpochToLocalInput(l.closes_at);
        eClose.value = initialCloseVal;
        eClose.setAttribute("data-pl-edit-closes", l.slug);
        var eCloseWrap = el("div", "", "pl-edit-full");
        var eCloseL = el("label", "Close date (optional)");
        var eCloseRow = el("div", "", "pl-date-row");
        eCloseRow.appendChild(eClose);
        var eCloseClear = button("Clear", function () {
          eClose.value = "";
          eCloseClear.classList.add("hidden");
        }, "small" + (initialCloseVal ? "" : " hidden"));
        eCloseClear.setAttribute("data-pl-edit-closes-clear", l.slug);
        eClose.addEventListener("input", function () {
          eCloseClear.classList.toggle("hidden", !eClose.value);
        });
        eCloseRow.appendChild(eCloseClear);
        eCloseL.appendChild(eCloseRow);
        eCloseWrap.appendChild(eCloseL);
        eCloseWrap.appendChild(el("div", "Leave blank to stay open indefinitely. Uses your device\u2019s local time.", "muted"));
        eGrid.appendChild(eCloseWrap);
        ebox.appendChild(eGrid);

        var eOpen = el("input"); eOpen.type = "datetime-local";
        var initialOpenVal = plEpochToLocalInput(l.opens_at);
        eOpen.value = initialOpenVal;
        eOpen.setAttribute("data-pl-edit-opens", l.slug);
        var eDropToggle = plBuildOptionalToggle({
          checked: !!l.opens_at,
          dataAttr: "data-pl-edit-enable-drop",
          dataVal: l.slug,
          bodyAttr: "data-pl-edit-drop-panel",
          label: "Schedule a timed drop (optional)",
          subtitle: "Off by default. Hold sales until a future date and time (great for limited drops or event tickets) \u2014 visitors see a countdown until it opens.",
          withBody: true
        });
        var eEnableDrop = eDropToggle.chk;
        var eOpenL = el("label", "Opens at"); eOpenL.appendChild(eOpen);
        eDropToggle.body.appendChild(eOpenL);
        eDropToggle.body.appendChild(el("div", "Before this date and time, buyers see a countdown instead of the Pay button. Uses your device\u2019s local time.", "muted"));
        if (!l.fixed_amount && !l.opens_at) eDropToggle.group.classList.add("hidden");
        ebox.appendChild(eDropToggle.group);

        var eWaitlistToggle = plBuildOptionalToggle({
          checked: !!l.allow_waitlist,
          dataAttr: "data-pl-edit-waitlist",
          dataVal: l.slug,
          label: "Allow waitlist signup (optional)",
          subtitle: "Off by default. Lets visitors leave an email, Nostr npub, or X @handle when this item is sold out or before a scheduled drop opens.",
          withBody: false
        });
        var eWaitlist = eWaitlistToggle.chk;
        if (!l.fixed_amount && !l.allow_waitlist) eWaitlistToggle.group.classList.add("hidden");
        ebox.appendChild(eWaitlistToggle.group);

        var eQToggle = plBuildOptionalToggle({
          checked: !!(l.custom_questions && l.custom_questions.length),
          dataAttr: "data-pl-edit-enable-questions",
          dataVal: l.slug,
          bodyAttr: "data-pl-edit-questions-panel",
          label: "Ask custom checkout questions (optional)",
          subtitle: "Off by default. Ask buyers for extra details before paying \u2014 like T-shirt size, engraving text, attendee name, or local pickup day (up to 5 questions).",
          withBody: true
        });
        var eEnableQ = eQToggle.chk;
        var eQEd = null;
        var autoClearedForSimple = false;
        var simpleClearSnapshot = null;
        function syncEditKindHint() {
          if (eFixedL && eFixedL.firstChild) {
            eFixedL.firstChild.nodeValue = (eKind.value === "store" ? "Price per item (" : "Fixed price (") + l.currency + ")";
          }
          if (eKind.value === "store") {
            autoClearedForSimple = false;
            eKindHint.textContent = "One-page store pages show up in Orders to fulfill when paid and alert your phone (when Phone alerts are on).";
            return;
          }
          var hasStoreFlags = eReqContact.checked
            || !!(eShip && eShip.value.trim())
            || !!(eShipNote && eShipNote.value.trim())
            || eStock.value.trim() !== ""
            || !!(eAllowQty && eAllowQty.checked)
            || (eEnableDrop.checked && eOpen.value.trim() !== "")
            || eWaitlist.checked
            || !!(eEnableQ.checked && eQEd && eQEd.hasAny());
          if (hasStoreFlags) {
            autoClearedForSimple = false;
            eKindHint.textContent = "Note: turning off buyer contact, shipping, stock limit, and quantity (plus scheduled drops, waitlist, and custom questions) below is required for this page to act as a Simple pay page.";
          } else if (autoClearedForSimple) {
            eKindHint.textContent = "Store-only options (buyer contact, shipping, stock limit, quantity, scheduled drops, waitlist, and custom questions) were cleared for Simple mode \u2014 switch back to One-page store to undo, or click Save changes to apply.";
          } else if (!l.fixed_amount) {
            eKindHint.textContent = "Simple pay pages skip the Orders to fulfill checklist. To switch to a fixed-price One-page store, create a new page with a fixed price.";
          } else {
            eKindHint.textContent = "Simple pay pages skip the Orders to fulfill checklist.";
          }
        }
        eQEd = plBuildQuestionsEditor(l.custom_questions || [], l.slug, syncEditKindHint);
        eQToggle.body.appendChild(eQEd.el);
        if (!l.fixed_amount && !(l.custom_questions && l.custom_questions.length)) eQToggle.group.classList.add("hidden");
        ebox.appendChild(eQToggle.group);

        function syncEditOptPanels() {
          eDropToggle.body.classList.toggle("hidden", !eEnableDrop.checked);
          eQToggle.body.classList.toggle("hidden", !eEnableQ.checked);
          syncEditKindHint();
        }
        eEnableDrop.addEventListener("change", syncEditOptPanels);
        eEnableQ.addEventListener("change", function () {
          if (eEnableQ.checked && eQEd && !eQEd.hasAny()) eQEd.ensureOneRow();
          syncEditOptPanels();
        });

        eKind.addEventListener("change", function () {
          if (eKind.value === "store") {
            if (simpleClearSnapshot) {
              eReqContact.checked = simpleClearSnapshot.reqContact;
              if (eShip) eShip.value = simpleClearSnapshot.ship;
              if (eShipNote) eShipNote.value = simpleClearSnapshot.shipNote;
              eStock.value = simpleClearSnapshot.stock;
              if (eAllowQty) { eAllowQty.checked = simpleClearSnapshot.allowQty; if (syncEditQty) syncEditQty(); }
              eEnableDrop.checked = simpleClearSnapshot.enableDrop;
              eOpen.value = simpleClearSnapshot.openVal;
              eWaitlist.checked = simpleClearSnapshot.waitlist;
              eEnableQ.checked = simpleClearSnapshot.enableQ;
              if (eQEd) eQEd.restore(simpleClearSnapshot.questions);
              simpleClearSnapshot = null;
            } else if (!eReqContact.checked) {
              eReqContact.checked = true;
            }
          } else {
            var hadStoreFlags = eReqContact.checked
              || !!(eShip && eShip.value.trim())
              || !!(eShipNote && eShipNote.value.trim())
              || eStock.value.trim() !== ""
              || !!(eAllowQty && eAllowQty.checked)
              || eEnableDrop.checked
              || eWaitlist.checked
              || eEnableQ.checked;
            if (hadStoreFlags) {
              simpleClearSnapshot = {
                reqContact: eReqContact.checked,
                ship: eShip ? eShip.value : "",
                shipNote: eShipNote ? eShipNote.value : "",
                stock: eStock.value,
                allowQty: !!(eAllowQty && eAllowQty.checked),
                enableDrop: eEnableDrop.checked,
                openVal: eOpen.value,
                waitlist: eWaitlist.checked,
                enableQ: eEnableQ.checked,
                questions: eQEd ? eQEd.snapshot() : []
              };
              eReqContact.checked = false;
              if (eShip) eShip.value = "";
              if (eShipNote) eShipNote.value = "";
              eStock.value = "";
              if (eAllowQty) { eAllowQty.checked = false; if (syncEditQty) syncEditQty(); }
              eEnableDrop.checked = false;
              eOpen.value = "";
              eWaitlist.checked = false;
              eEnableQ.checked = false;
              eQEd.clearAll();
              autoClearedForSimple = true;
            }
          }
          syncEditOptPanels();
        });
        eReqContact.addEventListener("change", syncEditKindHint);
        if (eShip) eShip.addEventListener("input", syncEditKindHint);
        if (eShipNote) eShipNote.addEventListener("input", syncEditKindHint);
        eStock.addEventListener("input", syncEditKindHint);
        if (eAllowQty) eAllowQty.addEventListener("change", syncEditKindHint);
        eOpen.addEventListener("input", syncEditKindHint);
        eWaitlist.addEventListener("change", syncEditKindHint);
        syncEditOptPanels();

        var eShowWrap = el("label", "", "ack");
        var eShow = el("input"); eShow.type = "checkbox"; eShow.checked = l.show_in_directory !== false;
        eShow.setAttribute("data-pl-edit-show-dir", l.slug);
        eShowWrap.appendChild(eShow); eShowWrap.appendChild(el("span", "Show this item on my /pay storefront"));
        ebox.appendChild(eShowWrap);

        var eHideWrap = el("label", "", "ack");
        var eHide = el("input"); eHide.type = "checkbox"; eHide.checked = !!l.hide_when_sold_out;
        eHide.setAttribute("data-pl-edit-hide-sold", l.slug);
        eHideWrap.appendChild(eHide); eHideWrap.appendChild(el("span", "Hide from /pay automatically when sold out"));
        ebox.appendChild(eHideWrap);

        // Multi-photo gallery management (up to 5 photos; in-place updates preserve unsaved drawer edits)
        var galleryVers = plImageVersions(l);
        var galleryBusy = false;
        var eGalleryStrip = el("div", "", "pl-gallery-strip");
        eGalleryStrip.setAttribute("data-pl-gallery-strip", l.slug);
        var ePhotoInput = document.createElement("input");
        ePhotoInput.type = "file";
        ePhotoInput.multiple = true;
        ePhotoInput.accept = "image/png,image/jpeg,image/webp";
        ePhotoInput.setAttribute("data-pl-edit-photo", l.slug);
        var ePhotoLab = el("label", "");
        var ePhotoLabText = document.createTextNode("");
        ePhotoLab.appendChild(ePhotoLabText);
        ePhotoLab.appendChild(ePhotoInput);
        var ePhotoSection = el("div", "", "pl-photo-row");
        var ePhotoMsg = el("p", "", "msg hidden");
        ePhotoMsg.setAttribute("data-pl-edit-msg", l.slug);
        function showEditMsg(text, isErr) {
          ePhotoMsg.textContent = text;
          ePhotoMsg.className = "msg " + (isErr ? "bad" : "ok");
          ePhotoMsg.setAttribute("role", isErr ? "alert" : "status");
        }
        var ePhotoClearBtn = button("Clear file", function () {
          ePhotoInput.value = "";
          ePhotoClearBtn.classList.add("hidden");
        }, "small hidden");
        ePhotoInput.addEventListener("change", function () {
          ePhotoClearBtn.classList.toggle("hidden", !(ePhotoInput.files && ePhotoInput.files.length));
        });
        function setGalleryBusy(busy) {
          galleryBusy = !!busy;
          ePhotoUploadBtn.disabled = galleryBusy || galleryVers.length >= MAX_PAY_LINK_PHOTOS;
          ePhotoInput.disabled = galleryBusy || galleryVers.length >= MAX_PAY_LINK_PHOTOS;
          ePhotoRemoveBtn.disabled = galleryBusy;
          eGalleryStrip.querySelectorAll("button").forEach(function (b) { b.disabled = galleryBusy; });
        }
        var ePhotoUploadBtn = button("Upload photo", function () {
          if (galleryBusy) return;
          var files = ePhotoInput.files ? Array.prototype.slice.call(ePhotoInput.files) : [];
          if (!files.length) { showEditMsg("Choose a picture first.", true); return; }
          var remaining = MAX_PAY_LINK_PHOTOS - galleryVers.length;
          if (remaining <= 0) { showEditMsg("This item already has the maximum of 5 photos. Remove one first.", true); return; }
          if (files.length > remaining) {
            showEditMsg("You can add at most " + remaining + " more photo" + (remaining === 1 ? "" : "s") + " (5 max per item).", true);
            return;
          }
          setGalleryBusy(true);
          if (files.some(function (pf) { return pf.size > MAX_PAY_LINK_IMAGE_BYTES; })) {
            showEditMsg("Shrinking picture\u2026", false);
          }
          var usePlainFirst = (galleryVers.length === 0 && files.length === 1);
          var chain = Promise.resolve(null);
          files.forEach(function (pf, idx) {
            chain = chain.then(function () {
              var q = (usePlainFirst && idx === 0) ? "" : "?mode=append";
              return plUploadImage(l.id, pf, null, q).then(function (updated) {
                var nextVers = updated && Array.isArray(updated.image_versions)
                  ? updated.image_versions
                  : (updated && updated.image_version ? galleryVers.concat([updated.image_version]) : galleryVers);
                galleryVers = nextVers.slice(0, MAX_PAY_LINK_PHOTOS);
                setCardThumb(galleryVers[0] || null, galleryVers);
                return updated;
              });
            });
          });
          chain
            .then(function () {
              galleryBusy = false;
              renderGalleryManager();
              ePhotoInput.value = "";
              ePhotoClearBtn.classList.add("hidden");
              delete FRESH.payLinks;
              if ($("pl-msg")) $("pl-msg").classList.add("hidden");
              showEditMsg(files.length === 1 ? "Item photo saved." : (files.length + " photos saved."), false);
            })
            .catch(function (err) {
              galleryBusy = false;
              renderGalleryManager();
              ePhotoInput.value = "";
              ePhotoClearBtn.classList.add("hidden");
              showEditMsg(err.message, true);
            });
        }, "small");
        var ePhotoRemoveBtn = button("Remove photo", function () {
          if (galleryBusy) return;
          var removeAll = galleryVers.length > 1;
          var doDelete = function () {
            setGalleryBusy(true);
            plDeleteImage(l.id, removeAll ? "all" : null)
              .then(function () {
                galleryVers = [];
                setCardThumb(null, []);
                galleryBusy = false;
                renderGalleryManager();
                ePhotoInput.value = "";
                ePhotoClearBtn.classList.add("hidden");
                delete FRESH.payLinks;
                if ($("pl-msg")) $("pl-msg").classList.add("hidden");
                showEditMsg(removeAll ? "All item photos removed." : "Item photo removed.", false);
              })
              .catch(function (err) {
                galleryBusy = false;
                renderGalleryManager();
                showEditMsg(err.message, true);
              });
          };
          if (removeAll) {
            askConfirm({
              title: "Remove all " + galleryVers.length + " photos?",
              body: "This removes every photo from \"" + l.title + "\". You can upload new photos later.",
              cancel: "Keep photos",
              ok: "Remove all photos"
            }).then(function (yes) { if (yes) doDelete(); });
          } else {
            doDelete();
          }
        }, "small");

        function renderGalleryManager() {
          clear(eGalleryStrip);
          eGalleryStrip.classList.toggle("hidden", !galleryVers.length);
          ePhotoLabText.nodeValue = "Item photos (" + galleryVers.length + " of " + MAX_PAY_LINK_PHOTOS + " \u2014 PNG, JPEG or WebP, auto-shrunk under 250 KB)";
          ePhotoUploadBtn.textContent = galleryVers.length === 0 ? "Upload photo" : "Add photo";
          ePhotoUploadBtn.disabled = galleryBusy || galleryVers.length >= MAX_PAY_LINK_PHOTOS;
          ePhotoInput.disabled = galleryBusy || galleryVers.length >= MAX_PAY_LINK_PHOTOS;
          ePhotoRemoveBtn.textContent = galleryVers.length > 1 ? "Remove all photos" : "Remove photo";
          ePhotoRemoveBtn.disabled = galleryBusy;
          ePhotoRemoveBtn.classList.toggle("hidden", !galleryVers.length);

          galleryVers.forEach(function (ver, idx) {
            var slotEl = el("div", "", "pl-gallery-slot");
            slotEl.setAttribute("data-pl-gallery-slot", String(idx));
            var slotUrl = plSafeSlotUrl(l, idx, ver);
            if (slotUrl) {
              var sImg = document.createElement("img");
              sImg.src = slotUrl;
              sImg.alt = "Photo " + String(idx + 1);
              slotEl.appendChild(sImg);
            }
            if (idx === 0) {
              slotEl.appendChild(el("span", "Cover", "pl-gallery-slot-tag"));
            }
            var sActs = el("div", "", "pl-gallery-slot-acts");
            if (idx > 0) {
              var covBtn = button("Make cover", function () {
                if (galleryBusy) return;
                setGalleryBusy(true);
                var nextOrder = [idx];
                for (var k = 0; k < galleryVers.length; k++) {
                  if (k !== idx) nextOrder.push(k);
                }
                plReorderImages(l.id, nextOrder)
                  .then(function (updated) {
                    var nextVers = updated && Array.isArray(updated.image_versions)
                      ? updated.image_versions
                      : nextOrder.map(function (pos) { return galleryVers[pos]; });
                    galleryVers = nextVers.slice(0, MAX_PAY_LINK_PHOTOS);
                    setCardThumb(galleryVers[0] || null, galleryVers);
                    galleryBusy = false;
                    renderGalleryManager();
                    delete FRESH.payLinks;
                    showEditMsg("Cover photo updated.", false);
                  })
                  .catch(function (err) { galleryBusy = false; renderGalleryManager(); showEditMsg(err.message, true); });
              }, "small");
              covBtn.disabled = galleryBusy;
              covBtn.setAttribute("data-pl-make-cover", String(idx));
              sActs.appendChild(covBtn);
            }
            var rmSlotBtn = button("Remove", function () {
              if (galleryBusy) return;
              setGalleryBusy(true);
              plDeleteImage(l.id, idx)
                .then(function (updated) {
                  var nextVers = updated && Array.isArray(updated.image_versions)
                    ? updated.image_versions
                    : galleryVers.filter(function (_, k) { return k !== idx; });
                  galleryVers = nextVers.slice(0, MAX_PAY_LINK_PHOTOS);
                  setCardThumb(galleryVers[0] || null, galleryVers);
                  galleryBusy = false;
                  renderGalleryManager();
                  delete FRESH.payLinks;
                  showEditMsg("Photo removed.", false);
                })
                .catch(function (err) { galleryBusy = false; renderGalleryManager(); showEditMsg(err.message, true); });
            }, "small");
            rmSlotBtn.disabled = galleryBusy;
            rmSlotBtn.setAttribute("data-pl-remove-slot", String(idx));
            sActs.appendChild(rmSlotBtn);
            slotEl.appendChild(sActs);
            eGalleryStrip.appendChild(slotEl);
          });
        }
        renderGalleryManager();
        ebox.appendChild(ePhotoLab);
        ebox.appendChild(eGalleryStrip);
        ePhotoSection.appendChild(ePhotoUploadBtn);
        ePhotoSection.appendChild(ePhotoClearBtn);
        ePhotoSection.appendChild(ePhotoRemoveBtn);
        ebox.appendChild(ePhotoSection);
        ebox.appendChild(ePhotoMsg);

        var eActs = el("div", "", "btns");
        eActs.appendChild(button("Save changes", function (btn) {
          var fixedVal = null;
          if (eFixed) {
            fixedVal = eFixed.value.trim();
            if (!fixedVal) {
              showEditMsg("Enter a fixed price per item.", true);
              return;
            }
          }
          var stockVal = plParseStrictInt(eStock, true, null, 1, 1000000);
          if (typeof stockVal === "number" && isNaN(stockVal)) {
            showEditMsg("Stock limit must be a whole number between 1 and 1,000,000 (or blank for unlimited).", true);
            return;
          }
          var sortVal = plParseStrictInt(eSort, true, 0, -10000, 10000);
          if (isNaN(sortVal)) {
            showEditMsg("Catalog sort order must be a whole number between -10,000 and 10,000.", true);
            return;
          }
          var nowCheck = Math.floor(Date.now() / 1000);
          var opensVal = null;
          if (eEnableDrop.checked) {
            opensVal = plParseCloseInput(eOpen, initialOpenVal, l.opens_at);
            if (typeof opensVal === "number" && isNaN(opensVal)) {
              showEditMsg("Enter a valid open date and time, or turn off Schedule a timed drop.", true);
              return;
            }
            if (opensVal === null) {
              showEditMsg("Pick a future date and time for your scheduled drop, or turn off Schedule a timed drop.", true);
              return;
            }
            if (eOpen.value !== initialOpenVal && opensVal <= nowCheck) {
              showEditMsg("Open date is in the past. Pick a future date and time, or turn off Schedule a timed drop.", true);
              return;
            }
          }
          var closesVal = plParseCloseInput(eClose, initialCloseVal, l.closes_at);
          if (typeof closesVal === "number" && isNaN(closesVal)) {
            showEditMsg("Enter a valid close date and time, or leave it blank.", true);
            return;
          }
          if (closesVal !== null && eClose.value !== initialCloseVal && closesVal <= nowCheck) {
            showEditMsg("Close date is in the past. Pick a future date and time, or leave it blank.", true);
            return;
          }
          if (opensVal !== null && closesVal !== null && closesVal <= opensVal) {
            showEditMsg("Close date must be after the open date.", true);
            return;
          }
          var qRes = eEnableQ.checked ? eQEd.read() : { ok: true, questions: [] };
          if (!qRes.ok) {
            showEditMsg(qRes.error, true);
            return;
          }
          var pendingFiles = ePhotoInput.files ? Array.prototype.slice.call(ePhotoInput.files) : [];
          if (pendingFiles.length > MAX_PAY_LINK_PHOTOS - galleryVers.length) {
            showEditMsg("You can have at most 5 photos per item. Remove one before adding more.", true);
            return;
          }
          var patch = {
            kind: eKind.value,
            title: eTitle.value,
            description: eDesc.value,
            return_url: eRet.value.trim() || null,
            allow_note: eNote.checked,
            require_contact: eReqContact.checked,
            stock_limit: stockVal,
            opens_at: opensVal,
            closes_at: closesVal,
            allow_waitlist: eWaitlist.checked,
            custom_questions: qRes.questions,
            show_in_directory: eShow.checked,
            hide_when_sold_out: eHide.checked,
            sort_order: sortVal
          };
          if (fixedVal !== null) {
            patch.fixed_amount = fixedVal;
          }
          if (eShip) {
            patch.shipping_amount = eShip.value.trim() || null;
          }
          if (eShipNote) {
            patch.shipping_note = eShipNote.value.trim() || null;
          }
          if (eAllowQty && eMaxQty) {
            patch.allow_quantity = eAllowQty.checked;
            if (eAllowQty.checked) {
              var mq = plParseStrictInt(eMaxQty, false, 10, 1, 50);
              if (isNaN(mq)) {
                showEditMsg("Max per order must be a whole number between 1 and 50.", true);
                return;
              }
              patch.max_quantity = mq;
            }
          }
          btn.disabled = true;
          var prepPhotos = pendingFiles.length
            ? (function () {
                if (pendingFiles.some(function (pf) { return pf.size > MAX_PAY_LINK_IMAGE_BYTES; })) {
                  showEditMsg("Shrinking picture\u2026", false);
                }
                return Promise.all(pendingFiles.map(function (pf) { return shrinkPayLinkPhoto(pf); })).catch(function (err) {
                  ePhotoInput.value = "";
                  ePhotoClearBtn.classList.add("hidden");
                  throw err;
                });
              })()
            : Promise.resolve([]);
          prepPhotos
            .then(function (shrunkBodies) {
              return api("PATCH", "/api/v1/admin/pay-links/" + encodeURIComponent(l.id), patch)
                .then(function () {
                  if (!pendingFiles.length) return { photoErr: null };
                  var usePlainFirst = (galleryVers.length === 0 && pendingFiles.length === 1);
                  var uChain = Promise.resolve();
                  pendingFiles.forEach(function (pf, idx) {
                    uChain = uChain.then(function () {
                      var q = (usePlainFirst && idx === 0) ? "" : "?mode=append";
                      return plUploadImage(l.id, pf, shrunkBodies[idx], q);
                    });
                  });
                  return uChain
                    .then(function () { return { photoErr: null }; })
                    .catch(function (err) {
                      if (err && err.status === 401) throw err;
                      return { photoErr: err.message };
                    });
                });
            })
            .then(function (res) {
              PL.editingFor = null;
              if (res && res.photoErr) {
                PL.msg = "Pay page updated, but photo was not saved: " + res.photoErr;
                PL.msgErr = true;
              } else {
                PL.msg = "Pay page updated."; PL.msgErr = false;
              }
              return loadPayLinks(true);
            })
            .catch(function (err) { showEditMsg(err.message, true); })
            .then(function () { btn.disabled = false; });
        }, "small primary"));
        eActs.appendChild(button("Cancel", function () {
          PL.editingFor = null;
          renderPayLinksList();
        }, "small"));
        ebox.appendChild(eActs);
        item.appendChild(ebox);
      }

      if (PL.enabled && l.active && PL.buttonFor === l.id && /^https?:\/\//i.test(url)) {
        var bbox = el("div", "", "pl-btn-box");
        bbox.setAttribute("data-pl-button-box", l.slug);
        bbox.appendChild(el("strong", "Put a button on any website"));
        bbox.appendChild(el("p", "Paste this into Carrd, WordPress, Squarespace, Ghost, Wix, or any HTML page — or use Copy link with a regular button on free plans or Substack. No plugin or JavaScript needed.", "muted"));
        var helpActs = el("div", "", "btns");
        helpActs.appendChild(button("Step-by-step website guides (Carrd, WordPress, …)", function () {
          openHelpTopic("website-button");
        }, "small"));
        bbox.appendChild(helpActs);
        if (plIsLocalBase(PL.base)) {
          bbox.appendChild(el("p", "This uses your server's current address. Once you connect your own domain (Settings → Use your own address), copy the button again.", "muted"));
        }
        var curLabel = Object.prototype.hasOwnProperty.call(PL.buttonLabels, l.id) ? PL.buttonLabels[l.id] : "Pay with Bitcoin";
        var lblLab = el("label", "Button text");
        var lblIn = document.createElement("input");
        lblIn.type = "text"; lblIn.maxLength = 60; lblIn.placeholder = "Pay with Bitcoin"; lblIn.value = curLabel;
        lblIn.setAttribute("data-pl-button-label", l.slug);
        lblLab.appendChild(lblIn);
        bbox.appendChild(lblLab);

        var prevWrap = el("div", "", "pl-btn-prev");
        var cols = plButtonColors();
        var prevA = el("a", plCleanButtonLabel(curLabel));
        prevA.href = url; prevA.target = "_blank"; prevA.rel = "noopener noreferrer";
        prevA.style.display = "inline-block";
        prevA.style.padding = "12px 20px";
        prevA.style.background = cols.bg;
        prevA.style.color = cols.fg;
        prevA.style.fontWeight = "600";
        prevA.style.fontSize = "16px";
        prevA.style.lineHeight = "1.2";
        prevA.style.borderRadius = "10px";
        prevA.style.textDecoration = "none";
        prevWrap.appendChild(prevA);
        bbox.appendChild(prevWrap);

        bbox.appendChild(el("div", "HTML button (works on any website)", "muted"));
        var htmlCode = el("pre", plButtonHtml(url, l.slug, curLabel), "pl-code");
        htmlCode.setAttribute("data-pl-html", l.slug);
        bbox.appendChild(htmlCode);
        var htmlActs = el("div", "", "btns");
        htmlActs.appendChild(button("Copy HTML button", function (btn) {
          plCopySnippet(htmlCode.textContent, "HTML button copied.", btn);
        }, "small primary"));
        bbox.appendChild(htmlActs);

        bbox.appendChild(el("div", "Markdown link (newsletters, docs, GitHub)", "muted"));
        var mdCode = el("pre", plButtonMarkdown(url, curLabel), "pl-code");
        mdCode.setAttribute("data-pl-md", l.slug);
        bbox.appendChild(mdCode);
        var mdActs = el("div", "", "btns");
        mdActs.appendChild(button("Copy Markdown", function (btn) {
          plCopySnippet(mdCode.textContent, "Markdown link copied.", btn);
        }, "small"));
        bbox.appendChild(mdActs);

        var embFold = document.createElement("details");
        embFold.className = "fold";
        var embSum = document.createElement("summary");
        var embFx = el("span", "", "fx");
        embFx.appendChild(el("span", "Optional: checkout panel script (embed.js)", "ft"));
        embSum.appendChild(embFx);
        embFold.appendChild(embSum);
        embFold.appendChild(el("p", "Optional, served from your own server with no third-party code. Shows a quick confirmation panel before opening your Pay Page, and still works as a plain button if scripts are blocked. If you paste multiple buttons on one page, you only need the <script> line once.", "muted"));
        if (plIsPlainHttpNonLoopback(PL.base)) {
          embFold.appendChild(el("p", "Note: the confirmation panel only activates on https:// (or localhost for local testing). On a plain http:// LAN address, the button still works as a plain link.", "muted"));
        }
        var embCode = el("pre", plButtonPanelEmbed(PL.base, url, l.slug, curLabel), "pl-code");
        embCode.setAttribute("data-pl-embed", l.slug);
        embFold.appendChild(embCode);
        var embActs = el("div", "", "btns");
        embActs.appendChild(button("Copy panel embed", function (btn) {
          plCopySnippet(embCode.textContent, "Panel embed copied.", btn);
        }, "small"));
        embFold.appendChild(embActs);
        bbox.appendChild(embFold);

        lblIn.addEventListener("input", function () {
          PL.buttonLabels[l.id] = lblIn.value;
          prevA.textContent = plCleanButtonLabel(lblIn.value);
          htmlCode.textContent = plButtonHtml(url, l.slug, lblIn.value);
          mdCode.textContent = plButtonMarkdown(url, lblIn.value);
          embCode.textContent = plButtonPanelEmbed(PL.base, url, l.slug, lblIn.value);
        });
        item.appendChild(bbox);
      }
      listCard.appendChild(item);
    });
    wrap.appendChild(listCard);
  } else if (PL.enabled && !PL.creating) {
    // Warm beginner-friendly empty state with Simple vs Store item picker and 1-tap starter templates.
    var empty = el("div", "", "card");
    empty.id = "pl-empty";
    empty.appendChild(el("h3", "What kind of page do you want?"));
    empty.appendChild(el("p", "Choose a simple pay page for tips & donations, or a one-page store that collects buyer details and tracks orders.", "muted"));
    empty.appendChild(plBuildKindPicker(null, function (kind) {
      PL.creating = true; PL.tpl = null; PL.createKind = kind;
      PL.msg = ""; PL.msgErr = false;
      renderPayLinks();
    }));
    empty.appendChild(el("p", "Or start with a 1-tap template:", "muted"));
    var eg = el("div", "", "pl-tpls");
    PL_TEMPLATES.forEach(function (tpl) {
      var b = el("button", "", "pl-tpl");
      b.type = "button"; b.setAttribute("data-tpl", tpl.id);
      b.appendChild(el("strong", tpl.name));
      b.appendChild(el("span", tpl.desc));
      b.addEventListener("click", function () {
        PL.creating = true; PL.tpl = tpl.id; PL.createKind = tpl.kind || "simple";
        PL.msg = ""; PL.msgErr = false;
        renderPayLinks();
      });
      eg.appendChild(b);
    });
    empty.appendChild(eg);
    wrap.appendChild(empty);
  }
}
function plBuildKindPicker(activeKind, onSelect) {
  var grid = el("div", "", "pl-kind-grid");
  var specs = [
    {
      id: "simple",
      title: "Simple pay page",
      badge: "",
      desc: "Best for tips, donations, and quick payments. No buyer details or order checklist."
    },
    {
      id: "store",
      title: "One-page store",
      badge: "Early testing",
      desc: "Sell a product, service, or ticket on one simple page. Asks the buyer for an email or chat handle and alerts you when an order comes in."
    }
  ];
  var btns = {};
  specs.forEach(function (spec) {
    var b = el("button", "", "pl-kind-card" + (activeKind === spec.id ? " on" : ""));
    b.type = "button";
    b.setAttribute("data-pl-kind", spec.id);
    if (activeKind !== null) b.setAttribute("aria-pressed", activeKind === spec.id ? "true" : "false");
    var head = el("span", "", "pl-kind-head");
    head.appendChild(el("span", spec.title));
    if (spec.badge) head.appendChild(el("span", spec.badge, "pl-early-pill"));
    b.appendChild(head);
    b.appendChild(el("span", spec.desc, "pl-kind-desc"));
    b.addEventListener("click", function () { onSelect(spec.id, btns); });
    btns[spec.id] = b;
    grid.appendChild(b);
  });
  grid._btns = btns;
  return grid;
}
function renderPayLinks() {
  renderPayLinksSettings();

  var box = $("inv-links-body");
  if (!box) return;
  clear(box);
  var topMsg = PL.msg || "";
  var topMsgErr = PL.msgErr;
  PL.msg = "";
  PL.msgErr = false;
  if (!PL.enabled) {
    if (PL.loadErr) {
      var errBox = el("div", "", "card");
      errBox.id = "pl-load-err";
      retryCard(errBox, PL.loadErr, function () { loadPayLinks(true); });
      box.appendChild(errBox);
      return;
    }
    if (!plNeedsAttentionWhenOff()) return;
    var offCard = el("div", "", "card");
    offCard.id = "pl-off-attention";
    offCard.appendChild(el("strong", "Pay Pages are currently off"));
    offCard.appendChild(el("p", "Visitors cannot open /pay links right now, but you can still fulfill open store orders and resolve oversold items below.", "muted"));
    var offMsg = el("p", topMsg, "msg" + (topMsg ? (topMsgErr ? " bad" : " ok") : " hidden"));
    offMsg.id = "pl-msg";
    offCard.appendChild(offMsg);
    box.appendChild(offCard);
    var offOrdersWrap = el("div");
    offOrdersWrap.id = "pl-orders-wrap";
    box.appendChild(offOrdersWrap);
    renderPayLinksOrders();
    if (plHasOversoldLink()) {
      var offListWrap = el("div");
      offListWrap.id = "pl-list-wrap";
      box.appendChild(offListWrap);
      renderPayLinksList();
    }
    flushPendingScroll();
    return;
  }

  // 1. Compact top bar: your public /pay page + New pay page CTA.
  var intro = el("div", "", "card");
  var dirUrl = PL.base + "/pay";
  var hasLinks = PL.links.length > 0;
  var cartCurrencyCounts = {};
  var cartReady = false;
  PL.links.forEach(function (item) {
    if (item && item.active && item.show_in_directory !== false && item.fixed_amount) {
      var cc = String(item.currency || "").toUpperCase();
      cartCurrencyCounts[cc] = (cartCurrencyCounts[cc] || 0) + 1;
      if (cartCurrencyCounts[cc] >= 2) cartReady = true;
    }
  });
  intro.appendChild(el("strong", cartReady ? "Your storefront & multi-item cart" : "Your public Pay Pages address"));
  intro.appendChild(el("div", dirUrl, "pl-url"));
  if (!hasLinks) {
    intro.appendChild(el("p", "Create your first pay page below \u2014 once you add one, your shareable /pay storefront will go live at this address.", "muted"));
  } else if (cartReady) {
    intro.appendChild(el("p", "Share this storefront link so customers can add multiple items to one cart and pay once \u2014 or copy any individual item link below. (Items in different currencies are bought separately.)", "muted"));
  } else {
    intro.appendChild(el("p", "Share this main page or any individual page below. Every visitor gets a fresh Lightning & Ark checkout.", "muted"));
  }
  if (plIsLocalBase(PL.base)) {
    intro.appendChild(el("p", "This uses your server\u2019s current address. Once you connect your own domain (Settings \u2192 Use your own address), share that address instead.", "muted"));
  }
  var dirRow = el("div", "", "btns");
  dirRow.appendChild(button(PL.creating ? "Close form" : "+ New pay page", function () {
    PL.creating = !PL.creating;
    PL.tpl = null; PL.createKind = "simple";
    PL.msg = ""; PL.msgErr = false;
    renderPayLinks();
  }, PL.creating ? "" : "primary"));
  if (hasLinks) {
    var dirOpen = plOpenLink(dirUrl, "Open");
    if (dirOpen) dirRow.appendChild(dirOpen);
    if (typeof navigator.share === "function") {
      dirRow.appendChild(button("Share main link", function (btn) {
        plShareUrl("Pay with Bitcoin", "Choose a payment option:", dirUrl, btn);
      }, "small"));
    }
    dirRow.appendChild(button("Copy main link", function (btn) { plCopyUrl(dirUrl, btn); }, "small"));
  }
  dirRow.appendChild(button("How One-page store works", function () { openHelpTopic("rich-pay-pages"); }, "small"));
  intro.appendChild(dirRow);
  var msg = el("p", topMsg, "msg" + (topMsg ? (topMsgErr ? " bad" : " ok") : " hidden"));
  msg.id = "pl-msg";
  intro.appendChild(msg);
  box.appendChild(intro);

  // 2. Creation form (shown on demand via "+ New pay page" or clicking a starter template).
  if (PL.creating) {
    var initKind = PL.createKind === "store" ? "store" : "simple";
    var f = el("div", "", "card");
    f.id = "pl-create-card";
    f.appendChild(el("h3", "New pay page"));
    f.appendChild(el("p", "Starts as a simple pay page, or pick One-page store below to collect buyer details and track orders:", "muted"));

    var fTitle = el("input"); fTitle.type = "text"; fTitle.id = "pl-title"; fTitle.maxLength = 80; fTitle.autocomplete = "off"; fTitle.placeholder = "Buy me a coffee";
    var fSlug = el("input"); fSlug.type = "text"; fSlug.id = "pl-slug"; fSlug.maxLength = 48; fSlug.autocomplete = "off"; fSlug.spellcheck = false; fSlug.placeholder = "coffee";
    var fSlugHint = el("div", "Visitors open " + PL.base + "/pay/your-name", "muted");
    var fCur = el("select"); fCur.id = "pl-cur";
    var curList = ["USD", "EUR", "GBP", "CAD", "AUD", "CHF", "JPY", "SATS"];
    curList.forEach(function (c) { var o = el("option", c); o.value = c; fCur.appendChild(o); });
    if (FIAT && curList.indexOf(FIAT.code) >= 0) fCur.value = FIAT.code;
    var fPresets = el("input"); fPresets.type = "text"; fPresets.id = "pl-presets"; fPresets.autocomplete = "off"; fPresets.placeholder = plPresetsPlaceholder(fCur.value);
    var fFixed = el("input"); fFixed.type = "text"; fFixed.id = "pl-fixed"; fFixed.inputMode = "decimal"; fFixed.autocomplete = "off"; fFixed.placeholder = "Leave blank for tips & donations";
    var fFixedLabel = el("label", "Fixed price (optional)"); fFixedLabel.setAttribute("for", "pl-fixed");
    var fFixedHint = el("div", "Leave blank to let visitors pick a button or enter their own amount.", "muted");
    var shippingBox = el("div"); shippingBox.id = "pl-shipping-box";
    var fShip = el("input"); fShip.type = "text"; fShip.id = "pl-shipping"; fShip.inputMode = "decimal"; fShip.autocomplete = "off";
    fShip.placeholder = "Leave blank for none (e.g. " + plShippingPlaceholder(fCur.value) + ")";
    var fShipLabel = el("label", "Flat shipping (optional)"); fShipLabel.setAttribute("for", "pl-shipping");
    var fShipHint = el("div", "Charged once per order (same currency as price, never multiplied by quantity). In a multi-item cart, only the highest flat shipping fee applies. EBP does not collect street addresses \u2014 after payment, contact the buyer in Orders to fulfill to arrange shipping.", "muted");
    var fShipNote = el("input"); fShipNote.type = "text"; fShipNote.id = "pl-shipping-note"; fShipNote.maxLength = 160; fShipNote.autocomplete = "off";
    fShipNote.placeholder = "e.g. Continental 48 US states only \u2014 email for elsewhere";
    var fShipNoteLabel = el("label", "Shipping requirements / note (optional)"); fShipNoteLabel.setAttribute("for", "pl-shipping-note");
    var fShipNoteHint = el("div", "Short note shown to buyers before they pay (for example, regions you ship to or how to ask about other areas).", "muted");
    shippingBox.appendChild(fShipLabel);
    shippingBox.appendChild(fShip);
    shippingBox.appendChild(fShipHint);
    shippingBox.appendChild(fShipNoteLabel);
    shippingBox.appendChild(fShipNote);
    shippingBox.appendChild(fShipNoteHint);
    var fCustomWrap = el("label", "", "ack"); var fCustom = el("input"); fCustom.type = "checkbox"; fCustom.id = "pl-custom"; fCustom.checked = (initKind === "simple");
    fCustomWrap.appendChild(fCustom); fCustomWrap.appendChild(el("span", "Allow visitors to enter a custom amount"));

    var fReqContactWrap = el("label", "", "ack");
    var fReqContact = el("input"); fReqContact.type = "checkbox"; fReqContact.id = "pl-require-contact"; fReqContact.checked = (initKind === "store");
    fReqContactWrap.appendChild(fReqContact);
    fReqContactWrap.appendChild(el("span", "Require buyer contact (email, Nostr npub for White Noise chat, or X @handle)"));

    var fDesc = el("input"); fDesc.type = "text"; fDesc.id = "pl-desc"; fDesc.maxLength = 240; fDesc.autocomplete = "off"; fDesc.placeholder = "Thanks for supporting what I build!";
    var fReturn = el("input"); fReturn.type = "text"; fReturn.inputMode = "url"; fReturn.id = "pl-return"; fReturn.maxLength = 512; fReturn.autocomplete = "off"; fReturn.spellcheck = false; fReturn.placeholder = "yoursite.com/thanks";
    var fNoteWrap = el("label", "", "ack"); var fNote = el("input"); fNote.type = "checkbox"; fNote.id = "pl-note"; fNote.checked = (initKind === "store");
    fNoteWrap.appendChild(fNote); fNoteWrap.appendChild(el("span", "Allow visitors to include an optional short note"));

    var tplBtns = {};
    var onFixedChanged = null;
    var more = null;
    var storeOpts = null;
    var fAllowQty = null;
    var fStock = null;
    var fEnableDrop = null;
    var fOpens = null;
    var fCloses = null;
    var fWaitlist = null;
    var fEnableQ = null;
    var fQEd = null;
    var fQToggle = null;
    var fDropToggle = null;
    var createStoreSnapshot = null;
    var fPhoto = null;
    var fShowDir = null;
    var fHideSold = null;
    var fSort = null;
    function isMoreOptsUntouched() {
      return !fDesc.value.trim() && !fReturn.value.trim() && !fNote.dataset.edited;
    }
    function isStoreOptsUntouched() {
      return (!fAllowQty || !fAllowQty.dataset.edited)
        && (!fStock || !fStock.value.trim())
        && (!fEnableDrop || !fEnableDrop.checked)
        && (!fOpens || !fOpens.value.trim())
        && (!fCloses || !fCloses.value.trim())
        && (!fWaitlist || !fWaitlist.checked)
        && (!fEnableQ || !fEnableQ.checked)
        && (!fQEd || !fQEd.hasAny())
        && (!fPhoto || !(fPhoto.files && fPhoto.files.length))
        && (!fShowDir || fShowDir.checked)
        && (!fHideSold || !fHideSold.checked)
        && (!fSort || fSort.value === "0");
    }
    var kindNote = el("div", "", "muted");
    kindNote.id = "pl-kind-note";
    if (LAST_PHONE && LAST_PHONE.state === "on") {
      kindNote.textContent = "Early testing \u2014 every paid one-page store order alerts your phone and shows up in Orders to fulfill on this tab.";
    } else if (LAST_PHONE && LAST_PHONE.state !== "on") {
      kindNote.appendChild(el("span", "Early testing \u2014 every paid one-page store order shows up in Orders to fulfill on this tab. Turn on Phone alerts on the Alerts tab to get notified on your phone. "));
      kindNote.appendChild(button("Open Alerts", function () { show("alerts"); }, "small"));
    } else {
      kindNote.textContent = "Early testing \u2014 every paid one-page store order shows up in Orders to fulfill on this tab (and alerts your phone when Phone alerts are on).";
    }
    var tplBox = el("div"); tplBox.id = "pl-tpl-box";
    var presetsBox = el("div"); presetsBox.id = "pl-presets-box";
    var kindPicker = plBuildKindPicker(initKind, function (kind) {
      applyCreateKind(kind, false);
    });
    function applyCreateKind(kind, keepFields) {
      var prevKind = PL.createKind;
      PL.createKind = (kind === "store") ? "store" : "simple";
      var isStoreMode = PL.createKind === "store";
      var kb = kindPicker._btns;
      Object.keys(kb).forEach(function (k) {
        var on = k === PL.createKind;
        kb[k].classList.toggle("on", on);
        kb[k].setAttribute("aria-pressed", on ? "true" : "false");
      });
      kindNote.classList.toggle("hidden", !isStoreMode);
      tplBox.classList.toggle("hidden", isStoreMode);
      presetsBox.classList.toggle("hidden", isStoreMode);
      shippingBox.classList.toggle("hidden", !isStoreMode);
      fCustomWrap.classList.toggle("hidden", isStoreMode);
      fFixedLabel.textContent = isStoreMode ? "Price per item" : "Fixed price (optional)";
      fFixedHint.textContent = isStoreMode
        ? "Fixed price per unit sold."
        : "Leave blank to let visitors pick a button or enter their own amount.";
      fFixed.placeholder = isStoreMode ? plFixedPlaceholder(fCur.value) : "Leave blank for tips & donations";
      fShip.placeholder = "Leave blank for none (e.g. " + plShippingPlaceholder(fCur.value) + ")";
      fTitle.placeholder = isStoreMode ? "Signed poster" : "Buy me a coffee";
      fSlug.placeholder = isStoreMode ? "signed-poster" : "coffee";
      fDesc.placeholder = isStoreMode ? "Limited run \u2014 ships in 3 days" : "Thanks for supporting what I build!";
      if (!keepFields) {
        var hadTpl = !!PL.tpl;
        PL.tpl = null;
        Object.keys(tplBtns).forEach(function (k) {
          tplBtns[k].classList.remove("on");
          tplBtns[k].setAttribute("aria-pressed", "false");
        });
        if (hadTpl) {
          if (!fTitle.dataset.edited) fTitle.value = "";
          if (fSlug.dataset.fromTpl === "1") {
            fSlug.value = fTitle.value ? plSlugify(fTitle.value) : "";
            fSlug.dataset.edited = "";
            fSlug.dataset.fromTpl = "";
            updateSlugPreview();
          }
        }
        if (!isStoreMode && prevKind === "store") {
          var hasStoreOnly = (fEnableDrop && fEnableDrop.checked)
            || (fOpens && fOpens.value.trim() !== "")
            || (fWaitlist && fWaitlist.checked)
            || (fEnableQ && fEnableQ.checked)
            || (fQEd && fQEd.hasAny())
            || (fStock && fStock.value.trim() !== "")
            || (fAllowQty && fAllowQty.checked);
          if (hasStoreOnly) {
            createStoreSnapshot = {
              enableDrop: !!(fEnableDrop && fEnableDrop.checked),
              opensVal: fOpens ? fOpens.value : "",
              waitlist: !!(fWaitlist && fWaitlist.checked),
              enableQ: !!(fEnableQ && fEnableQ.checked),
              questions: fQEd ? fQEd.snapshot() : [],
              stock: fStock ? fStock.value : "",
              allowQty: !!(fAllowQty && fAllowQty.checked),
              allowQtyEdited: (fAllowQty && fAllowQty.dataset.edited) || ""
            };
          }
          if (fEnableDrop) fEnableDrop.checked = false;
          if (fOpens) fOpens.value = "";
          if (fDropToggle && fDropToggle.body) fDropToggle.body.classList.add("hidden");
          if (fWaitlist) fWaitlist.checked = false;
          if (fEnableQ) fEnableQ.checked = false;
          if (fQToggle && fQToggle.body) fQToggle.body.classList.add("hidden");
          if (fQEd) fQEd.clearAll();
          if (fStock) fStock.value = "";
          if (fAllowQty) { fAllowQty.checked = false; fAllowQty.dataset.edited = ""; }
        } else if (isStoreMode && prevKind === "simple" && createStoreSnapshot) {
          if (fEnableDrop) fEnableDrop.checked = createStoreSnapshot.enableDrop;
          if (fOpens) fOpens.value = createStoreSnapshot.opensVal;
          if (fDropToggle && fDropToggle.body) fDropToggle.body.classList.toggle("hidden", !createStoreSnapshot.enableDrop);
          if (fWaitlist) fWaitlist.checked = createStoreSnapshot.waitlist;
          if (fEnableQ) fEnableQ.checked = createStoreSnapshot.enableQ;
          if (fQToggle && fQToggle.body) fQToggle.body.classList.toggle("hidden", !createStoreSnapshot.enableQ);
          if (fQEd) fQEd.restore(createStoreSnapshot.questions);
          if (fStock) fStock.value = createStoreSnapshot.stock;
          if (fAllowQty) {
            fAllowQty.checked = createStoreSnapshot.allowQty;
            fAllowQty.dataset.edited = createStoreSnapshot.allowQtyEdited;
          }
          createStoreSnapshot = null;
        } else if (fAllowQty && !fAllowQty.dataset.edited) {
          fAllowQty.checked = isStoreMode;
        }
        if (!fNote.dataset.edited) fNote.checked = isStoreMode;
        fReqContact.checked = isStoreMode;
        fCustom.checked = !isStoreMode;
        if (!isStoreMode && !fFixed.dataset.edited) fFixed.value = "";
        if (!isStoreMode && !fShip.dataset.edited) fShip.value = "";
        if (!isStoreMode && !fShipNote.dataset.edited) fShipNote.value = "";
        if (isStoreMode && !fPresets.dataset.edited) fPresets.value = "";
        if (onFixedChanged) onFixedChanged();
      }
      if (more) {
        if (isStoreMode) {
          more.open = true;
        } else if (!keepFields && isMoreOptsUntouched()) {
          more.open = false;
        }
      }
      if (storeOpts) {
        if (isStoreMode) {
          storeOpts.open = true;
        } else if (!keepFields && isStoreOptsUntouched()) {
          storeOpts.open = false;
        }
      }
    }
    f.appendChild(kindPicker);
    f.appendChild(kindNote);

    function updateSlugPreview() {
      var slug = fSlug.value.trim() || "your-name";
      fSlugHint.textContent = "Visitors open " + PL.base + "/pay/" + slug;
    }
    fTitle.addEventListener("input", function () {
      fTitle.dataset.edited = fTitle.value.trim() ? "1" : "";
      if (!fSlug.dataset.edited) { fSlug.value = plSlugify(fTitle.value); updateSlugPreview(); }
    });
    fSlug.addEventListener("input", function () {
      fSlug.dataset.edited = fSlug.value ? "1" : "";
      fSlug.dataset.fromTpl = "";
      updateSlugPreview();
    });
    fNote.addEventListener("change", function () { fNote.dataset.edited = "1"; });
    fPresets.addEventListener("input", function () { fPresets.dataset.edited = fPresets.value.trim() ? "1" : ""; });
    fFixed.addEventListener("input", function () { fFixed.dataset.edited = fFixed.value.trim() ? "1" : ""; });
    fShip.addEventListener("input", function () { fShip.dataset.edited = fShip.value.trim() ? "1" : ""; });
    fShipNote.addEventListener("input", function () { fShipNote.dataset.edited = fShipNote.value.trim() ? "1" : ""; });
    fCur.addEventListener("change", function () {
      fPresets.placeholder = plPresetsPlaceholder(fCur.value);
      if (PL.createKind === "store") fFixed.placeholder = plFixedPlaceholder(fCur.value);
      fShip.placeholder = "Leave blank for none (e.g. " + plShippingPlaceholder(fCur.value) + ")";
      if (PL.tpl && !fPresets.dataset.edited && !fFixed.dataset.edited) {
        var amts = plTemplateAmounts(PL.tpl, fCur.value);
        fPresets.value = amts.presets;
        fFixed.value = amts.fixed;
      }
    });

    tplBox.appendChild(el("p", "Quick-fill starter (optional):", "muted"));
    var tplGrid = el("div", "", "pl-tpls");
    function applyTemplate(tpl) {
      PL.tpl = tpl.id;
      var tplKind = tpl.kind || "simple";
      applyCreateKind(tplKind, true);
      if (tplKind === "simple" && more && isMoreOptsUntouched()) {
        more.open = false;
      }
      if (tplKind === "simple" && storeOpts && isStoreOptsUntouched()) {
        storeOpts.open = false;
      }
      Object.keys(tplBtns).forEach(function (k) {
        var on = k === tpl.id;
        tplBtns[k].classList.toggle("on", on);
        tplBtns[k].setAttribute("aria-pressed", on ? "true" : "false");
      });
      var amts = plTemplateAmounts(tpl.id, fCur.value);
      fTitle.value = tpl.title;
      fTitle.dataset.edited = "";
      fSlug.value = tpl.slug;
      fSlug.dataset.edited = tpl.slug ? "1" : "";
      fSlug.dataset.fromTpl = tpl.slug ? "1" : "";
      fFixed.value = amts.fixed;
      fPresets.value = amts.presets;
      fPresets.placeholder = plPresetsPlaceholder(fCur.value);
      fFixed.dataset.edited = "";
      fPresets.dataset.edited = "";
      fCustom.checked = tpl.custom;
      fNote.checked = tpl.note;
      fNote.dataset.edited = "";
      fReqContact.checked = (tpl.kind === "store");
      if (fAllowQty) {
        fAllowQty.checked = (tpl.kind === "store");
        fAllowQty.dataset.edited = "";
      }
      updateSlugPreview();
    }
    PL_TEMPLATES.forEach(function (tpl) {
      var isOn = PL.tpl === tpl.id;
      var b = el("button", "", "pl-tpl" + (isOn ? " on" : ""));
      b.type = "button"; b.setAttribute("data-tpl", tpl.id);
      b.setAttribute("aria-pressed", isOn ? "true" : "false");
      b.appendChild(el("strong", tpl.name));
      b.appendChild(el("span", tpl.desc));
      b.addEventListener("click", function () { applyTemplate(tpl); });
      tplBtns[tpl.id] = b;
      tplGrid.appendChild(b);
    });
    tplBox.appendChild(tplGrid);
    f.appendChild(tplBox);

    [
      ["Page title", fTitle, "Shown at the top of the page."],
      ["Web address (/pay/...)", fSlug, fSlugHint],
      ["Currency", fCur, ""]
    ].forEach(function (item) {
      var l = el("label", item[0]); l.setAttribute("for", item[1].id); f.appendChild(l);
      f.appendChild(item[1]);
      if (item[2]) {
        if (typeof item[2] === "string") f.appendChild(el("div", item[2], "muted"));
        else f.appendChild(item[2]);
      }
    });
    var presetsLab = el("label", "Quick-pick buttons (optional)"); presetsLab.setAttribute("for", fPresets.id);
    presetsBox.appendChild(presetsLab);
    presetsBox.appendChild(fPresets);
    presetsBox.appendChild(el("div", "Preset tip or donation buttons visitors can tap (e.g. 3, 5, 10; ignored when a fixed price is set).", "muted"));
    f.appendChild(presetsBox);
    f.appendChild(fFixedLabel);
    f.appendChild(fFixed);
    f.appendChild(fFixedHint);
    f.appendChild(shippingBox);
    f.appendChild(fCustomWrap);
    f.appendChild(fReqContactWrap);
    f.appendChild(el("div", "Off by default for simple pay pages; turned on automatically when you pick One-page store so orders never get lost. Encrypted on this server and auto-deleted after 90 days.", "muted"));

    more = el("details", "", "more"); more.id = "pl-more";
    more.appendChild(el("summary", "More options (description, return page, visitor note)"));
    [
      ["Description (optional)", fDesc, "A short line shown to visitors on the payment page."],
      ["Return page after paying (optional)", fReturn, "Where visitors go after paying (after a 6-second pause). Leave blank to return them to this pay page."]
    ].forEach(function (item) {
      var l = el("label", item[0]); l.setAttribute("for", item[1].id); more.appendChild(l);
      more.appendChild(item[1]);
      if (item[2]) more.appendChild(el("div", item[2], "muted"));
    });
    more.appendChild(fNoteWrap);
    f.appendChild(more);

    storeOpts = el("details", "", "more"); storeOpts.id = "pl-store-opts";
    storeOpts.appendChild(el("summary", "One-page store options (photos, questions, drops & waitlist, stock, catalog)"));

    fPhoto = document.createElement("input");
    fPhoto.type = "file"; fPhoto.id = "pl-photo"; fPhoto.multiple = true; fPhoto.accept = "image/png,image/jpeg,image/webp";
    var fPhotoDefaultHint = "Select up to 5 PNG, JPEG or WebP pictures (first photo is the cover; larger ones are shrunk automatically under 250 KB).";
    var fPhotoHint = el("div", fPhotoDefaultHint, "muted");
    var fPhotoClearBtn = button("Clear file", function () {
      fPhoto.value = "";
      fPhotoClearBtn.classList.add("hidden");
      fPhotoHint.textContent = fPhotoDefaultHint;
    }, "small hidden");
    fPhotoClearBtn.id = "pl-photo-clear";
    fPhoto.addEventListener("change", function () {
      var n = (fPhoto.files && fPhoto.files.length) || 0;
      fPhotoClearBtn.classList.toggle("hidden", !n);
      if (n > MAX_PAY_LINK_PHOTOS) {
        fPhotoHint.textContent = "Selected " + n + " files — please choose at most 5 photos.";
      } else if (n > 1) {
        fPhotoHint.textContent = n + " photos selected (first photo is the cover; each auto-shrunk under 250 KB).";
      } else {
        fPhotoHint.textContent = fPhotoDefaultHint;
      }
    });
    var fAllowQtyWrap = el("label", "", "ack");
    fAllowQty = el("input"); fAllowQty.type = "checkbox"; fAllowQty.id = "pl-allow-qty"; fAllowQty.checked = (initKind === "store");
    fAllowQtyWrap.appendChild(fAllowQty);
    fAllowQtyWrap.appendChild(el("span", "Allow quantity selection (fixed-price items only)"));
    var fMaxQty = el("input"); fMaxQty.type = "number"; fMaxQty.id = "pl-max-qty"; fMaxQty.min = "1"; fMaxQty.max = "50"; fMaxQty.step = "1"; fMaxQty.value = "10";
    fStock = el("input"); fStock.type = "number"; fStock.id = "pl-stock-limit"; fStock.min = "1"; fStock.max = "1000000"; fStock.step = "1"; fStock.placeholder = "Unlimited";
    fOpens = el("input"); fOpens.type = "datetime-local"; fOpens.id = "pl-opens-at";
    fCloses = el("input"); fCloses.type = "datetime-local"; fCloses.id = "pl-closes-at";
    fQToggle = plBuildOptionalToggle({
      checked: false,
      id: "pl-enable-questions",
      bodyId: "pl-questions-panel",
      label: "Ask custom checkout questions (optional)",
      subtitle: "Off by default. Ask buyers for extra details before paying \u2014 like T-shirt size, engraving text, attendee name, or local pickup day (up to 5 questions).",
      withBody: true
    });
    fEnableQ = fQToggle.chk;
    fQEd = plBuildQuestionsEditor([], "create");
    fQToggle.body.appendChild(fQEd.el);
    fEnableQ.addEventListener("change", function () {
      if (fEnableQ.checked && !fQEd.hasAny()) fQEd.ensureOneRow();
      fQToggle.body.classList.toggle("hidden", !fEnableQ.checked);
    });

    fDropToggle = plBuildOptionalToggle({
      checked: false,
      id: "pl-enable-drop",
      bodyId: "pl-drop-panel",
      label: "Schedule a timed drop (optional)",
      subtitle: "Off by default. Hold sales until a future date and time (great for limited drops or event tickets) \u2014 visitors see a countdown until it opens.",
      withBody: true
    });
    fEnableDrop = fDropToggle.chk;
    var fOpensLbl = el("label", "Opens at"); fOpensLbl.setAttribute("for", "pl-opens-at");
    fDropToggle.body.appendChild(fOpensLbl);
    fDropToggle.body.appendChild(fOpens);
    fDropToggle.body.appendChild(el("div", "Before this date and time, buyers see a countdown instead of the Pay button. Uses your device\u2019s local time.", "muted"));
    fEnableDrop.addEventListener("change", function () {
      fDropToggle.body.classList.toggle("hidden", !fEnableDrop.checked);
    });

    var fWaitlistToggle = plBuildOptionalToggle({
      checked: false,
      id: "pl-allow-waitlist",
      label: "Allow waitlist signup (optional)",
      subtitle: "Off by default. Lets visitors leave an email, Nostr npub, or X @handle when this item is sold out or before a scheduled drop opens.",
      withBody: false
    });
    fWaitlist = fWaitlistToggle.chk;

    var fShowDirWrap = el("label", "", "ack");
    fShowDir = el("input"); fShowDir.type = "checkbox"; fShowDir.id = "pl-show-dir"; fShowDir.checked = true;
    fShowDirWrap.appendChild(fShowDir);
    fShowDirWrap.appendChild(el("span", "Show this item on my /pay storefront"));
    var fHideSoldWrap = el("label", "", "ack");
    fHideSold = el("input"); fHideSold.type = "checkbox"; fHideSold.id = "pl-hide-sold"; fHideSold.checked = false;
    fHideSoldWrap.appendChild(fHideSold);
    fHideSoldWrap.appendChild(el("span", "Hide from /pay automatically when sold out"));
    fSort = el("input"); fSort.type = "number"; fSort.id = "pl-sort-order"; fSort.min = "-10000"; fSort.max = "10000"; fSort.step = "1"; fSort.value = "0";

    function syncQtyControls() {
      var isStoreMode = (PL.createKind === "store");
      var hasFixed = fFixed.value.trim() !== "";
      var qtyAvailable = isStoreMode || hasFixed;
      fAllowQty.disabled = !qtyAvailable;
      if (!qtyAvailable) fAllowQty.checked = false;
      fMaxQty.disabled = !qtyAvailable || !fAllowQty.checked;
    }
    onFixedChanged = syncQtyControls;
    fFixed.addEventListener("input", syncQtyControls);
    fAllowQty.addEventListener("change", function () {
      fAllowQty.dataset.edited = "1";
      syncQtyControls();
    });

    var pLab = el("label", "Item photos (optional, up to 5)"); pLab.setAttribute("for", "pl-photo");
    storeOpts.appendChild(pLab);
    var fPhotoRow = el("div", "", "pl-photo-row");
    fPhotoRow.appendChild(fPhoto);
    fPhotoRow.appendChild(fPhotoClearBtn);
    storeOpts.appendChild(fPhotoRow);
    storeOpts.appendChild(fPhotoHint);
    storeOpts.appendChild(fQToggle.group);
    storeOpts.appendChild(fDropToggle.group);
    storeOpts.appendChild(fWaitlistToggle.group);
    storeOpts.appendChild(fAllowQtyWrap);
    [
      ["Max quantity per order (1–50)", fMaxQty, "Only used when quantity selection is turned on."],
      ["Stock limit (optional)", fStock, "Leave blank for unlimited. Automatically stops new checkouts once sold out."],
      ["Close date (optional)", fCloses, "Automatically stops new checkouts at this date and time (uses your device\u2019s local time)."],
      ["Catalog sort order", fSort, "Lower numbers appear first on /pay (0 is default)."]
    ].forEach(function (item) {
      var l = el("label", item[0]); l.setAttribute("for", item[1].id); storeOpts.appendChild(l);
      storeOpts.appendChild(item[1]);
      if (item[2]) storeOpts.appendChild(el("div", item[2], "muted"));
    });
    storeOpts.appendChild(fShowDirWrap);
    storeOpts.appendChild(fHideSoldWrap);
    f.appendChild(storeOpts);

    var formMsg = el("p", "", "msg hidden"); formMsg.id = "pl-form-msg"; f.appendChild(formMsg);

    var cb = el("div", "", "btns");
    cb.appendChild(button("Create pay page", function (btn) {
      var isStoreSubmit = (PL.createKind === "store");
      var fixedStr = fFixed.value.trim() || null;
      if (isStoreSubmit && !fixedStr) {
        say("pl-form-msg", "Enter a fixed price per item.", true);
        return;
      }
      var stockVal = isStoreSubmit ? plParseStrictInt(fStock, true, null, 1, 1000000) : null;
      if (typeof stockVal === "number" && isNaN(stockVal)) {
        say("pl-form-msg", "Stock limit must be a whole number between 1 and 1,000,000 (or blank for unlimited).", true);
        return;
      }
      var maxQtyVal = 10;
      if (isStoreSubmit && fixedStr && fAllowQty.checked) {
        maxQtyVal = plParseStrictInt(fMaxQty, false, 10, 1, 50);
        if (isNaN(maxQtyVal)) {
          say("pl-form-msg", "Max quantity per order must be a whole number between 1 and 50.", true);
          return;
        }
      }
      var sortVal = plParseStrictInt(fSort, true, 0, -10000, 10000);
      if (isNaN(sortVal)) {
        say("pl-form-msg", "Catalog sort order must be a whole number between -10,000 and 10,000.", true);
        return;
      }
      var nowCheck = Math.floor(Date.now() / 1000);
      var opensVal = null;
      if (isStoreSubmit && fEnableDrop.checked) {
        opensVal = plParseCloseInput(fOpens);
        if (typeof opensVal === "number" && isNaN(opensVal)) {
          say("pl-form-msg", "Enter a valid open date and time, or turn off Schedule a timed drop.", true);
          return;
        }
        if (opensVal === null) {
          say("pl-form-msg", "Pick a future date and time for your scheduled drop, or turn off Schedule a timed drop.", true);
          return;
        }
        if (opensVal <= nowCheck) {
          say("pl-form-msg", "Open date is in the past. Pick a future date and time, or turn off Schedule a timed drop.", true);
          return;
        }
      }
      var closesVal = plParseCloseInput(fCloses);
      if (typeof closesVal === "number" && isNaN(closesVal)) {
        say("pl-form-msg", "Enter a valid close date and time, or leave it blank.", true);
        return;
      }
      if (closesVal !== null && closesVal <= nowCheck) {
        say("pl-form-msg", "Close date is in the past. Pick a future date and time, or leave it blank.", true);
        return;
      }
      if (opensVal !== null && closesVal !== null && closesVal <= opensVal) {
        say("pl-form-msg", "Close date must be after the open date.", true);
        return;
      }
      var qRes = (isStoreSubmit && fEnableQ.checked) ? fQEd.read() : { ok: true, questions: [] };
      if (!qRes.ok) {
        say("pl-form-msg", qRes.error, true);
        return;
      }
      var photoFiles = fPhoto.files ? Array.prototype.slice.call(fPhoto.files) : [];
      if (photoFiles.length > MAX_PAY_LINK_PHOTOS) {
        say("pl-form-msg", "You can upload up to 5 photos per item.", true);
        return;
      }

      btn.disabled = true;
      var presets = isStoreSubmit
        ? []
        : fPresets.value.split(",").map(function (s) { return s.trim(); }).filter(Boolean);
      var body = {
        kind: PL.createKind || "simple",
        title: fTitle.value,
        slug: fSlug.value,
        description: fDesc.value,
        currency: fCur.value,
        fixed_amount: fixedStr,
        shipping_amount: isStoreSubmit ? (fShip.value.trim() || null) : null,
        shipping_note: isStoreSubmit ? (fShipNote.value.trim() || null) : null,
        presets: presets,
        allow_custom: isStoreSubmit ? false : fCustom.checked,
        allow_note: fNote.checked,
        return_url: fReturn.value.trim() || null,
        allow_quantity: isStoreSubmit ? !!(fixedStr && fAllowQty.checked) : false,
        max_quantity: maxQtyVal,
        stock_limit: stockVal,
        opens_at: opensVal,
        closes_at: closesVal,
        allow_waitlist: isStoreSubmit ? fWaitlist.checked : false,
        custom_questions: qRes.questions,
        show_in_directory: fShowDir.checked,
        hide_when_sold_out: fHideSold.checked,
        sort_order: sortVal,
        require_contact: fReqContact.checked
      };
      var prepPhotos = photoFiles.length
        ? (function () {
            if (photoFiles.some(function (pf) { return pf.size > MAX_PAY_LINK_IMAGE_BYTES; })) {
              say("pl-form-msg", "Shrinking picture\u2026");
            }
            return Promise.all(photoFiles.map(function (pf) { return shrinkPayLinkPhoto(pf); })).catch(function (err) {
              fPhoto.value = "";
              fPhotoClearBtn.classList.add("hidden");
              fPhotoHint.textContent = fPhotoDefaultHint;
              throw err;
            });
          })()
        : Promise.resolve([]);
      prepPhotos
        .then(function (shrunkBodies) {
          return api("POST", "/api/v1/admin/pay-links", body)
            .then(function (created) {
              if (photoFiles.length && created && created.id) {
                var uChain = Promise.resolve();
                photoFiles.forEach(function (pf, idx) {
                  uChain = uChain.then(function () {
                    return plUploadImage(created.id, pf, shrunkBodies[idx], idx === 0 ? "" : "?mode=append");
                  });
                });
                return uChain
                  .then(function () { return { photoErr: null }; })
                  .catch(function (err) {
                    if (err && err.status === 401) throw err;
                    return { photoErr: err.message };
                  });
              }
              return { photoErr: null };
            });
        })
        .then(function (res) {
          PL.creating = false; PL.tpl = null; PL.createKind = "simple";
          if (res && res.photoErr) {
            PL.msg = "Pay page created, but photo was not saved: " + res.photoErr + " Use Edit / Restock to try again.";
            PL.msgErr = true;
          } else {
            PL.msg = "Pay page created."; PL.msgErr = false;
            celebrate("cool", "Pay Page live!", "Looking sharp — share your new link anywhere.");
          }
          return loadPayLinks(true);
        })
        .catch(function (e) { say("pl-form-msg", e.message, true); })
        .then(function () { btn.disabled = false; });
    }, "primary"));
    cb.appendChild(button("Cancel", function () {
      PL.creating = false; PL.tpl = null; PL.createKind = "simple";
      renderPayLinks();
    }));
    f.appendChild(cb);
    box.appendChild(f);

    applyCreateKind(initKind, true);
    if (PL.tpl) {
      var picked = PL_TEMPLATES.filter(function (t) { return t.id === PL.tpl; })[0];
      if (picked) applyTemplate(picked);
    }
    syncQtyControls();
    Object.keys(tplBtns).forEach(function (k) {
      tplBtns[k].addEventListener("click", syncQtyControls);
    });
  }

  // 3. Store item orders waiting to be fulfilled (hidden for simple tip-jar users).
  var ordersWrap = el("div");
  ordersWrap.id = "pl-orders-wrap";
  box.appendChild(ordersWrap);
  renderPayLinksOrders();

  // 4. Your live Pay Pages — front and center!
  var listWrap = el("div");
  listWrap.id = "pl-list-wrap";
  box.appendChild(listWrap);
  renderPayLinksList();
  flushPendingScroll();
}

// Settings, Use your own address (in testing; docs/OWN_DOMAIN.md). Every check and
// decision is made by the server; this only shows the steps and their results.
var OD = { st: null, poll: null, typed: "" };
var OD_BUSY = ["serve_requested", "main_requested", "back_requested", "retire_requested"];
function odStopPoll() { if (OD.poll) { clearInterval(OD.poll); OD.poll = null; } }
function loadAddress() {
  return api("GET", "/api/v1/admin/address").then(function (st) {
    OD.st = st; renderAddress(st);
    odStopPoll();
    if (OD_BUSY.indexOf(st.step) >= 0) OD.poll = setInterval(function () {
      if ($("v-set").classList.contains("hidden")) { odStopPoll(); return; }
      api("GET", "/api/v1/admin/address").then(function (x) {
        if (x.step !== OD.st.step) { odStopPoll(); OD.st = x; renderAddress(x); }
      }).catch(function () {});
    }, 5000);
  }).catch(function () { delete FRESH.address; });
}
function odCopyRow(box, label, value, noCopy) {
  var r = el("div", "", "odrow");
  r.appendChild(el("span", label, "odk"));
  r.appendChild(el("code", value || "—", "odv"));
  if (value && !noCopy) r.appendChild(button("Copy", function (b) {
    if (navigator.clipboard) navigator.clipboard.writeText(value).then(function () { b.textContent = "Copied"; });
  }, "small"));
  box.appendChild(r);
}
function odPost(path, body, msgId, btn, then) {
  if (btn) btn.disabled = true;
  return api("POST", path, body || {}).then(function (r) {
    if (r && r.words) say(msgId, r.words, r.finding && r.finding.result !== "ready");
    return then ? then(r) : loadAddress();
  }).catch(function (e) { say(msgId, e.message, true); }).then(function () { if (btn) btn.disabled = false; });
}
function renderAddress(st) {
  var box = $("od-set"); clear(box);
  var msgId = "od-msg";
  if (!st.enabled) {
    box.appendChild(el("p", "When you are comfortable with EBP, you can move from the free sslip.io address to your own domain, like pay.myshop.com. Your current address keeps working as a backup until the new one has worked for weeks. Domains are a common place for things to go wrong, so get your shop running first.", "muted"));
    var b0 = el("div", "", "btns");
    b0.appendChild(button("Turn this on", function (b) { odPost("/api/v1/admin/address/enabled", { enabled: true }, msgId, b); }, "primary"));
    box.appendChild(b0);
  } else {
    var cur = el("p", "", "muted");
    cur.textContent = "Main address: " + (st.main || "—") + (st.backups && st.backups.length ? ". Backup: " + st.backups.join(", ") + "." : ".");
    box.appendChild(cur);
    if (!st.helper_installed) {
      if (st.update_helper_installed) {
        box.appendChild(el("p", "Update your server from Home → Update once to turn on one-tap domain changes from your browser. You can still check your domain name below.", "msg warn"));
        var goUpd = el("div", "", "btns");
        goUpd.appendChild(button("Go to Home → Update", function () { show("home"); }, "primary"));
        box.appendChild(goUpd);
      } else {
        box.appendChild(el("p", "Automatic address switching is not active on this server. You can still check your domain name below; see docs/OWN_DOMAIN.md for manual servers.", "msg warn"));
      }
    }
    var step = st.step;
    if (step === "idle" || step === "checked") odStart(box, st, msgId);
    else if (OD_BUSY.indexOf(step) >= 0) box.appendChild(el("p", step === "serve_requested" ? "Setting up " + st.name + " next to your current address. Getting the padlock certificate usually takes under a minute…" : "Switching… this page updates by itself.", "msg"));
    else if (step === "serving") odServing(box, st, msgId);
    else if (step === "main") odMain(box, st, msgId);
    else if (step === "retired") box.appendChild(el("p", "Done. Your server uses only https://" + st.name + ". The free sslip.io address was given up.", "msg ok"));
  }
  var m = el("p", "", "msg hidden"); m.id = msgId; box.appendChild(m);
  if (st.enabled) box.appendChild(odHelpBox());
}
function odHelpBox() {
  var d = el("details", "", "more");
  d.id = "od-help";
  d.appendChild(el("summary", "Further help needed (troubleshooting & FAQ)"));
  var items = [
    ["Check says \"Not there yet\"", "DNS changes usually take 1–5 minutes to show up, and a brand-new domain can take up to 24 hours. Double-check that you saved the record at your DNS provider, wait a few minutes, and press Check again."],
    ["Check says \"Goes through Cloudflare's proxy\"", "In Cloudflare → DNS → Records, edit your A record and turn the orange cloud OFF so it says DNS only. EBP fetches its own HTTPS padlock certificate directly, and a proxy gets in the way."],
    ["Check says \"Points somewhere else\" or mentions an IPv6 (AAAA) record", "Make sure your A record's IPv4 address matches the exact server IP shown above (with no extra spaces). Also check for any AAAA (IPv6) record on the same name pointing to another server and delete it."],
    ["What do I type in the Name / Host box?", "For pay.myshop.com, type just pay (most DNS providers add .myshop.com automatically). For a bare root domain like myshop.com with no prefix, type @. Never include https:// or a trailing slash."],
    ["Padlock certificate (HTTPS) won't appear", "If your domain has CAA records, make sure one allows letsencrypt.org. Also check that no proxy, firewall, or CDN is sitting in front of ports 80 and 443 on your server."],
    ["Will my shop, old links, or passkeys break?", "Your old sslip.io address stays active as a backup (for 30 days by default), so old links keep working and you can switch back in one tap. After switching, update Server address on your WooCommerce site (WordPress → WooCommerce → Settings → Payments → Bitcoin) to your new https:// address. Passkeys only work on the address where you created them: sign in on your payment server at the new address with your 6-digit authenticator app code (or a backup code), then add a new passkey under Settings → Two-step sign-in."],
    ["Should I move my whole domain to Cloudflare?", "No. If your domain is at GoDaddy, Namecheap, or another provider, just add the single A record there. Moving your whole domain's DNS can accidentally break your website or email."],
    ["Tip for DigitalOcean: keep your server's IP", "In DigitalOcean → Networking → Reserved IPs, you can reserve your server's IP address so rebuilding your server later never changes the IP your DNS points to."]
  ];
  items.forEach(function (pair) {
    var p = el("p", "", "muted");
    p.appendChild(el("strong", pair[0] + ": "));
    p.appendChild(document.createTextNode(pair[1]));
    d.appendChild(p);
  });
  return d;
}
// Keep in step with `TWO_LABEL_SUFFIXES` in src/own_domain.rs so the screen's
// Name hint matches the server for domains like pay.myshop.co.uk.
var OD_TWO_LABEL_SUFFIXES = {
  "co.uk": 1, "org.uk": 1, "ac.uk": 1, "gov.uk": 1, "me.uk": 1, "net.uk": 1,
  "com.au": 1, "net.au": 1, "org.au": 1, "co.nz": 1, "co.jp": 1, "ne.jp": 1,
  "or.jp": 1, "com.br": 1, "com.mx": 1, "co.za": 1, "co.in": 1, "com.sg": 1,
  "com.hk": 1, "co.kr": 1, "com.tw": 1, "com.tr": 1, "com.ar": 1, "co.il": 1,
  "com.pl": 1, "com.ua": 1, "com.cn": 1, "co.id": 1, "com.my": 1, "com.ph": 1,
  "com.vn": 1, "com.co": 1, "com.pe": 1, "com.ng": 1, "co.ke": 1
};
function odDnsRecordName(raw) {
  var v = String(raw || "").trim().toLowerCase();
  v = v.replace(/^https?:\/\//, "").replace(/[/?#].*$/, "").replace(/\.+$/, "");
  if (!v) return "pay";
  var parts = v.split(".").filter(Boolean);
  if (parts.length === 1) return parts[0];
  var zone = parts.slice(-2).join(".");
  var zoneLen = OD_TWO_LABEL_SUFFIXES[zone] ? 3 : 2;
  if (parts.length <= zoneLen) return "@";
  return parts.slice(0, -zoneLen).join(".");
}
function odStart(box, st, msgId) {
  box.appendChild(el("h3", "1. Choose the name"));
  box.appendChild(el("p", "Use a name under a domain you own. Easiest: pay. in front of your shop's domain.", "muted"));
  var inp = el("input"); inp.id = "od-name"; inp.type = "text"; inp.autocomplete = "off"; inp.spellcheck = false;
  inp.placeholder = "pay.myshop.com"; inp.value = OD.typed || st.name || st.suggestion || "";
  inp.addEventListener("input", function () { OD.typed = inp.value; });
  box.appendChild(inp);
  box.appendChild(el("h3", "2. Add one record where your domain's DNS is"));
  var rec = el("div", "", "odrec");
  var label = function () { return odDnsRecordName(inp.value); };
  odCopyRow(rec, "Type", "A");
  var nameRow = el("div"); rec.appendChild(nameRow);
  var drawName = function () { clear(nameRow); odCopyRow(nameRow, "Name", label()); };
  drawName(); inp.addEventListener("input", drawName);
  odCopyRow(rec, "IPv4 address", st.server_ip);
  odCopyRow(rec, "Proxy status", "DNS only", true);
  odCopyRow(rec, "TTL", "Auto", true);
  box.appendChild(rec);
  if (!st.server_ip) box.appendChild(el("p", "Use this server's public IP address (your hosting provider shows it).", "muted"));
  var cf = el("details", "", "more"); cf.appendChild(el("summary", "Where to tap in Cloudflare"));
  var ol = el("ol");
  ["Open dash.cloudflare.com and pick your domain.", "Open DNS, then Records, then Add record.", "Type: A. Name: the name above. IPv4 address: the address above.", "Turn the orange cloud OFF so it says DNS only. This matters: EBP gets its own padlock certificate.", "Save. Then come back here and press Check."].forEach(function (t) { ol.appendChild(el("li", t)); });
  cf.appendChild(ol); box.appendChild(cf);
  var other = el("details", "", "more"); other.appendChild(el("summary", "Another DNS provider"));
  other.appendChild(el("p", "Add an A record with the name and address above. If there is a proxy or CDN switch, turn it off. Delete any AAAA (IPv6) record on that name that points elsewhere.", "muted"));
  box.appendChild(other);
  box.appendChild(el("h3", "3. Check"));
  box.appendChild(el("p", "Nothing changes on your server until the check passes and you press the next button.", "muted"));
  var b = el("div", "", "btns");
  b.appendChild(button("Check", function (btn) {
    odPost("/api/v1/admin/address/check", { name: inp.value }, msgId, btn, function (r) {
      return loadAddress().then(function () { if (r && r.words) say(msgId, r.words, r.finding.result !== "ready"); });
    });
  }, (st.step === "checked" && st.helper_installed) ? "" : "primary"));
  if (st.step === "checked" && st.helper_installed) b.appendChild(button("Serve " + st.name + " next to my current address", function (btn) {
    odPost("/api/v1/admin/address/serve", {}, msgId, btn);
  }, "primary"));
  box.appendChild(b);
}
function odServing(box, st, msgId) {
  var tryP = el("p", "", "msg ok");
  tryP.appendChild(document.createTextNode("Both addresses work now. Try it: open "));
  var adminUrl = "https://" + st.name + "/admin";
  if (/^[a-z0-9.-]+$/i.test(String(st.name || ""))) {
    var tryLink = el("a", adminUrl);
    tryLink.href = adminUrl; tryLink.target = "_blank"; tryLink.rel = "noopener noreferrer";
    tryP.appendChild(tryLink);
  } else {
    tryP.appendChild(document.createTextNode(adminUrl));
  }
  tryP.appendChild(document.createTextNode(" in a new tab."));
  box.appendChild(tryP);
  box.appendChild(el("h3", "4. Make it your main address"));
  box.appendChild(el("p", "New payment links and QR codes will use https://" + st.name + ". Links you already sent keep working.", "muted"));
  box.appendChild(el("p", "Passkeys you made on the old address only work there — they will stop working on https://" + st.name + ". You will need your 6-digit authenticator app code (or a backup code) to sign in on the new address. Check that you still have your authenticator app or backup codes before switching, then add a new passkey after signing in at https://" + st.name + ".", "msg warn"));
  var lab = el("label", "Code from your authenticator app (if two-step sign-in is on)"); lab.setAttribute("for", "od-code");
  var code = el("input"); code.type = "text"; code.id = "od-code"; code.inputMode = "numeric"; code.autocomplete = "off"; code.placeholder = "6 digits";
  box.appendChild(lab); box.appendChild(code);
  var b = el("div", "", "btns");
  b.appendChild(button("Make " + st.name + " my main address", function (btn) {
    var go = function () {
      odPost("/api/v1/admin/address/make-main", { code: code.value.trim() || null }, msgId, btn, function (r) {
        return loadAddress().then(function () { if (r && r.words) say(msgId, r.words, true); });
      });
    };
    if (passkeysOn) {
      askConfirm({
        title: "Check your authenticator app before switching",
        body: "Your current passkeys will stop working on https://" + st.name + ". Make sure you still have your 6-digit authenticator app (or backup codes) so you can sign in on the new address and add a new passkey there.",
        cancel: "Wait, let me check",
        ok: "Yes, I have my app code",
        danger: false
      }).then(function (yes) { if (yes) go(); });
    } else {
      go();
    }
  }, "primary"));
  b.appendChild(button("Stop and remove " + st.name, function (btn) { odPost("/api/v1/admin/address/cancel", {}, msgId, btn); }));
  box.appendChild(b);
}
function odMain(box, st, msgId) {
  var d = st.days_left || {};
  var good = !(st.failures > 0);
  box.appendChild(el("p", good
    ? "Your own address is your main address" + (d.watch > 0 ? ". Watching it for " + d.watch + " more day" + (d.watch === 1 ? "" : "s") + "." : " and has worked well.")
    : "Your own address had a problem: " + (st.last_problem || "a check failed") + ". Your backup still works, and is kept.", good ? "msg ok" : "msg warn"));
  if (st.backups && st.backups.length) box.appendChild(el("p", good
    ? "The free backup address (" + st.backups.join(", ") + ") is given up in " + d.backup + " day" + (d.backup === 1 ? "" : "s") + " if all stays well, so a free service is not held for nothing."
    : "The backup address is not given up while there are problems.", "muted"));
  if (st.shop_moved === false) box.appendChild(el("p", "Your shop still uses the old address. On your WooCommerce site (WordPress), open WooCommerce, Settings, Payments, Bitcoin, and change Server address to https://" + st.name + ". Then come back to your payment server, open the Connect tab, and press Send a test notification to confirm it works. The backup is kept until your shop uses the new address.", "msg warn"));
  var b = el("div", "", "btns");
  if (st.backups && st.backups.length && d.backup <= 3) b.appendChild(button("Keep the backup a little longer", function (btn) { odPost("/api/v1/admin/address/keep-backup", {}, msgId, btn); }));
  if (st.backups && st.backups.length) b.appendChild(button("Go back to the backup address", function (btn) {
    askConfirm({ title: "Go back to " + st.backups[0] + "?", body: "New links will use the backup address again. Your own address keeps working, and you can make it the main address again later.", cancel: "Keep my own address", ok: "Go back", danger: false })
      .then(function (yes) { if (yes) odPost("/api/v1/admin/address/go-back", {}, msgId, btn); });
  }));
  box.appendChild(b);
}

// Money that reached an invoice but was not counted (paid after its time ran out, paid
// twice, paid after it was cancelled, a top-up too late). It is in the wallet and listed
// under Alerts; the invoice says so too, so nothing on the server is unexplained.
var RAIL_NAME = { ark: "Ark", lightning: "Lightning", onchain: "regular Bitcoin" };
function invLate(r) {
  var late = (r.payments || []).filter(function (p) { return !p.counted; });
  if (!late.length) return null;
  var rails = [];
  late.forEach(function (p) { var n = RAIL_NAME[p.rail] || p.rail; if (rails.indexOf(n) < 0) rails.push(n); });
  var label = r.status === "cancelled" ? "Paid after cancelling" : (r.status === "paid" || r.status === "overpaid") ? "Paid again" : "Paid late";
  var what = r.status === "cancelled" ? "after it was cancelled" : (r.status === "paid" || r.status === "overpaid") ? "after it was already paid" : r.status === "underpaid" ? "too late to count" : "after its 24 hours ran out";
  return { label: label, sats: r.late_sats, line: Number(r.late_sats).toLocaleString("en-US") + " sats arrived by " + rails.join(" and ") + " " + what + ". It is in your wallet." };
}
function invPills(r) {
  var w = el("span", "", "pills"), late = invLate(r);
  w.appendChild(pill(r.status, INV_STATUS[r.status]));
  if (late) w.appendChild(pill("paid", late.label));
  return w;
}
// What happened to an invoice, oldest first.
function invStory(r) {
  var ev = [{ t: r.created_at, s: "Made" }];
  if (r.status === "cancelled") ev.push({ t: null, s: "Cancelled" });
  (r.payments || []).forEach(function (p) {
    var sats = Number(p.amount_sats).toLocaleString("en-US") + " sats", by = " by " + (RAIL_NAME[p.rail] || p.rail);
    ev.push({ t: p.detected_at, s: p.counted ? "Paid " + sats + by : sats + by + " arrived after it stopped taking payments" + (p.handled ? " (marked handled under Alerts)" : " (listed under Alerts)") });
  });
  var full = (r.payments || []).some(function (p) { return p.counted; }) && (r.status === "paid" || r.status === "overpaid");
  if (r.status === "expired" || (r.status !== "cancelled" && !full && Date.parse(r.expires_at) < Date.now())) ev.push({ t: r.expires_at, s: "Time to pay ran out" });
  ev.sort(function (a, b) { return (a.t ? Date.parse(a.t) : Date.parse(r.created_at) + 1) - (b.t ? Date.parse(b.t) : Date.parse(r.created_at) + 1); });
  var list = el("ol", "", "inv-story");
  ev.forEach(function (e) { var li = el("li"); li.appendChild(el("span", e.s)); if (e.t) li.appendChild(el("span", when(e.t), "pd")); list.appendChild(li); });
  return list;
}
function invAmountLabel(r) {
  var sats = Number(r.amount_sats).toLocaleString("en-US") + " sats";
  return r.fiat_amount ? r.fiat_currency + " " + r.fiat_amount + " (" + sats + ")" : sats;
}
// The money a customer reads: the sats first, then the currency, the way the rest of EBP shows
// an amount. An invoice made in a currency says exactly that amount ("EUR 1.00"). One made in
// sats says roughly what it is in the owner's currency ("about $0.66", "about €0.61") at today's
// price: the invoice itself stays fixed in sats. Empty when no price is known.
function invFiat(r) {
  if (r.fiat_amount) return r.fiat_currency + " " + r.fiat_amount;
  var n = Number(r.amount_sats), code = FIAT ? FIAT.code : "USD", prices = (INV.s && INV.s.prices) || {};
  var rate = Number(prices[code]) > 0 ? Number(prices[code]) : (FIAT ? FIAT.rate : ((INV.s && INV.s.usd_per_btc > 0) ? Number(INV.s.usd_per_btc) : USD));
  if (!(rate > 0) || !isFinite(n) || n <= 0) return "";
  return "about " + fiatOf(n, code, rate);
}
function invCustomerAmount(r) {
  var f = invFiat(r), sats = Number(r.amount_sats).toLocaleString("en-US") + " sats";
  return f ? sats + " (" + f + ")" : sats;
}
// "Tuesday, 24 November 2026 at 6:42 PM EST (11:42 PM UTC)", in this phone's time zone.
// The UTC time is added unless this phone already uses UTC.
function invInUtc() { try { return /^(Etc\/)?(UTC|GMT|Universal|Zulu)$/.test(Intl.DateTimeFormat().resolvedOptions().timeZone || ""); } catch (e) { return false; } }
function invUtc(iso) { return new Date(iso).toLocaleString("en-US", { timeZone: "UTC", hour: "numeric", minute: "2-digit" }) + " UTC"; }
function invLocal(iso, short) {
  return new Date(iso).toLocaleString(undefined, short
    ? { day: "numeric", month: "short", hour: "numeric", minute: "2-digit", timeZoneName: "short" }
    : { weekday: "long", day: "numeric", month: "long", year: "numeric", hour: "numeric", minute: "2-digit", timeZoneName: "short" });
}
function invWhen(iso) {
  if (isNaN(new Date(iso))) return iso;
  return invLocal(iso) + (invInUtc() ? "" : " (" + invUtc(iso) + ")");
}
function invLightningLive(r) {
  return !!(r.lightning_invoice && r.lightning_expires_at && new Date(r.lightning_expires_at) > new Date());
}
// The message the owner sends. Only facts the customer needs; no customer name.
function invText(r) {
  var lines = [];
  if (r.test_mode) lines.push("TEST INVOICE: play money (signet), not real Bitcoin.", "");
  lines.push("Please pay " + invCustomerAmount(r) + " to " + r.store_name + (r.note ? " for “" + r.note + "”" : "") + " (invoice " + (r.invoice_number || "") + ").");
  if (invLightningLive(r)) {
    lines.push("", "Pay with Lightning (any Lightning wallet): paste this invoice into your wallet. It works until " + invWhen(r.lightning_expires_at) + ". After that time it will not work; ask me for a fresh one." +
      (r.lightning_fee_estimate_sat > 0 ? " It includes the Ark server's fee of " + Number(r.lightning_fee_estimate_sat).toLocaleString("en-US") + " sats." : ""));
    lines.push(r.lightning_invoice);
  }
  lines.push("", "Pay with Ark (works until " + invWhen(r.expires_at) + "): in an Ark wallet, send exactly the amount below to this address. The address does not carry the amount, so type it in yourself" +
    (r.ark_server ? ", with the wallet set to the Ark server " + r.ark_server : "") + ". Ark wallets include Noah (Android) and Arké (iPhone).");
  lines.push("AMOUNT: " + Number(r.amount_sats).toLocaleString("en-US") + " sats");
  lines.push(r.ark_address);
  return lines.join("\n");
}

// The picture: the same facts, nothing to edit later. Drawn on a canvas so it can be
// copied, shared or saved as a PNG. QR codes come from the built-in generator.
function invDrawQr(ctx, text, x, y, size) {
  var q = window.ebpQrEncode(text), n = q.size + 4, cell = size / n;
  ctx.fillStyle = "#fff"; ctx.fillRect(x, y, size, size);
  ctx.fillStyle = "#000";
  for (var r = 0; r < q.size; r++) for (var c = 0; c < q.size; c++)
    if (q.modules[r][c]) ctx.fillRect(Math.floor(x + (c + 2) * cell), Math.floor(y + (r + 2) * cell), Math.ceil(cell), Math.ceil(cell));
}
function invRound(ctx, x, y, w, h, rad) {
  ctx.beginPath(); ctx.moveTo(x + rad, y); ctx.arcTo(x + w, y, x + w, y + h, rad); ctx.arcTo(x + w, y + h, x, y + h, rad);
  ctx.arcTo(x, y + h, x, y, rad); ctx.arcTo(x, y, x + w, y, rad); ctx.closePath();
}
function invFit(ctx, text, max, weight, size) {
  var s = size; do { ctx.font = weight + " " + s + "px -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif"; s -= 2; } while (ctx.measureText(text).width > max && s > 12);
}
function invPicture(r) {
  var ln = invLightningLive(r), W = 1200, pad = 56, qr = ln ? 500 : 620, boxH = qr + 280;
  var fiatTxt = invFiat(r);
  var top = pad + (r.test_mode ? 60 : 0), headH = 250 + (fiatTxt ? 50 : 0);
  var H = top + headH + boxH + pad;
  var cv = document.createElement("canvas"); cv.width = W; cv.height = H;
  var ctx = cv.getContext("2d"), ink = "#1d1530", muted = "#5c5470";
  ctx.fillStyle = "#fff"; ctx.fillRect(0, 0, W, H);
  ctx.strokeStyle = ink; ctx.lineWidth = 6; invRound(ctx, 3, 3, W - 6, H - 6, 40); ctx.stroke();
  ctx.textBaseline = "alphabetic"; ctx.fillStyle = ink;
  if (r.test_mode) { ctx.fillStyle = "#a31d33"; invFit(ctx, "TEST INVOICE · play money", W - 2 * pad, "700", 34); ctx.fillText("TEST INVOICE · play money", pad, pad + 34); ctx.fillStyle = ink; }
  var y = top + 44;
  invFit(ctx, r.store_name, W - 2 * pad, "700", 44); ctx.fillText(r.store_name, pad, y);
  y += 120; var amt = Number(r.amount_sats).toLocaleString("en-US") + " sats";
  invFit(ctx, amt, W - 2 * pad, "800", 104); ctx.fillText(amt, pad, y);
  if (fiatTxt) { y += 50; ctx.fillStyle = muted; invFit(ctx, fiatTxt, W - 2 * pad, "400", 38); ctx.fillText(fiatTxt, pad, y); ctx.fillStyle = ink; }
  y += 60; invFit(ctx, "Invoice " + (r.invoice_number || ""), W - 2 * pad, "400", 38); ctx.fillText("Invoice " + (r.invoice_number || ""), pad, y);
  var by = top + headH, cols = ln ? 2 : 1, gap = 40, bw = ln ? (W - 2 * pad - gap) / 2 : W - 2 * pad;
  function box(i, text, title, sub, sub2, big) {
    var bx = pad + i * (bw + gap);
    ctx.strokeStyle = ink; ctx.lineWidth = 4; invRound(ctx, bx, by, bw, boxH, 28); ctx.stroke();
    invDrawQr(ctx, text, bx + (bw - qr) / 2, by + 24, qr);
    ctx.fillStyle = ink; ctx.textAlign = "center";
    invFit(ctx, title, bw - 40, "700", 44); ctx.fillText(title, bx + bw / 2, by + qr + 86);
    if (big) {
      // Ark: the code holds no amount, so the amount is the biggest thing in the box.
      invFit(ctx, big, bw - 40, "800", 64); ctx.fillText(big, bx + bw / 2, by + qr + 160);
      ctx.fillStyle = muted; invFit(ctx, sub, bw - 40, "400", 30); ctx.fillText(sub, bx + bw / 2, by + qr + 206);
      if (sub2) { invFit(ctx, sub2, bw - 40, "400", 30); ctx.fillText(sub2, bx + bw / 2, by + qr + 246); }
    } else {
      ctx.fillStyle = muted; invFit(ctx, sub, bw - 40, "400", 32); ctx.fillText(sub, bx + bw / 2, by + qr + 136);
      if (sub2) { invFit(ctx, sub2, bw - 40, "400", 32); ctx.fillText(sub2, bx + bw / 2, by + qr + 180); }
    }
    ctx.textAlign = "left";
  }
  if (ln) box(0, "lightning:" + r.lightning_invoice, "Lightning", "Works until " + invLocal(r.lightning_expires_at, true), invInUtc() ? "" : "(" + invUtc(r.lightning_expires_at) + ")");
  box(cols - 1, r.ark_address, "Ark", "Type this amount in your wallet", "Works until " + invLocal(r.expires_at, true) + (r.ark_server ? " \u00b7 " + r.ark_server : ""), amt);
  return cv;
}
function invCopyText(text, msgId, okText) {
  var done = function () { say(msgId, okText || "Copied. Paste it into an encrypted email or Signal message."); };
  if (navigator.clipboard && navigator.clipboard.writeText) {
    return navigator.clipboard.writeText(text).then(done, function () { say(msgId, "Your browser would not copy. Select the text above and copy it.", true); });
  }
  say(msgId, "Your browser cannot copy here. Select the text above and copy it.", true);
}
function invCopyPicture(cv, msgId) {
  try {
    if (!navigator.clipboard || !navigator.clipboard.write || typeof ClipboardItem === "undefined") throw new Error("no");
    var blob = new Promise(function (ok) { cv.toBlob(ok, "image/png"); });
    navigator.clipboard.write([new ClipboardItem({ "image/png": blob })]).then(function () {
      say(msgId, "Picture copied. Paste it into an encrypted email or Signal message.");
    }, function () { say(msgId, "Your browser would not copy the picture. Use Save picture or Share instead.", true); });
  } catch (e) { say(msgId, "Your browser cannot copy pictures. Use Save picture or Share instead.", true); }
}
function invSavePicture(cv, name, msgId) {
  cv.toBlob(function (blob) {
    if (!blob) { say(msgId, "Could not make the picture.", true); return; }
    var a = document.createElement("a"), url = URL.createObjectURL(blob);
    a.href = url; a.download = name; document.body.appendChild(a); a.click(); document.body.removeChild(a);
    setTimeout(function () { URL.revokeObjectURL(url); }, 10000);
    say(msgId, "The picture is saving.");
  }, "image/png");
}
function invShare(text, cv, name, msgId, title) {
  var base = title ? { title: title, text: text } : { text: text };
  var send = function (data) {
    navigator.share(data).catch(function (e) {
      if (e && e.name === "AbortError") return;
      if (data.files) {
        navigator.share(base).catch(function (e2) {
          if (e2 && e2.name !== "AbortError") say(msgId, "Could not open sharing. Use Copy instead.", true);
        });
      } else {
        say(msgId, "Could not open sharing. Use Copy instead.", true);
      }
    });
  };
  cv.toBlob(function (blob) {
    var data = base;
    try {
      if (blob) {
        var f = new File([blob], name, { type: "image/png" });
        if (navigator.canShare && navigator.canShare({ files: [f] })) {
          data = title ? { title: title, text: text, files: [f] } : { text: text, files: [f] };
        }
      }
    } catch (e) {}
    send(data);
  }, "image/png");
}

// While an open invoice is on screen, ask the server for it every 15 seconds, so the
// owner can leave it up and watch it turn Paid. Stops when it closes or the tab changes.
var INV_POLL_MS = 15000;
function invStopWatch() {
  if (INV.watch) { clearInterval(INV.watch); INV.watch = null; }
  if (INV.waitTimer) { clearTimeout(INV.waitTimer); INV.waitTimer = null; }
  if (INV.waitAbort) { try { INV.waitAbort.abort(); } catch (e) {} INV.waitAbort = null; }
  INV.waitTok = null;
}
function invSig(r) {
  return JSON.stringify([r.status, r.paid_sats, r.lightning_invoice, r.can_refresh_lightning,
    (r.payments || []).map(function (p) { return [p.amount_sats, p.counted, p.handled]; })]);
}
function invOpen(r) { return r.status === "pending" || r.status === "underpaid"; }
function invLeft(r) {
  var ms = Date.parse(r.expires_at) - Date.now();
  if (!(ms > 0)) return "Time to pay has run out.";
  var mins = Math.ceil(ms / 60000), h = Math.floor(mins / 60), m = mins % 60;
  return (h ? h + " h" : "") + (h && m ? " " : "") + (m || !h ? m + " min" : "") + " left to pay.";
}
function invFetch(id) { return api("GET", "/api/v1/admin/invoices/" + encodeURIComponent(id)); }
function invWatch(r) {
  invStopWatch();
  if (!invOpen(r)) return;
  var sig = invSig(r), tok = {}, errs = 0;
  INV.waitTok = tok;
  // The "time left" line ticks on its own; it asks the server for nothing.
  INV.watch = setInterval(function () {
    if (!INV.cur || INV.cur.id !== r.id || $("v-inv").classList.contains("hidden")) { invStopWatch(); return; }
    var left = $("inv-left"); if (left) left.textContent = invLeft(r);
  }, INV_POLL_MS);
  // The server holds this request until the invoice changes (like the checkout page's), or for 15
  // seconds, so a payment shows up at once. Answered at once by an older server: then wait a few
  // seconds before asking again, as the old timer did.
  var ask = function () {
    INV.waitTimer = null;
    if (INV.waitTok !== tok) return;
    if (!INV.cur || INV.cur.id !== r.id || $("v-inv").classList.contains("hidden")) { invStopWatch(); return; }
    if (document.hidden) { INV.waitTimer = setTimeout(ask, 3000); return; }
    var t0 = Date.now();
    var ctrl = typeof AbortController !== "undefined" ? new AbortController() : null;
    INV.waitAbort = ctrl;
    api("GET", "/api/v1/admin/invoices/" + encodeURIComponent(r.id) + "?wait=15&seen=" + encodeURIComponent(r.status) + "&got=" + (Number(r.paid_sats) || 0), undefined, ctrl ? { signal: ctrl.signal } : undefined).then(function (x) {
      if (INV.waitAbort === ctrl) INV.waitAbort = null;
      if (INV.waitTok !== tok) return;
      errs = 0;
      if (invSig(x) !== sig) {
        var nowPaid = x.status === "paid" || x.status === "overpaid";
        renderInvoice(x); loadInvList();
        if (nowPaid) say("inv-out-msg", "Paid. The money is in your wallet.");
        return;
      }
      INV.waitTimer = setTimeout(ask, Date.now() - t0 < 1000 ? INV_POLL_MS / 5 : 0);
    }).catch(function (e) {
      if (INV.waitAbort === ctrl) INV.waitAbort = null;
      if (INV.waitTok !== tok || (e && e.name === "AbortError")) return;
      errs++;
      var delay = Math.min(30000, (INV_POLL_MS / 3) * Math.pow(2, Math.min(errs - 1, 3)));
      INV.waitTimer = setTimeout(ask, delay);
    });
  };
  ask();
}

// Fill the "new invoice" form from an earlier invoice (Invoice again, or the rest of a
// part payment). Nothing is made until the owner checks it and presses Make the invoice.
function invFill(o) {
  var unit = $("inv-unit"), hasCur = o.currency && Array.prototype.some.call(unit.options, function (x) { return x.value === o.currency; });
  if (hasCur) { unit.value = o.currency; $("inv-amt").value = o.fiat; }
  else { unit.value = "sats"; $("inv-amt").value = String(o.sats); }
  $("inv-note").value = (o.note || "").slice(0, 200);
  $("inv-cust").value = o.customer || "";
  if (o.customer) $("inv-more").open = true;
  $("inv-num").setAttribute("data-auto", "1"); $("inv-num").value = (INV.s && INV.s.next_number) || "";
  invHint();
  say("inv-msg", o.msg + (hasCur ? " The sats amount is worked out again at today's price." : ""));
  try { $("inv-new").scrollIntoView({ behavior: "smooth" }); $("inv-amt").focus({ preventScroll: true }); } catch (e) {}
}
function invSats(n) { return Number(n).toLocaleString("en-US") + " sats"; }
// The receipt the owner can send once an invoice is paid. Facts only; no customer name.
function invReceipt(r) {
  var lines = [];
  if (r.test_mode) lines.push("TEST RECEIPT: play money (signet), not real Bitcoin.", "");
  lines.push("Receipt from " + r.store_name);
  lines.push("Invoice " + (r.invoice_number || "") + (r.note ? ": " + r.note : ""));
  lines.push(r.status === "overpaid"
    ? "Paid: " + invSats(r.paid_sats) + " (the invoice was for " + invAmountLabel(r) + ")"
    : "Paid in full: " + invAmountLabel(r));
  if (r.paid_at) lines.push("Paid on " + invWhen(r.paid_at));
  lines.push("", "Thank you!");
  return lines.join("\n");
}

// Branded PNG receipt card for a paid/overpaid invoice (no customer name).
function invReceiptPicture(r) {
  var W = 640, H = r.test_mode ? 390 : 340, pad = 28;
  var cv = document.createElement("canvas"); cv.width = W; cv.height = H;
  var ctx = cv.getContext("2d");
  ctx.fillStyle = "#fff8ec"; ctx.fillRect(0, 0, W, H);
  ctx.strokeStyle = "#1d1530"; ctx.lineWidth = 4; ctx.strokeRect(10, 10, W - 20, H - 20);
  var y = pad + 12;
  if (r.test_mode) {
    ctx.fillStyle = "#fff1b8"; ctx.fillRect(pad, y - 6, W - pad * 2, 34);
    ctx.strokeStyle = "#1d1530"; ctx.lineWidth = 2; ctx.strokeRect(pad, y - 6, W - pad * 2, 34);
    ctx.fillStyle = "#1d1530"; ctx.font = "bold 14px sans-serif";
    ctx.fillText("TEST RECEIPT: play money (signet), not real Bitcoin.", pad + 10, y + 16);
    y += 48;
  }
  var acc = getComputedStyle(document.documentElement).getPropertyValue("--accent").trim() || "#ff8a00";
  ctx.fillStyle = acc; ctx.beginPath(); ctx.arc(pad + 10, y + 8, 10, 0, Math.PI * 2); ctx.fill();
  ctx.strokeStyle = "#1d1530"; ctx.lineWidth = 2; ctx.stroke();
  ctx.fillStyle = "#1d1530"; ctx.font = "bold 24px sans-serif";
  ctx.fillText(String(r.store_name || "Receipt").slice(0, 36), pad + 30, y + 16);
  // Green Paid pill
  ctx.fillStyle = "#d8f5ec"; ctx.fillRect(W - pad - 118, y - 8, 118, 32);
  ctx.strokeStyle = "#0b6556"; ctx.lineWidth = 2; ctx.strokeRect(W - pad - 118, y - 8, 118, 32);
  ctx.fillStyle = "#0b6556"; ctx.font = "bold 15px sans-serif";
  ctx.fillText("\u2713 Paid", W - pad - 92, y + 13);
  y += 48;
  ctx.fillStyle = "#5c5470"; ctx.font = "600 16px sans-serif";
  ctx.fillText("Receipt for Invoice " + (r.invoice_number || ""), pad, y);
  y += 42;
  ctx.fillStyle = "#1d1530"; ctx.font = "bold 32px sans-serif";
  ctx.fillText(invAmountLabel(r), pad, y);
  y += 32;
  if (r.status === "overpaid") {
    ctx.fillStyle = "#5c5470"; ctx.font = "15px sans-serif";
    ctx.fillText("Received: " + invSats(r.paid_sats), pad, y);
    y += 24;
  }
  if (r.note) {
    ctx.fillStyle = "#1d1530"; ctx.font = "16px sans-serif";
    ctx.fillText("For: " + String(r.note).slice(0, 60), pad, y);
    y += 26;
  }
  if (r.paid_at) {
    ctx.fillStyle = "#5c5470"; ctx.font = "15px sans-serif";
    ctx.fillText("Paid on " + invWhen(r.paid_at), pad, y);
    y += 28;
  }
  ctx.fillStyle = "#0b6556"; ctx.font = "bold 16px sans-serif";
  ctx.fillText("Paid in full. Thank you!", pad, H - pad - 4);
  return cv;
}
function renderInvoice(r) {
  INV.cur = r;
  invWatch(r);
  var box = $("inv-out"); clear(box); box.classList.remove("hidden");
  var open = r.status === "pending" || r.status === "underpaid";
  box.appendChild(el("h2", "Invoice " + (r.invoice_number || "")));
  var top = el("div", "", "row"); top.appendChild(el("span", invAmountLabel(r), "pa")); top.appendChild(invPills(r)); box.appendChild(top);
  if (r.customer_name) box.appendChild(row("Customer", r.customer_name));
  if (r.paid_at) box.appendChild(row("Paid", when(r.paid_at)));
  else box.appendChild(row(open ? "Open until" : "Was open until", when(r.expires_at)));
  if (open) { var left = el("p", invLeft(r), "muted"); left.id = "inv-left"; box.appendChild(left); }
  if (r.status === "underpaid") box.appendChild(el("p", "Part paid: " + Number(r.paid_sats).toLocaleString("en-US") + " of " + Number(r.amount_sats).toLocaleString("en-US") + " sats so far.", "muted"));
  var late = invLate(r);
  if (late) {
    var open_ = (r.payments || []).filter(function (p) { return !p.counted && !p.handled; });
    var todo = open_.filter(function (p) { return p.unmatched_id; });
    var lb = el("p", late.line + (open_.length
      ? " It is also listed under Alerts. Once you have dealt with it (kept it, refunded it, or counted it yourself), mark it handled."
      : " You marked it handled."), open_.length ? "msg warn" : "msg");
    lb.id = "inv-late"; box.appendChild(lb);
    if (todo.length) {
      var hb = el("div", "", "btns");
      hb.appendChild(button("Mark handled", function (btn) {
        btn.disabled = true;
        Promise.all(todo.map(function (p) { return api("POST", "/api/v1/unmatched-payments/" + encodeURIComponent(p.unmatched_id) + "/resolve", {}); }))
          .then(function () { return invFetch(r.id); })
          .then(function (x) { renderInvoice(x); loadInvList(); say("inv-out-msg", "Marked handled. It stays in What happened below and under Alerts."); })
          .catch(function (e) { btn.disabled = false; say("inv-out-msg", e.message, true); });
      }));
      box.appendChild(hb);
    }
  }
  box.appendChild(el("h3", "What happened"));
  var story = invStory(r); story.id = "inv-story"; box.appendChild(story);
  var msgId = "inv-out-msg";
  if (open) {
    var text = invText(r), name = "invoice-" + String(r.invoice_number || "").replace(/[^A-Za-z0-9_-]+/g, "-") + ".png";
    var arkAmt = el("div", "", "ark-amt"); arkAmt.id = "inv-ark-amt";
    arkAmt.appendChild(el("span", "Ark payers type this amount in themselves (the Ark code holds no amount):"));
    arkAmt.appendChild(el("strong", Number(r.amount_sats).toLocaleString("en-US") + " sats"));
    box.appendChild(arkAmt);
    box.appendChild(el("p", "Send your customer the text or the picture (or both):", "muted"));
    var t = el("div", text, "inv-text"); t.id = "inv-text"; box.appendChild(t);
    var b1 = el("div", "", "btns");
    b1.appendChild(button("Copy text", function () { invCopyText(text, msgId); }, "primary"));
    var cv = invPicture(r);
    if (typeof navigator.share === "function") b1.appendChild(button("Share", function () { invShare(text, cv, name, msgId, "Invoice " + (r.invoice_number || "")); }));
    box.appendChild(b1);
    var img = el("img", undefined, "inv-pic"); img.alt = "Picture of invoice " + (r.invoice_number || "") + " with its QR codes"; img.id = "inv-pic";
    try { img.src = cv.toDataURL("image/png"); } catch (e) {}
    box.appendChild(img);
    var b2 = el("div", "", "btns");
    b2.appendChild(button("Copy picture", function () { invCopyPicture(cv, msgId); }));
    b2.appendChild(button("Save picture", function () { invSavePicture(cv, name, msgId); }));
    box.appendChild(b2);
    var w = el("div", "", "warnbox"); w.id = "inv-warn"; w.setAttribute("role", "note");
    w.appendChild(el("strong", INV_WARN_T)); w.appendChild(document.createTextNode(INV_WARN)); box.appendChild(w);
    if (!invLightningLive(r)) {
      var lnMsg = r.lightning_invoice
        ? ("The Lightning invoice has run out. The Ark address still works." + (!r.can_refresh_lightning ? " A fresh Lightning invoice will be available about 10 minutes after the old one runs out." : ""))
        : "No Lightning invoice right now. The Ark address works.";
      box.appendChild(el("p", lnMsg, "muted"));
    }
    var b3 = el("div", "", "btns");
    if (r.can_refresh_lightning) b3.appendChild(button("Make a fresh Lightning invoice", function (btn) {
      btn.disabled = true;
      api("POST", "/api/v1/admin/invoices/" + encodeURIComponent(r.id) + "/lightning", {}).then(function (x) {
        renderInvoice(x);
        loadInvList();
        say(msgId, "Fresh Lightning invoice ready \u2014 send the updated text or picture to your customer.");
      })
        .catch(function (e) { btn.disabled = false; say(msgId, e.message, true); });
    }));
    if (r.status === "pending") b3.appendChild(button("Cancel this invoice", function (btn) {
      askConfirm({ title: "Cancel invoice " + (r.invoice_number || "") + "?", body: "Your customer can no longer pay it. If they pay anyway, the money still arrives and shows under Alerts.", cancel: "Keep it", ok: "Cancel the invoice" })
        .then(function (yes) {
          if (!yes) return;
          btn.disabled = true;
          api("POST", "/api/v1/admin/invoices/" + encodeURIComponent(r.id) + "/cancel", {}).then(function (x) { renderInvoice(x); loadInvList(); })
            .catch(function (e) { btn.disabled = false; say(msgId, e.message, true); });
        });
    }));
    if (b3.firstChild) box.appendChild(b3);
  }
  if (r.status === "paid" || r.status === "overpaid") {
    var rtext = r.receipt_text || invReceipt(r);
    var rname = "receipt-" + String(r.invoice_number || "").replace(/[^A-Za-z0-9_-]+/g, "-") + ".png";
    box.appendChild(el("h3", "Receipt"));
    box.appendChild(el("p", "Send your customer a receipt (text or picture):", "muted"));
    var rt = el("div", rtext, "inv-text"); rt.id = "inv-receipt"; box.appendChild(rt);
    var rcv = invReceiptPicture(r);
    var rimg = el("img", undefined, "inv-pic"); rimg.alt = "Receipt picture for invoice " + (r.invoice_number || ""); rimg.id = "inv-receipt-pic";
    try { rimg.src = rcv.toDataURL("image/png"); } catch (e) {}
    box.appendChild(rimg);
    var rb = el("div", "", "btns");
    rb.appendChild(button("Copy receipt", function () { invCopyText(rtext, msgId, "Receipt copied."); }, "primary"));
    rb.appendChild(button("Copy receipt picture", function () { invCopyPicture(rcv, msgId); }));
    rb.appendChild(button("Save receipt picture", function () { invSavePicture(rcv, rname, msgId); }));
    if (typeof navigator.share === "function") rb.appendChild(button("Share receipt", function () { invShare(rtext, rcv, rname, msgId, "Receipt " + (r.invoice_number || "")); }));
    box.appendChild(rb);
  }
  var b4 = el("div", "", "btns");
  var rest = r.amount_sats - r.paid_sats;
  // Not when late money has arrived: it may be the rest, sent too late, so billing
  // again could charge the customer twice. The late line above says what came.
  if (r.status === "expired" && r.paid_sats > 0 && rest > 0 && !(r.late_sats > 0)) {
    b4.appendChild(button("Make a new invoice for the " + invSats(rest) + " still owed", function () {
      invFill({ sats: rest, customer: r.customer_name, note: "Rest of invoice " + (r.invoice_number || "") + (r.note ? ": " + r.note : ""),
        msg: "Filled in from invoice " + (r.invoice_number || "") + ": the " + invSats(rest) + " still owed. Check it, then press Make the invoice." });
    }, "primary"));
  }
  b4.appendChild(button("Invoice again", function () {
    invFill({ sats: r.amount_sats, currency: r.fiat_currency, fiat: r.fiat_amount, customer: r.customer_name, note: r.note,
      msg: "Filled in from invoice " + (r.invoice_number || "") + ". Change anything you need, then press Make the invoice." });
  }));
  var plink = el("a", "Print / Save PDF", "btn"); plink.id = "inv-print";
  plink.href = "/api/v1/admin/invoices/" + encodeURIComponent(r.id) + "/print";
  plink.target = "_blank"; plink.rel = "noopener noreferrer";
  b4.appendChild(plink);
  box.appendChild(b4);
  var m = el("p", "", "msg hidden"); m.id = msgId; box.appendChild(m);
}

function loadInvList() {
  var g = ++GEN.invList;
  var q = $("inv-q").value.trim();
  api("GET", "/api/v1/admin/invoices?" + pageQuery("inv") + (q ? "&q=" + encodeURIComponent(q) : "")).then(function (list) {
    if (g !== GEN.invList) return;
    list = list || [];
    if (pageGone("inv", list.length, loadInvList)) return;
    var slice = list.slice(0, PAGE_SIZE.inv);
    var box = $("inv-list"); clear(box);
    slice.forEach(function (r) {
      var wrap = el("div", "", "inv-item");
      var b = el("button", "", "inv-row"); b.type = "button";
      var l = el("span", "", "pl");
      l.appendChild(el("span", invAmountLabel(r), "pa"));
      l.appendChild(el("span", "Invoice " + (r.invoice_number || "") + (r.customer_name ? " · " + r.customer_name : ""), "pd"));
      var late = invLate(r);
      if (late) l.appendChild(el("span", late.line, "pd late"));
      else if (r.status === "underpaid") l.appendChild(el("span", "Part paid: " + Number(r.paid_sats).toLocaleString("en-US") + " of " + Number(r.amount_sats).toLocaleString("en-US") + " sats", "pd"));
      b.appendChild(l); b.appendChild(invPills(r));
      b.addEventListener("click", function () { renderInvoice(r); try { $("inv-out").scrollIntoView({ behavior: "smooth" }); } catch (e) {} });
      var dup = el("button", "Duplicate", "small"); dup.type = "button";
      dup.addEventListener("click", function () {
        invFill({ sats: r.amount_sats, currency: r.fiat_currency, fiat: r.fiat_amount, customer: r.customer_name, note: r.note,
          msg: "Duplicated from invoice " + (r.invoice_number || "") + ". Check it, then press Make the invoice." });
      });
      wrap.appendChild(b); wrap.appendChild(dup);
      box.appendChild(wrap);
    });
    if (!list.length) box.appendChild(el("span", q ? "No invoice matches that search." : "No invoices yet. Make your first one above.", "muted"));
    else pagerFor(box, "inv", list.length, loadInvList);
  }).catch(function (e) { if (g === GEN.invList) $("inv-list").textContent = e.message; });
}

function invHint() {
  var v = $("inv-amt").value.trim(), h = $("inv-amt-hint");
  if ($("inv-unit").value === "sats" && /^\d+$/.test(v) && FIAT) h.textContent = "About " + fmtSats(Number(v)).replace(/^.*\(|\)$/g, "") + ".";
  else if ($("inv-unit").value !== "sats") h.textContent = "Turned into sats at today's price when you make the invoice. The sats amount then stays fixed.";
  else h.textContent = "";
}
$("inv-amt").addEventListener("input", invHint);
$("inv-unit").addEventListener("change", invHint);
$("inv-num").addEventListener("input", function () { $("inv-num").setAttribute("data-auto", "0"); });
$("inv-q").addEventListener("input", function () { PAGE.inv = 0; clearTimeout(INV.qTimer); INV.qTimer = setTimeout(loadInvList, 300); });
$("icsv-go").addEventListener("click", function () { downloadCsv("icsv-go", "icsv-msg", "/api/v1/admin/invoices.csv", "ebp-invoices-"); });
$("inv-go").addEventListener("click", function () {
  var v = $("inv-amt").value.trim().replace(/,/g, ""), body = {
    note: $("inv-note").value, invoice_number: $("inv-num").value,
    customer_name: $("inv-cust").value
  };
  if ($("inv-unit").value === "sats") {
    if (!/^\d+$/.test(v) || Number(v) <= 0) { say("inv-msg", "Enter the amount in whole sats, like 25000.", true); return; }
    body.sats = Number(v);
  } else {
    if (!/^\d+(\.\d{1,2})?$/.test(v) || Number(v) <= 0) { say("inv-msg", "Enter the amount as a number, like 25 or 25.50.", true); return; }
    body.fiat = { currency: $("inv-unit").value, amount: v };
  }
  var big = invBigAmount(body);
  if (!big) { invCreate(body); return; }
  askConfirm({ title: "Make an invoice for " + big.label + "?", body: big.why + " Check the amount before you send it.", cancel: "Go back and check", ok: "Yes, make it", danger: false })
    .then(function (yes) { if (yes) invCreate(body); else try { $("inv-amt").focus(); } catch (e) {} });
});
// "Is this right?" before an invoice far bigger than usual: a typo like 250000 for
// 25000 is the easiest way to confuse or overcharge a customer.
var INV_BIG_USD = 500, INV_BIG_TIMES = 10;
function invBigAmount(body) {
  var s = INV.s || {}, prices = s.prices || {}, usdPer = s.usd_per_btc > 0 ? Number(s.usd_per_btc) : (USD > 0 ? USD : null);
  var sats = body.sats, label;
  if (body.fiat) {
    var p = Number(prices[body.fiat.currency]);
    sats = p > 0 ? Math.round(Number(body.fiat.amount) / p * 1e8) : null;
    label = body.fiat.currency + " " + body.fiat.amount + (sats ? " (about " + invSats(sats) + ")" : "");
  } else label = invSats(sats);
  var usd = body.fiat && body.fiat.currency === "USD" ? Number(body.fiat.amount) : (sats && usdPer ? sats / 1e8 * usdPer : null);
  var largest = Number(s.largest_sats) || 0, why = [];
  if (usd != null && usd >= INV_BIG_USD) why.push("That is about $" + Math.round(usd).toLocaleString("en-US") + ".");
  else if (usd == null && sats >= 1000000) why.push("That is a large amount.");
  if (largest > 0 && sats > INV_BIG_TIMES * largest && (usd != null ? usd >= 50 : sats >= 50000))
    why.push("It is more than " + INV_BIG_TIMES + " times your largest invoice so far (" + invSats(largest) + ").");
  return why.length ? { label: label, why: why.join(" ") } : null;
}
function invCreate(body) {
  var b = $("inv-go"); b.disabled = true; $("inv-msg").className = "msg hidden";
  api("POST", "/api/v1/admin/invoices", body).then(function (r) {
    $("inv-amt").value = ""; $("inv-note").value = ""; $("inv-cust").value = ""; $("inv-num").setAttribute("data-auto", "1"); $("inv-num").value = "";
    PAGE.inv = 0;
    invHint(); renderInvoice(r); loadInvList(); loadInvSettings();
    celebrate("surfer", "Invoice ready!", "Send it to your customer and ride the Bitcoin wave.");
    try { $("inv-out").scrollIntoView({ behavior: "smooth" }); } catch (e) {}
  }).catch(function (e) { say("inv-msg", e.message, true); }).then(function () { b.disabled = false; });
}


// ---- Help tab: built-in answer book (search and wording live in Rust) ----
// The page only renders what /api/v1/admin/help returns. No model, no outside
// connection, no storage of what was read.
var HELP = {
  loaded: false, byId: {}, index: {}, warnings: [], last: null, current: null,
  seq: 0, timer: null, pendingTopic: null
};
function helpSetMsg(text, bad) {
  var m = $("help-msg"); if (!m) return;
  m.textContent = text || "";
  m.className = "msg " + (bad ? "bad" : "ok") + (text ? "" : " hidden");
  m.setAttribute("role", bad ? "alert" : "status");
}
function helpRemember(r) {
  if (!r) return;
  (r.index || []).forEach(function (e) { if (e && e.id) HELP.index[e.id] = e.title; });
  (r.topics || []).forEach(function (t) { if (t && t.id) HELP.byId[t.id] = t; });
  if (r.warnings) HELP.warnings = r.warnings;
  var v = $("help-version");
  if (v && r.version) v.textContent = "Built into version " + r.version + " · " + (r.total || 0) + " answers · nothing is sent anywhere.";
}
function helpOnShow() {
  var pending = HELP.pendingTopic; HELP.pendingTopic = null;
  if (pending) { openHelpTopic(pending); return; }
  $("help-article").classList.add("hidden");
  $("help-list").classList.remove("hidden");
  HELP.current = null;
  var q = ($("help-q") && $("help-q").value ? $("help-q").value.trim() : "");
  if (!HELP.last && !$("help-list").firstChild) {
    clear($("help-list"));
    $("help-list").appendChild(el("p", "Loading help…", "muted"));
  }
  loadHelpSearch(q, false);
}
function loadHelpSearch(q, force) {
  clearTimeout(HELP.timer); HELP.timer = null;
  if (!force && HELP.loaded && HELP.last && HELP.last.q === q) { renderHelpResults(HELP.last); return; }
  var seq = ++HELP.seq;
  helpSetMsg("");
  var path = "/api/v1/admin/help" + (q ? "?q=" + encodeURIComponent(q) : "");
  api("GET", path).then(function (r) {
    if (seq !== HELP.seq) return;
    HELP.loaded = true; helpRemember(r);
    HELP.last = { q: q, topics: (r && r.topics) || [], total: (r && r.total) || 0 };
    renderHelpResults(HELP.last);
  }).catch(function (e) { if (seq !== HELP.seq) return; helpSetMsg(e.message, true); });
}
function helpShowList() {
  $("help-article").classList.add("hidden");
  $("help-list").classList.remove("hidden");
  HELP.current = null;
  if (HELP.last) renderHelpResults(HELP.last);
  else loadHelpSearch(($("help-q") && $("help-q").value ? $("help-q").value.trim() : ""), true);
}
function openHelpTopic(id) {
  if (!id) return;
  if ($("v-help").classList.contains("hidden")) { HELP.pendingTopic = id; show("help"); return; }
  if (HELP.byId[id]) { helpSetMsg(""); renderHelpArticle(HELP.byId[id]); return; }
  clearTimeout(HELP.timer); HELP.timer = null;
  var seq = ++HELP.seq;
  helpSetMsg("Loading this answer…");
  api("GET", "/api/v1/admin/help?topic=" + encodeURIComponent(id)).then(function (r) {
    if (seq !== HELP.seq) return;
    helpRemember(r);
    if (r && r.topics && r.topics.length) { helpSetMsg(""); renderHelpArticle(r.topics[0]); }
    else { helpSetMsg("No answer found for that topic. Try a search below.", true); helpShowList(); }
  }).catch(function (e) { if (seq !== HELP.seq) return; helpSetMsg(e.message, true); });
}
function renderHelpResults(data) {
  var list = $("help-list"); clear(list);
  $("help-article").classList.add("hidden"); list.classList.remove("hidden");
  HELP.current = null;
  var topics = data.topics || [];
  if (!topics.length) {
    var empty = el("div", "", "card"); empty.id = "help-none";
    empty.appendChild(el("strong", "No answer found in this built-in help."));
    empty.appendChild(el("p", "Try fewer or different words. If something is wrong, open Settings → Get help: a report for whoever helps you, make the report and send it to your helper. Never share passwords, keys, recovery words or API keys.", "muted"));
    list.appendChild(empty);
    return;
  }
  var count = el("p", data.q ? ("Answers for \"" + data.q + "\" · " + topics.length + " found") : ("All answers · " + topics.length + " in this answer book"), "muted help-count");
  count.id = "help-count";
  list.appendChild(count);
  topics.forEach(function (t) {
    var b = el("button", "", "help-hit"); b.type = "button"; b.setAttribute("data-help-id", t.id);
    b.appendChild(el("strong", t.title));
    if (t.cause) b.appendChild(el("span", t.cause, "help-preview"));
    b.addEventListener("click", function () { openHelpTopic(t.id); });
    list.appendChild(b);
  });
}
function renderHelpArticle(t) {
  var box = $("help-article"); clear(box);
  HELP.current = t;
  $("help-list").classList.add("hidden"); box.classList.remove("hidden");
  var back = el("button", "\u2190 Back to answers", "small"); back.type = "button"; back.id = "help-back";
  back.addEventListener("click", helpShowList);
  box.appendChild(back);
  var h = el("h3", t.title, "help-title"); box.appendChild(h);
  box.appendChild(el("p", "What this means", "help-label"));
  box.appendChild(el("p", t.cause, "help-cause"));
  if (t.steps && t.steps.length) {
    box.appendChild(el("p", "What to do", "help-label"));
    var ol = document.createElement("ol"); ol.className = "help-steps";
    t.steps.forEach(function (s) {
      var li = document.createElement("li");
      li.appendChild(el("strong", String(s.place || "") + ": ", "help-place"));
      li.appendChild(document.createTextNode(String(s.text || "")));
      ol.appendChild(li);
    });
    box.appendChild(ol);
  }
  if (t.existing_action) {
    var act = el("div", "", "help-action");
    act.appendChild(el("strong", "Use the button already in EBP"));
    act.appendChild(el("span", t.existing_action));
    box.appendChild(act);
  }
  if (t.details) {
    var more = document.createElement("details"); more.className = "more"; more.id = "help-more";
    more.appendChild(el("summary", "More details"));
    more.appendChild(el("p", t.details, "muted"));
    box.appendChild(more);
  }
  if (t.ai_prompts && t.ai_prompts.length) {
    var ai = document.createElement("details"); ai.className = "more"; ai.id = "help-ai";
    ai.appendChild(el("summary", t.ai_prompts.length === 1 ? "Ask an AI helper (copy-paste prompt)" : "Ask an AI helper (" + t.ai_prompts.length + " copy-paste prompts)"));
    ai.appendChild(el("p", "Replace the [brackets] before pasting into ChatGPT, Claude, Gemini, or another AI assistant. Never paste your admin password, 12 recovery words, API key, or webhook signing secret.", "notice warn help-ai-warn"));
    t.ai_prompts.forEach(function (item) {
      var card = el("div", "", "help-prompt");
      card.appendChild(el("strong", String(item.label || "Prompt example")));
      var pre = el("pre", String(item.prompt || ""), "help-prompt-code");
      card.appendChild(pre);
      var btns = el("div", "", "btns");
      btns.appendChild(button("Copy prompt", function (btn) {
        var txt = String(item.prompt || "");
        function flash() {
          var orig = btn.getAttribute("data-orig-label") || btn.textContent;
          btn.setAttribute("data-orig-label", orig);
          btn.textContent = "\u2713 Copied!";
          setTimeout(function () { btn.textContent = orig; }, 1800);
        }
        function fallback() {
          var ta = document.createElement("textarea");
          ta.value = txt; ta.setAttribute("readonly", ""); ta.style.position = "fixed"; ta.style.opacity = "0";
          document.body.appendChild(ta); ta.select();
          var ok = false;
          try { ok = document.execCommand("copy"); } catch (e) {}
          document.body.removeChild(ta);
          if (ok) flash();
        }
        if (navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(txt).then(flash, fallback);
        } else fallback();
      }, "small primary"));
      card.appendChild(btns);
      ai.appendChild(card);
    });
    box.appendChild(ai);
  }
  if (t.source) box.appendChild(el("p", "Based on " + t.source + ".", "muted help-source"));
  if (t.related && t.related.length) {
    var rel = el("div", "", "help-related");
    rel.appendChild(el("p", "Related answers", "help-label"));
    var rb = el("div", "", "btns");
    t.related.forEach(function (id) {
      var title = HELP.index[id] || (HELP.byId[id] && HELP.byId[id].title) || id;
      var b = el("button", title, "small"); b.type = "button";
      b.addEventListener("click", function () { openHelpTopic(id); });
      rb.appendChild(b);
    });
    rel.appendChild(rb); box.appendChild(rel);
  }
  try { box.scrollIntoView({ block: "start" }); } catch (e) {}
}
(function () {
  var q = $("help-q"); if (!q) return;
  q.addEventListener("input", function () {
    clearTimeout(HELP.timer);
    HELP.seq++;
    var v = q.value.trim();
    $("help-article").classList.add("hidden");
    $("help-list").classList.remove("hidden");
    HELP.current = null;
    HELP.timer = setTimeout(function () { loadHelpSearch(v, true); }, 180);
  });
})();

function loadBranta() {
  var box = $("branta-card"); if (!box) return;
  var g = ++GEN.branta;
  return api("POST", "/admin/branta/status", {}).then(function (d) {
    if (g !== GEN.branta) return;
    renderBranta(d);
  }).catch(function (e) {
    if (g !== GEN.branta) return;
    delete FRESH.branta;
    box.textContent = "";
    box.appendChild(el("p", "Could not load Branta settings: " + e.message, "muted"));
  });
}

function renderBranta(d) {
  var box = $("branta-card"); if (!box) return;
  box.textContent = "";

  var minSatsOn = d.min_sats_enabled !== false;
  var minSatsVal = (typeof d.min_sats === "number" && d.min_sats >= 1) ? d.min_sats : 10000;
  var used = d.used_this_month || 0;
  var cap = d.monthly_cap || 500;
  var hasHourly = typeof d.hourly_cap === "number" && d.hourly_cap > 0;
  var usedHour = d.used_last_hour || 0;
  var hourlyCap = hasHourly ? d.hourly_cap : 0;
  var monthlyHit = used >= cap;
  var hourlyHit = hasHourly && usedHour >= hourlyCap;
  var hasPpSubcap = !!d.pay_pages && typeof d.pay_page_monthly_cap === "number" && d.pay_page_monthly_cap > 0;
  var ppMonthUsed = d.pay_page_used_this_month || 0;
  var ppMonthCap = d.pay_page_monthly_cap || 0;
  var ppHourUsed = d.pay_page_used_last_hour || 0;
  var ppHourCap = d.pay_page_hourly_cap || 0;

  var sub = $("branta-sub");
  if (sub) {
    if (d.key_error) {
      sub.textContent = "Key or signing problem — open to fix.";
    } else if (d.enabled) {
      if (monthlyHit) {
        sub.textContent = "On · Monthly cap reached (" + used + " / " + cap + ")"
          + (minSatsOn ? (" · Min " + fmtSats(minSatsVal)) : " · All amounts") + ".";
      } else if (hourlyHit) {
        sub.textContent = "On · Paused for this hour (" + usedHour + " / " + hourlyCap + ")"
          + (minSatsOn ? (" · Min " + fmtSats(minSatsVal)) : " · All amounts") + ".";
      } else {
        sub.textContent = "On · " + used + " / " + cap + " used this month"
          + (minSatsOn ? (" · Min " + fmtSats(minSatsVal)) : " · All amounts") + ".";
      }
    } else {
      sub.textContent = "Let compatible customer wallets check your payment address before paying (optional paid service).";
    }
  }

  box.appendChild(el(
    "p",
    "When turned on, this server quietly registers each new payment's Lightning code with Branta so compatible Bitcoin wallets can show your customer a verified checkmark before they pay. Ark is only registered if the customer switches to Ark (or if Lightning is off), which keeps Branta fees lower. Your checkout page stays unchanged.",
    "muted"
  ));
  var brantaStaging = typeof d.test_mode === "boolean" ? d.test_mode : (EBP_MODE === "test");
  box.appendChild(el(
    "p",
    "Branta is a separate paid service (not part of Easy Bitcoin Payments). It requires store approval and charges per payment code registered (around $0.02 per code on their Trial tier). When off, nothing is sent to Branta." + (brantaStaging ? " This play-money server uses Branta's staging sandbox." : ""),
    "muted"
  ));

  if (d.key_error) {
    var warn = el("div", "", "notice warn");
    warn.appendChild(el("strong", "Branta key or signing problem"));
    warn.appendChild(el("p", d.key_error));
    box.appendChild(warn);
  } else if (d.enabled) {
    var stClass = (monthlyHit || hourlyHit) ? "notice warn" : "notice ok";
    var stTitle = monthlyHit
      ? "Monthly safety cap reached"
      : (hourlyHit ? "Paused for this hour (unusual spike)" : "Connected to Branta");
    var st = el("div", "", stClass);
    st.appendChild(el("strong", stTitle));
    var detail = used + " of " + cap + " codes registered this month";
    if (hasHourly) detail += " · Last hour: " + usedHour + " / " + hourlyCap;
    if (d.key_masked) detail += " · Saved key: " + d.key_masked;
    detail += minSatsOn ? (" · Minimum: " + fmtSats(minSatsVal)) : " · Minimum: off (all amounts)";
    if (monthlyHit) {
      detail += ". New payments will skip Branta until next month (or until you raise the cap).";
    } else if (hourlyHit) {
      detail += ". Normal payments still work; Branta resumes automatically as the rolling hour clears.";
    }
    st.appendChild(el("p", detail));
    if (hasPpSubcap) {
      var ppLine = "Pay Pages sub-cap: " + ppMonthUsed + " / " + ppMonthCap + " this month";
      if (ppHourCap > 0) ppLine += " · " + ppHourUsed + " / " + ppHourCap + " last hour";
      if (ppMonthUsed >= ppMonthCap) {
        ppLine += " — Pay Pages paused until next month (shop & manual invoices still use the rest of your cap).";
      } else if (ppHourCap > 0 && ppHourUsed >= ppHourCap) {
        ppLine += " — Pay Pages paused for this hour (resumes automatically; shop & manual invoices unaffected).";
      }
      st.appendChild(el("p", ppLine, "muted"));
    }
    if (d.failed_count > 0) st.appendChild(el("p", d.failed_count + " registration" + (d.failed_count === 1 ? "" : "s") + " failed in the last 24 hours. Check the server log if this keeps happening.", "muted"));
    if (d.sending_count > 0) st.appendChild(el("p", d.sending_count + " registration" + (d.sending_count === 1 ? "" : "s") + " stopped mid-send (not retried automatically to avoid double charges). Check the server log.", "muted"));
    box.appendChild(st);
  } else {
    var offMsg = "Currently off. Nothing is sent to Branta.";
    if (d.key_masked) offMsg += " Saved key: " + d.key_masked + ".";
    box.appendChild(el("p", offMsg, "muted"));
  }

  var guide = document.createElement("details");
  guide.className = "more";
  guide.appendChild(el("summary", "How to set up Branta (3 steps)"));
  var ol = document.createElement("ol");
  ol.className = "muted";
  (brantaStaging ? [
    "Create a Branta staging account at staging.guardrail.branta.pro (the sandbox for play-money servers) and request approval for your store.",
    "Copy your Guardrail staging API key from the staging dashboard.",
    "Paste the key below and click Save and turn on. EBP checks the key right away."
  ] : [
    "Create a Branta account at branta.pro and get your store approved.",
    "Copy your Guardrail API key from your Branta dashboard.",
    "Paste the key below and click Save and turn on. EBP checks the key right away."
  ]).forEach(function (step) {
    var li = document.createElement("li");
    li.textContent = step;
    ol.appendChild(li);
  });
  guide.appendChild(ol);
  box.appendChild(guide);

  var keyLbl = el("label", "Branta API key"); keyLbl.htmlFor = "branta-key";
  var keyInp = document.createElement("input");
  keyInp.type = "password"; keyInp.id = "branta-key";
  keyInp.autocomplete = "off"; keyInp.spellcheck = false;
  keyInp.placeholder = d.key_masked
    ? "Leave blank to keep saved key (" + d.key_masked + ")"
    : "Paste your Branta API key";
  box.appendChild(keyLbl);
  box.appendChild(keyInp);

  var ppRow = el("label", "", "chk");
  ppRow.style.display = "flex"; ppRow.style.alignItems = "center"; ppRow.style.gap = "8px"; ppRow.style.marginTop = "12px";
  var ppChk = document.createElement("input");
  ppChk.type = "checkbox"; ppChk.id = "branta-pay-pages"; ppChk.checked = !!d.pay_pages;
  ppRow.appendChild(ppChk);
  ppRow.appendChild(document.createTextNode("Also check Pay Page payments"));
  box.appendChild(ppRow);
  box.appendChild(el(
    "p",
    "Off by default. Because Pay Pages are public, turning this on limits Pay Pages to a 20% monthly sub-cap (and at most 20/hour) so public traffic can never drain your shop or manual invoice cap.",
    "muted"
  ));

  var minRow = el("label", "", "chk");
  minRow.style.display = "flex"; minRow.style.alignItems = "center"; minRow.style.gap = "8px"; minRow.style.marginTop = "12px";
  var minChk = document.createElement("input");
  minChk.type = "checkbox"; minChk.id = "branta-min-sats-on"; minChk.checked = minSatsOn;
  minRow.appendChild(minChk);
  minRow.appendChild(document.createTextNode("Only check payments at or above a minimum amount"));
  box.appendChild(minRow);

  var minLbl = el("label", "Minimum payment amount (sats)"); minLbl.htmlFor = "branta-min-sats";
  var minInp = document.createElement("input");
  minInp.type = "number"; minInp.id = "branta-min-sats";
  minInp.min = "1"; minInp.max = "2100000000000000"; minInp.step = "1";
  minInp.value = String(minSatsVal);
  minInp.disabled = !minSatsOn;
  minChk.addEventListener("change", function () {
    minInp.disabled = !minChk.checked;
  });
  box.appendChild(minLbl);
  box.appendChild(minInp);
  box.appendChild(el(
    "p",
    "On by default at 10,000 sats so tiny payments do not run up per-code Branta fees. Uncheck to verify every payment regardless of size.",
    "muted"
  ));

  var capLbl = el("label", "Monthly safety cap"); capLbl.htmlFor = "branta-cap";
  var capInp = document.createElement("input");
  capInp.type = "number"; capInp.id = "branta-cap";
  capInp.min = "1"; capInp.max = "100000"; capInp.step = "1";
  capInp.value = String(d.monthly_cap || 500);
  box.appendChild(capLbl);
  box.appendChild(capInp);
  box.appendChild(el(
    "p",
    "Stops registering new payment codes once this many succeed in a calendar month so you never get a surprise bill. EBP also enforces an automatic rolling hourly cap (60/hour by default, scaling with larger monthly caps) that pauses briefly during spikes and resumes automatically. Most payments use 1 code (Lightning only, or Ark only if Lightning is off); switching to Ark uses 1 extra code.",
    "muted"
  ));

  var pwLbl = el("label", "Admin password"); pwLbl.htmlFor = "branta-pw";
  var pwInp = document.createElement("input");
  pwInp.type = "password"; pwInp.id = "branta-pw"; pwInp.autocomplete = "current-password";
  box.appendChild(pwLbl);
  box.appendChild(pwInp);

  var cw = el("div"); cw.className = "needcode" + (twofaOn ? "" : " hidden");
  var cl = el("label", "Code from your authenticator app"); cl.htmlFor = "branta-code";
  var ci = document.createElement("input");
  ci.type = "text"; ci.id = "branta-code"; ci.inputMode = "numeric"; ci.autocomplete = "off"; ci.placeholder = "6 digits";
  cw.appendChild(cl); cw.appendChild(ci);
  box.appendChild(cw);

  function brantaNeedsPw() {
    var codeVal = (ci.value || "").trim();
    if (!pwInp.value && codeVal.indexOf("pkf:") !== 0) {
      say("branta-msg", "Enter your admin password (or approve with your passkey) first.", true);
      focusStepUpField(pwInp, ci);
      return true;
    }
    return false;
  }

  var btns = el("div", "", "btns");
  var saveBtn = el("button", d.enabled ? "Save changes" : "Save and turn on");
  saveBtn.type = "button"; saveBtn.id = "branta-save";
  btns.appendChild(saveBtn);

  if (d.enabled) {
    var offBtn = el("button", "Turn off", "ghost");
    offBtn.type = "button"; offBtn.id = "branta-off";
    btns.appendChild(offBtn);
    offBtn.addEventListener("click", function () {
      if (brantaNeedsPw()) return;
      offBtn.disabled = true;
      say("branta-msg", "Turning off…");
      api("POST", "/admin/branta/disable", { clear_key: false, admin_password: pwInp.value, code: ci.value }).then(function (r) {
        renderBranta(r);
        say("branta-msg", "Turned off. Nothing will be sent to Branta.");
      }).catch(function (e) { offBtn.disabled = false; say("branta-msg", e.message, true); });
    });
  }

  if (d.has_key) {
    var delBtn = el("button", "Remove saved key", "ghost");
    delBtn.type = "button"; delBtn.id = "branta-clear";
    btns.appendChild(delBtn);
    delBtn.addEventListener("click", function () {
      if (brantaNeedsPw()) return;
      askConfirm({
        title: "Remove saved Branta API key?",
        body: "This turns off Branta wallet verification and deletes your saved API key from this server.",
        cancel: "Keep key",
        ok: "Remove key"
      }).then(function (yes) {
        if (!yes) return;
        delBtn.disabled = true;
        say("branta-msg", "Removing…");
        api("POST", "/admin/branta/disable", { clear_key: true, admin_password: pwInp.value, code: ci.value }).then(function (r) {
          renderBranta(r);
          say("branta-msg", "Removed. Branta is off.");
        }).catch(function (e) { delBtn.disabled = false; say("branta-msg", e.message, true); });
      });
    });
  }

  box.appendChild(btns);
  var msg = el("p", "", "msg hidden"); msg.id = "branta-msg";
  box.appendChild(msg);

  saveBtn.addEventListener("click", function () {
    var rawKey = keyInp.value.trim();
    if (!rawKey && !d.has_key) {
      say("branta-msg", "Paste your Branta API key first.", true);
      return;
    }
    var rawCap = (capInp.value || "").trim();
    var capVal = parseInt(rawCap, 10);
    var validCap = !(capInp.validity && capInp.validity.badInput)
      && /^\d+$/.test(rawCap)
      && Number.isSafeInteger(capVal)
      && capVal >= 1
      && capVal <= 100000;
    if (!validCap) {
      say("branta-msg", "Monthly safety cap must be a whole number between 1 and 100,000.", true);
      return;
    }
    var nextMinOn = !!minChk.checked;
    var rawMin = (minInp.value || "").trim();
    var parsedMin = parseInt(rawMin, 10);
    var validMin = !(minInp.validity && minInp.validity.badInput)
      && /^\d+$/.test(rawMin)
      && Number.isSafeInteger(parsedMin)
      && parsedMin >= 1
      && parsedMin <= 2100000000000000;
    if (nextMinOn && !validMin) {
      say("branta-msg", "Minimum payment amount must be a whole number between 1 and 2,100,000,000,000,000 sats.", true);
      return;
    }
    var nextMinVal = validMin ? parsedMin : minSatsVal;
    if (brantaNeedsPw()) return;
    saveBtn.disabled = true;
    say("branta-msg", rawKey ? "Checking key with Branta…" : "Saving…");
    var payload = {
      enabled: true,
      pay_pages: !!ppChk.checked,
      monthly_cap: capVal,
      min_sats_enabled: nextMinOn,
      min_sats: nextMinVal,
      admin_password: pwInp.value,
      code: ci.value
    };
    if (rawKey) payload.api_key = rawKey;
    api("POST", "/admin/branta/save", payload).then(function (r) {
      renderBranta(r);
      say("branta-msg", "Saved. New eligible payments will be registered with Branta.");
    }).catch(function (e) {
      saveBtn.disabled = false;
      say("branta-msg", e.message, true);
    });
  });
}

boot();
})();
