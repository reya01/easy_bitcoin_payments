(function () {
"use strict";
var rawId = location.pathname.split("/").filter(Boolean).pop() || "";
var id = rawId;
try { id = decodeURIComponent(rawId); } catch (e) {}
function $(x) { return document.getElementById(x); }
var els = { method: $("method"), store: $("store-name"), item: $("item-label"), footer: $("checkout-footer"), amount: $("amount"), sats: $("sats"), cd: $("countdown"), addr: $("address"), st: $("status"), fee: $("ln-fee"), banner: $("test-banner"), back: $("back"), backLink: $("back-link"), open: $("open-wallet"), copy: $("copy-btn"), help: $("tab-help"), choice: $("ark-choice"), pickLn: $("pick-ln"), pickArk: $("pick-ark"), lead: $("lead") };
// Two ways to pay. Lightning is the default whenever there is a Lightning invoice;
// one box under the code switches to Ark. There is no regular (on-chain) Bitcoin
// payment and no combined "one code" link.
var s = { tab: "ark", data: null, ln: null, deadline: 0, poll: null, delay: 1000, t0: Date.now(),
  // part-paid top-up, connection and expiry guards
  part: null, topupDeadline: 0, copyValue: "", fails: 0, lastOk: Date.now(), lost: false, busy: false, busyDelay: 0, offExp: false, loadRetryTimer: null,
  // the server holds a status request until the invoice changes (wait=25): the last answer,
  // the request in flight, how long the last one took, and whether the page is finished
  last: null, inflight: null, inflightAt: 0, took: 0, quick: false, done: false };
var WAITING = "Waiting for your payment. This page updates by itself.";
var LAST_OPEN_KEY = "ebp_last_open_invoice_v1";
var methodName = { ln: "Lightning", ark: "Ark" };
var helpText = {
  ln: "Lightning is fast and usually costs a tiny fee. Your wallet must support Lightning.",
  ark: "Ark is fast and adds no extra fee. Your wallet must support Ark."
};
var leadText = {
  ln: "Scan this code with your wallet app, or tap the button below if you are on your phone.",
  ark: "Scan this code with your Ark wallet, or copy the address and amount below on your phone."
};
function parseRetryAfterMs(r, fallbackMs) {
  try {
    var raw = r && r.headers && r.headers.get ? r.headers.get("retry-after") : null;
    if (raw) {
      var secs = parseInt(raw, 10);
      if (isFinite(secs) && secs > 0) return Math.min(60000, Math.max(2000, secs * 1000));
    }
  } catch (e) {}
  return fallbackMs;
}
function setStatus(t, k) { els.st.textContent = t; els.st.className = "status" + (k ? " " + k : ""); }
// A headline, a sentence and an optional note, built from text nodes only.
function setStatusRich(head, body, note, k) {
  els.st.textContent = "";
  var h = document.createElement("strong"); h.textContent = head; els.st.appendChild(h);
  if (body) els.st.appendChild(document.createTextNode(body));
  if (note) { var n = document.createElement("em"); n.textContent = note; els.st.appendChild(n); }
  els.st.className = "status" + (k ? " " + k : "");
}
function qrHash(str) {
  var h = 0x811c9dc5;
  var bytes = typeof TextEncoder !== "undefined" ? new TextEncoder().encode(str) : null;
  if (bytes) {
    for (var i = 0; i < bytes.length; i++) {
      h ^= bytes[i];
      h = Math.imul(h, 0x01000193);
    }
  } else {
    for (var j = 0; j < str.length; j++) {
      h ^= str.charCodeAt(j) & 0xff;
      h = Math.imul(h, 0x01000193);
    }
  }
  return (h >>> 0).toString(16).padStart(8, "0");
}
// Prefer the server-rendered pure-Rust QR endpoint (/i/{id}/qr/{rail}.svg) so
// /json?qr=0 stays tiny and checkout needs no client-side qr.js. Still accepts
// an inline serverSvg if provided, and falls back to window.ebpQrSvg if present.
// Rendered as an <img> only: no innerHTML. On failure fall back to text.
function drawQr(text, serverSvg, rail) {
  var box = $("qr");
  try {
    if (!text) throw 0;
    if (typeof serverSvg === "string" && serverSvg.indexOf("<svg ") === 0) {
      var dataSrc = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(serverSvg);
      var cur = box.querySelector("img");
      if (cur && cur.getAttribute("src") === dataSrc) { box.classList.add("on"); return; }
      var img = document.createElement("img");
      img.alt = "QR code for this payment";
      img.src = dataSrc;
      box.replaceChildren(img); box.classList.add("on");
      return;
    }
    if (id && (rail === "ln" || rail === "ark")) {
      var qrSrc = "/i/" + encodeURIComponent(id) + "/qr/" + (rail === "ln" ? "ln.svg" : "ark.svg") + "?v=" + qrHash(text);
      var onQrError = function (target) {
        return function () {
          if (window.ebpQrSvg) {
            try {
              var fb = window.ebpQrSvg(text);
              if (fb) {
                target.onerror = null;
                target.src = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(fb);
                return;
              }
            } catch (e) {}
          }
          box.textContent = "Use the copy button below to pay."; box.classList.remove("on");
        };
      };
      var existing = box.querySelector("img");
      if (existing && existing.getAttribute("src") === qrSrc && !(existing.complete && existing.naturalWidth === 0)) {
        if (!existing.complete) existing.onerror = onQrError(existing);
        box.classList.add("on");
        return;
      }
      var qimg = document.createElement("img");
      qimg.alt = "QR code for this payment";
      qimg.onerror = onQrError(qimg);
      qimg.src = qrSrc;
      box.replaceChildren(qimg); box.classList.add("on");
      return;
    }
    var svg = window.ebpQrSvg ? window.ebpQrSvg(text) : "";
    if (!svg) throw 0;
    var fimg = document.createElement("img");
    fimg.alt = "QR code for this payment";
    fimg.src = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(svg);
    box.replaceChildren(fimg); box.classList.add("on");
  } catch (e) {
    box.textContent = "Use the copy button below to pay."; box.classList.remove("on");
  }
}
// A link that opens the customer's wallet app, for the chosen way to pay.
// "1,000 sats ($0.40)" when the server knows a dollar price (and the shop is not already pricing in dollars).
function fmtSats(n) {
  n = Number(n);
  var out = n.toLocaleString("en-US") + " sats";
  var rate = s.data && Number(s.data.usd_per_btc);
  if (!(rate > 0) || !isFinite(n) || (s.data.fiat_currency || "").toUpperCase() === "USD") return out;
  var usd = Math.abs(n) / 1e8 * rate;
  return out + " (" + (usd > 0 && usd < 0.01 ? "<$0.01" : "$" + usd.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })) + ")";
}
function walletLink(shown) {
  if (!shown) return "";
  if (s.tab === "ln") return "lightning:" + shown;
  return "";
}
function render() {
  var m = { ln: s.ln && s.ln.bolt11, ark: s.data && s.data.ark_address };
  var svgs = { ln: s.ln && s.ln.qr_svg, ark: s.data && s.data.ark_qr_svg };
  var shown = (s.data ? m[s.tab] : "") || "";
  els.addr.textContent = shown || "—";
  var link = walletLink(shown);
  // What is scanned, copied and shown is the same thing.
  s.copyValue = shown;
  drawQr(s.copyValue, s.data ? svgs[s.tab] : null, s.tab);
  if (!els.copy.classList.contains("copied")) els.copy.textContent = copyLabel();
  // The two choices (Lightning on top, Ark below) are offered only while there is a
  // Lightning invoice, and not during a top-up (a top-up can only be paid over Ark).
  // Both are always shown; a check mark says which one is selected.
  var offerArk = !!(s.ln && !s.part);
  els.choice.classList.toggle("hidden", !offerArk);
  [["ln", els.pickLn], ["ark", els.pickArk]].forEach(function (p) {
    var on = s.tab === p[0];
    p[1].classList.toggle("on", on);
    p[1].setAttribute("aria-checked", on ? "true" : "false");
  });
  if (s.data) {
    els.lead.textContent = "";
    var lb = document.createElement("b"); lb.textContent = "Pay from your Bitcoin wallet app. ";
    els.lead.appendChild(lb); els.lead.appendChild(document.createTextNode(leadText[s.tab]));
  }
  if (link) { els.open.href = link; els.open.classList.remove("hidden"); } else { els.open.classList.add("hidden"); }
  // When "Open in my wallet app" is absent (Ark or underpaid Ark top-up), promote Copy address
  // to the primary action so mobile buyers always have one clear button.
  els.copy.classList.toggle("primary", !link);
  // Ark: the code has no amount in it, so the payer must type it. Make that the loudest thing on the card.
  var arkDue = s.part ? s.part.remaining : (s.data ? Number(s.data.amount_sats) : 0);
  var showArk = !!shown && s.tab === "ark" && arkDue > 0;
  $("ark-amount").classList.toggle("hidden", !showArk);
  if (showArk) { $("ark-sats").textContent = arkDue.toLocaleString("en-US") + " sats"; s.arkDue = arkDue; }
  if (s.part && shown && s.tab === "ark") {
    els.method.textContent = "Paying the rest with Ark. Your wallet asks for the amount: type in " + s.part.remaining.toLocaleString("en-US") + " sats.";
  } else if (s.part && shown) {
    els.method.textContent = "Paying the rest with " + methodName[s.tab] + ": " + fmtSats(s.part.remaining) + ".";
  } else {
    els.method.textContent = shown ? "Paying with " + methodName[s.tab] + (s.tab === "ln" && offerArk ? ". Does your wallet support Ark instead? Choose \u201cArk (also fast)\u201d above." : ".") : "";
  }
  els.help.textContent = helpText[s.tab] || "";
  els.help.classList.toggle("hidden", !helpText[s.tab] || !offerArk || s.tab === "ln");
  if (s.tab === "ln" && s.ln && typeof s.ln.fee_estimate_sat === "number" && s.ln.fee_estimate_sat > 0) {
    // The Lightning invoice already includes the fee (the customer pays it).
    els.fee.textContent = "Lightning adds a small network fee of about " + fmtSats(s.ln.fee_estimate_sat) +
      ", so your wallet will show " + fmtSats(Number(s.data.amount_sats) + s.ln.fee_estimate_sat) +
      ". The fee goes to the network, not to this store.";
    els.fee.classList.remove("hidden");
  } else { els.fee.classList.add("hidden"); }
}
function select(k) {
  s.tab = k;
  render();
}
els.pickLn.addEventListener("click", function () { select("ln"); });
els.pickArk.addEventListener("click", function () { select("ark"); });
if (els.choice) {
  els.choice.addEventListener("keydown", function (e) {
    if (e.key !== "ArrowLeft" && e.key !== "ArrowRight" && e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
    e.preventDefault();
    var next = s.tab === "ln" ? "ark" : "ln";
    select(next);
    var target = next === "ln" ? els.pickLn : els.pickArk;
    if (target) target.focus();
  });
}
function fallbackCopy(t) {
  try {
    var ta = document.createElement("textarea");
    ta.value = t;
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
function copyText(t, btn, label) {
  if (!t || t === "—") return;
  var done = function () {
    if (btn._copyTimer) clearTimeout(btn._copyTimer);
    btn.textContent = "\u2713 Copied!";
    btn.classList.add("copied");
    btn._copyTimer = setTimeout(function () {
      btn._copyTimer = null;
      btn.textContent = btn === els.copy ? copyLabel() : label;
      btn.classList.remove("copied");
    }, 1500);
  };
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(t).then(done, function () { if (fallbackCopy(t)) done(); });
  } else if (fallbackCopy(t)) {
    done();
  }
}
// The main button and the visible payment details copy the same thing.
// What the copy button copies, in its own words.
function copyLabel() { return s.tab === "ark" ? "Copy address" : "Copy invoice"; }
els.addr.addEventListener("click", function () { copyText(els.addr.textContent, els.copy, copyLabel()); });
els.copy.addEventListener("click", function () { copyText(s.copyValue || els.addr.textContent, els.copy, copyLabel()); });
$("copy-ark-amount").addEventListener("click", function () { copyText(String(s.arkDue || ""), $("copy-ark-amount"), "Copy amount"); });
// Once a payment is finished (paid, expired or cancelled) the pay details go
// away, so nobody sends money to a request that is no longer open.
function closeCard() { $("pay-card").classList.add("hidden"); els.cd.textContent = ""; s.deadline = 0; s.topupDeadline = 0; }
function goBackLabel(text) {
  s.backText = text;
  if (s.back) { els.backLink.textContent = text; els.back.classList.remove("hidden"); }
}
function safeReturnUrl(u) {
  return typeof u === "string" && /^https?:\/\//i.test(u) ? u : "";
}
function safeRetryUrl(u) {
  if (typeof u !== "string" || u.length > 512) return "";
  return /^\/pay(?:\/cart(?:\?i=[a-z0-9_-]+:[0-9]+(?:,[a-z0-9_-]+:[0-9]+)*)?|\/[a-z0-9-]+)?$/i.test(u) ? u : "";
}
function isCartRetryUrl(u) {
  return u === "/pay/cart" || (typeof u === "string" && u.indexOf("/pay/cart?") === 0);
}
function saveLastOpenInvoice(expUnix) {
  if (!id || !s.data || !safeRetryUrl(s.data.retry_url)) return;
  try {
    if (window.sessionStorage) {
      window.sessionStorage.setItem(LAST_OPEN_KEY, JSON.stringify({
        url: "/i/" + encodeURIComponent(id),
        exp: Number(expUnix) || 0
      }));
    }
  } catch (e) {}
}
function clearLastOpenInvoice() {
  try {
    if (window.sessionStorage) {
      var raw = window.sessionStorage.getItem(LAST_OPEN_KEY);
      if (raw && raw.indexOf("/i/" + encodeURIComponent(id)) >= 0) {
        window.sessionStorage.removeItem(LAST_OPEN_KEY);
      }
    }
  } catch (e) {}
}
function applyBackForState(status) {
  var d = s.data;
  if (!d) return;
  var shop = d.store_name || "the shop";
  var ret = safeReturnUrl(d.return_url);
  var retry = safeRetryUrl(d.retry_url);
  var isCart = isCartRetryUrl(retry);
  var isPaid = status === "paid" || status === "overpaid";
  var isDead = status === "expired" || status === "cancelled";
  var allowAuto = d.auto_return !== false && !!ret;
  var href = isPaid
    ? (allowAuto ? ret : (isCart ? (ret || "/pay") : (retry || ret)))
    : (retry || ret);
  if (!href) {
    s.back = "";
    els.back.classList.add("hidden");
    return;
  }
  s.back = href;
  els.backLink.href = href;
  if (isPaid) {
    if (allowAuto) {
      els.backLink.classList.add("done");
      goBackLabel("Done: return to " + shop);
      var autoDelay = (s.data && s.data.is_store_order) ? 15 : (status === "overpaid" ? 10 : 6);
      startAutoReturn(shop, autoDelay);
    } else {
      els.backLink.classList.remove("done");
      goBackLabel("Back to " + shop);
    }
  } else if (isDead) {
    els.backLink.classList.add("done");
    goBackLabel(isCart ? "Back to your cart to try again" : ("Back to " + shop + " to try again"));
  } else {
    els.backLink.classList.remove("done");
    goBackLabel(s.backText || (isCart ? "Back to your cart" : ("Back to " + shop)));
  }
}
function clearPayCartIfCartOrder() {
  if (!s.data || !isCartRetryUrl(s.data.retry_url)) return;
  try { if (window.sessionStorage) window.sessionStorage.removeItem("ebp_pay_cart_v1"); } catch (e) {}
}
function setPaidStatus(status) {
  clearPayCartIfCartOrder();
  clearLastOpenInvoice();
  var msg = "Paid. Thank you! " + (status === "overpaid"
    ? "You sent a little extra, so please contact the store about the difference."
    : "Your payment is complete.");
  if (s.data && s.data.is_store_order) {
    msg += " The seller has been notified to fulfill your order \u2014 save your receipt below for your records.";
    if (s.data.has_contact) {
      msg += " They'll reach out using the contact info you provided.";
    }
  }
  setStatus(msg, "ok");
}
// Permanent unguessable buyer receipt link (/r/rcpt_<64 hex>), shown only once paid.
function syncReceiptEmphasis() {
  var link = $("receipt-link");
  if (!link || !s.data) return;
  var allowAuto = s.data.auto_return !== false && !!safeReturnUrl(s.data.return_url);
  link.classList.toggle("primary", !allowAuto);
}
function showReceipt(url) {
  if (typeof url !== "string" || !/^\/r\/rcpt_[0-9a-f]{64}$/.test(url)) return;
  var wrap = $("receipt-wrap"), link = $("receipt-link");
  if (!wrap || !link) return;
  link.href = url;
  syncReceiptEmphasis();
  wrap.classList.remove("hidden");
}
// Cancel any auto-return countdown if the customer clicks the receipt link,
// even when clicking an SSR-rendered receipt link before loadInvoice finishes.
var bootRcpt = $("receipt-link");
if (bootRcpt) {
  bootRcpt.addEventListener("click", function () {
    try { if (window.sessionStorage) window.sessionStorage.setItem("ebp_auto_ret_" + id, "1"); } catch (e) {}
    if (s.autoRetTimer) { clearInterval(s.autoRetTimer); s.autoRetTimer = null; }
    var box = $("auto-return");
    if (box) box.classList.add("hidden");
  });
}
// After a paid (or overpaid) order, gently count down before returning to the shop,
// with a Stay button so the customer is always in control. Never re-fire when the
// customer presses Back to come grab their receipt, and cancel if they open the receipt.
function startAutoReturn(shop, delaySecs) {
  var box = $("auto-return");
  if (!box || s.autoRetStarted) return;
  var href = s.back && els.backLink ? els.backLink.getAttribute("href") : "";
  if (!href || !/^https?:\/\//i.test(href)) return;
  var retKey = "ebp_auto_ret_" + id;
  try {
    if (window.sessionStorage && window.sessionStorage.getItem(retKey)) return;
    var nav = window.performance && window.performance.getEntriesByType ? window.performance.getEntriesByType("navigation")[0] : null;
    if (nav && nav.type === "back_forward") return;
  } catch (e) {}
  s.autoRetStarted = true;
  var secs = typeof delaySecs === "number" && delaySecs > 0 ? delaySecs : 6;
  var msg = document.createElement("span");
  var stay = document.createElement("button"); stay.type = "button"; stay.id = "stay-here"; stay.textContent = "Stay on this page";
  function draw() { msg.textContent = "Returning to " + shop + " in " + secs + " second" + (secs === 1 ? "" : "s") + "\u2026"; }
  box.textContent = ""; box.appendChild(msg); box.appendChild(stay); box.classList.remove("hidden");
  draw();
  var timer = setInterval(function () {
    if (document.visibilityState && document.visibilityState !== "visible") return;
    secs--;
    if (secs <= 0) {
      clearInterval(timer);
      s.autoRetTimer = null;
      try { if (window.sessionStorage) window.sessionStorage.setItem(retKey, "1"); } catch (e) {}
      try { window.location.assign(href); } catch (e) {}
    } else {
      draw();
    }
  }, 1000);
  s.autoRetTimer = timer;
  function cancel() {
    clearInterval(timer);
    s.autoRetTimer = null;
    box.classList.add("hidden");
    try { if (window.sessionStorage) window.sessionStorage.setItem(retKey, "1"); } catch (e) {}
  }
  stay.addEventListener("click", cancel);
}
// The big amount: the whole price, or (while part-paid) only what is still missing.
function setTotals() {
  var d = s.data; if (!d) return;
  if (s.part) {
    els.amount.textContent = fmtSats(s.part.remaining) + " to go";
    els.sats.textContent = fmtSats(s.part.received) + " of " + fmtSats(d.amount_sats) + " received";
  } else {
    els.amount.textContent = d.fiat_amount ? d.fiat_currency + " " + d.fiat_amount : fmtSats(d.amount_sats);
    els.sats.textContent = d.fiat_amount ? "about " + fmtSats(d.amount_sats) : "";
  }
}
// The shop's own look, if the owner set one: an accent colour (checked by the server to be a plain
// colour code) and a logo served by this server. Text on the colour turns light or dark so it stays
// readable. Design only; anything odd leaves the standard look.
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
function applyBrand(b) {
  try {
    if (!b) return;
    var a = typeof b.accent === "string" && /^#[0-9a-f]{6}$/i.test(b.accent) ? b.accent : null;
    if (a) {
      var on = (b.on_accent === "#ffffff" || b.on_accent === "#1d1530") ? b.on_accent : wcagOnAccent(a);
      document.documentElement.style.setProperty("--accent", a);
      document.documentElement.style.setProperty("--on-accent", on);
    }
    if (typeof b.logo === "string" && b.logo.indexOf("/brand/logo") === 0) {
      var img = document.createElement("img");
      img.className = "logo"; img.alt = ""; img.id = "store-logo";
      img.onerror = function () { if (img.parentNode) img.parentNode.removeChild(img); var d0 = document.querySelector("header .dot"); if (d0) d0.classList.remove("hidden"); };
      img.src = b.logo;
      var dot = document.querySelector("header .dot");
      if (dot) { dot.classList.add("hidden"); dot.parentNode.insertBefore(img, dot); }
    }
  } catch (e) { /* the standard look stays */ }
}
function loadInvoice() {
  if (s.loadRetryTimer) { clearTimeout(s.loadRetryTimer); s.loadRetryTimer = null; }
  fetch("/i/" + encodeURIComponent(id) + "/json?qr=0", { headers: { "accept": "application/json" } })
    .then(function (r) {
      if (r.ok) return r.json();
      if (r.status === 404) return null;
      var err = new Error("http " + r.status);
      err.busy = r.status === 429 || r.status === 503;
      err.retryAfterMs = parseRetryAfterMs(r, 5000);
      throw err;
    })
    .then(function (d) {
      if (!d) {
        closeCard(); stop();
        clearLastOpenInvoice();
        els.store.textContent = "Payment not found";
        els.amount.textContent = ""; els.sats.textContent = "";
        setStatus("We could not find this payment. Please go back to the shop and try again.", "err");
        return;
      }
      s.data = d;
      var open = d.payable !== undefined ? !!d.payable : (d.status === "pending" || d.status === "underpaid");
      if (d.status === "underpaid" && open && !s.part && (d.remaining_sats != null || d.paid_sats != null)) {
        var paidN = Number(d.paid_sats) || 0;
        var remN = d.remaining_sats != null ? Number(d.remaining_sats) : Math.max(0, Number(d.amount_sats) - paidN);
        if (remN > 0) {
          s.part = { received: paidN, remaining: remN };
        }
      }
      if (!s.done && open) {
        s.deadline = d.expires_at_unix || 0;
        saveLastOpenInvoice(s.deadline);
      } else if (!open) {
        clearLastOpenInvoice();
      }
      if (d.lightning && d.lightning.bolt11) s.ln = d.lightning;
      // Lightning first when there is an invoice for it; otherwise Ark is the only way to pay.
      // Never switch away from Ark if a part-paid top-up already landed first.
      s.tab = (!s.part && s.ln) ? "ln" : "ark";
      if (d.test_mode) {
        els.banner.classList.remove("hidden");
      } else if (d.test_mode === false) {
        els.banner.textContent = "REAL MONEY. Experimental: keep amounts small.";
        els.banner.removeAttribute("title");
        els.banner.classList.remove("hidden");
      }
      els.store.textContent = d.store_name || "This store";
      if (els.item) {
        if (typeof d.item_label === "string" && d.item_label.trim()) {
          els.item.textContent = d.item_label.trim();
          els.item.classList.remove("hidden");
        } else {
          els.item.textContent = "";
          els.item.classList.add("hidden");
        }
      }
      if (els.footer && d.has_contact === true) {
        els.footer.textContent = "Bitcoin payments cannot be reversed, so refunds are up to the store. Your contact info is used only to fulfill your order and auto-deleted after 90 days. We do not track you.";
      }
      applyBrand(d.brand);
      var effectiveStatus = (s.last && s.last.status) || d.status;
      var lastReceived = Number(s.last && s.last.received_sats) || 0;
      applyBackForState(effectiveStatus === "expired" && lastReceived > 0 ? "underpaid" : effectiveStatus);
      syncReceiptEmphasis();
      if (s.done && s.last) {
        if (s.last.status === "paid" || s.last.status === "overpaid") {
          setPaidStatus(s.last.status);
        } else if (s.last.status === "expired") {
          setExpiredStatus(lastReceived);
        } else if (s.last.status === "cancelled") {
          setCancelledStatus();
        }
      }
      var satTip = "sats are tiny pieces of a bitcoin: 100 million sats make one bitcoin.";
      setTotals();
      els.sats.title = satTip;
      s.lastOk = Date.now();
      if (!s.done && open) {
        render();
        $("pay-card").classList.remove("hidden");
        if (s.loadBusy) {
          s.loadBusy = false;
          if (!s.pollBusy) {
            if (s.part && s.last && s.last.status === "underpaid") showPart(s.last);
            else setStatus(WAITING, "");
          }
        }
        if (s.pollBusy) showBusy();
      } else if (!open) {
        closeCard();
        if (d.status === "paid" || d.status === "overpaid") {
          clearPayCartIfCartOrder();
          showReceipt(d.receipt_url);
        }
      }
    })
    .catch(function (err) {
      if (s.done) return;
      var isBusy = !!(err && err.busy);
      var retryMs = (err && err.retryAfterMs) || 5000;
      var hasSsrCard = !$("pay-card").classList.contains("hidden") && !!$("qr").querySelector("img");
      if (isBusy) {
        s.loadBusy = true;
        if (!hasSsrCard) {
          closeCard(); stop();
          els.store.textContent = "Server is busy";
          els.amount.textContent = ""; els.sats.textContent = "";
        }
        setStatus("The store's server is busy right now \u2014 retrying automatically in a few seconds\u2026", "warn");
        var retryNow = document.createElement("button");
        retryNow.type = "button";
        retryNow.className = "btn small";
        retryNow.textContent = "Try again";
        retryNow.addEventListener("click", function () {
          retryNow.disabled = true;
          if (s.loadRetryTimer) { clearTimeout(s.loadRetryTimer); s.loadRetryTimer = null; }
          if (!hasSsrCard) { s.done = false; poll(); }
          loadInvoice();
        });
        els.st.appendChild(retryNow);
        s.loadRetryTimer = setTimeout(function () {
          s.loadRetryTimer = null;
          if (s.done && hasSsrCard) return;
          if (!hasSsrCard) { s.done = false; poll(); }
          loadInvoice();
        }, retryMs);
        return;
      }
      closeCard(); stop();
      els.store.textContent = "Could not load payment";
      els.amount.textContent = ""; els.sats.textContent = "";
      setStatus(
        "We could not load this payment. Please check your connection, or go back to the shop and try again.",
        "err"
      );
      var retry = document.createElement("button");
      retry.type = "button";
      retry.className = "btn small";
      retry.textContent = "Try again";
      retry.addEventListener("click", function () {
        retry.disabled = true;
        s.done = false;
        setStatus(WAITING, "");
        loadInvoice();
        poll();
      });
      els.st.appendChild(retry);
    });
}
loadInvoice();
var EXPIRED_TEXT = "This payment request expired. Don't send money to it: anything sent now won't pay this order. The store can make a new one if you still want your items.";
var EXPIRED_PAY_PAGE_TEXT = "This payment request expired. Don't send money to it: anything sent now won't pay this order. Go back to the payment page to start a new one.";
var EXPIRED_CART_TEXT = "This payment request expired. Don't send money to it: anything sent now won't pay this order. Go back to your cart to start a new one.";
function setExpiredStatus(receivedSats) {
  clearLastOpenInvoice();
  var got = Number(receivedSats) || 0;
  if (got > 0) {
    var total = s.data ? " of " + fmtSats(s.data.amount_sats) : "";
    setStatusRich(
      "Part of your payment (" + fmtSats(got) + total + ") arrived, but the payment window ran out.",
      " Don't send more money here \u2014 contact the store and quote reference " + id + " so they can refund what you sent or take it off your order.",
      "",
      "warn"
    );
    return;
  }
  var retry = s.data ? safeRetryUrl(s.data.retry_url) : "";
  var baseMsg = isCartRetryUrl(retry) ? EXPIRED_CART_TEXT : (retry ? EXPIRED_PAY_PAGE_TEXT : EXPIRED_TEXT);
  setStatus(baseMsg + " If you already paid, contact the store.", "err");
}
function setCancelledStatus() {
  clearLastOpenInvoice();
  var retry = s.data ? safeRetryUrl(s.data.retry_url) : "";
  var tail = isCartRetryUrl(retry)
    ? "Go back to your cart and start a new payment."
    : (retry ? "Go back to the payment page and start a new payment." : "Go back to the shop and start a new payment.");
  setStatus("This payment request was cancelled, so please do not send money to it. " + tail + " If you already paid, contact the store.", "err");
}
function expiredOffline() {
  s.offExp = true;
  clearLastOpenInvoice();
  $("pay-card").classList.add("hidden"); els.cd.textContent = "";
  if (s.part) {
    setStatusRich(
      "The top-up window appears to have ended while offline.",
      " Don't send more money here \u2014 reconnect or contact the store and quote reference " + id + " about what you already sent.",
      "",
      "warn"
    );
    applyBackForState("underpaid");
    return;
  }
  var retry = s.data ? safeRetryUrl(s.data.retry_url) : "";
  var tail = isCartRetryUrl(retry)
    ? " Don't send money to it: anything sent now won't pay this order. Go back to your cart to start a new one."
    : (retry
      ? " Don't send money to it: anything sent now won't pay this order. Go back to the payment page to start a new one."
      : " Don't send money to it: anything sent now won't pay this order. The store can make a new one if you still want your items.");
  setStatusRich("This payment request expired.", tail, "", "err");
  applyBackForState("expired");
}
setInterval(function () {
  if (s.done || !s.deadline) return;
  var nowMs = Date.now();
  var end = s.topupDeadline || s.deadline;
  // Past the deadline and the server has not answered for a while: never leave a
  // dead QR payable. If a later answer says the request is still open, it wins.
  // (A status request the server is holding open counts as an answer for 30 s.)
  var held = s.inflight && nowMs - s.inflightAt < 30000;
  if (!s.offExp && !held && nowMs / 1000 > end + 5 && nowMs - s.lastOk > Math.max(3000, 2 * s.delay + 1000)) { expiredOffline(); return; }
  if (s.offExp) return;
  var left = Math.max(0, end - Math.floor(nowMs / 1000));
  els.cd.textContent = left > 0 ? (s.topupDeadline ? "Time left to send the rest: " : "Price held for ") + Math.floor(left / 60) + ":" + ("0" + (left % 60)).slice(-2) : "";
}, 1000);
// Ask /status while pending; stop on paid/expired. The server holds each request until the
// invoice changes (up to 25 s), so a payment shows at once; when an answer comes back quickly
// with nothing new (an older server), ask again after ~1 s, backing off (x2, cap 30 s) after
// 5 minutes.
function stop() {
  s.done = true;
  if (s.poll) { clearTimeout(s.poll); s.poll = null; }
  if (s.loadRetryTimer) { clearTimeout(s.loadRetryTimer); s.loadRetryTimer = null; }
}
function again() {
  if (s.done) return;
  if (Date.now() - s.t0 > 300000) s.delay = Math.min(s.delay * 2, 30000);
  // Right away after a held answer, or after the first plain one (the next one asks to wait),
  // unless the server returned a poll_after_ms backoff hint or 429/503 Retry-After.
  var waitMs = s.hintMs
    ? Math.max(0, Math.max(s.hintMs, s.delay) - s.took)
    : (s.took >= 900 || s.quick ? 0 : Math.max(0, s.delay - s.took));
  s.poll = setTimeout(poll, waitMs);
}
// Back from the wallet app: phones slow or freeze pages in the background, so ask right away.
function wake() {
  if (s.done || document.visibilityState === "hidden") return;
  if (s.inflight && s.inflight.abort) { s.inflight.abort(); }
  s.inflight = null;
  if (s.poll) { clearTimeout(s.poll); s.poll = null; }
  poll();
}
document.addEventListener("visibilitychange", wake);
window.addEventListener("focus", wake);
window.addEventListener("pagehide", function () {
  if (s.autoRetTimer) { clearInterval(s.autoRetTimer); s.autoRetTimer = null; }
  if (s.loadRetryTimer) { clearTimeout(s.loadRetryTimer); s.loadRetryTimer = null; }
});
window.addEventListener("pageshow", function (e) {
  if (e && e.persisted) {
    if (!s.data) { s.done = false; loadInvoice(); }
    wake();
  }
});
function showLost() {
  if (s.lost || s.offExp) return;
  s.lost = true;
  setStatusRich("Can't reach the store's server. Reconnecting\u2026", " Check your internet connection before sending anything.", "", "warn");
}
function showBusy() {
  if (s.busyShown || s.offExp) return;
  s.busyShown = true;
  setStatus("Server is busy \u2014 checking again in a few seconds\u2026", "warn");
}
function failed(e) {
  if (e && e.name === "AbortError") return; // we stopped it ourselves (back on the page)
  s.inflight = null; s.took = 0; s.quick = false;
  if (e && e.busy) {
    s.pollBusy = true;
    s.busyDelay = s.busyDelay ? Math.min(s.busyDelay * 2, 30000) : 4000;
    s.hintMs = Math.max(s.busyDelay, e.retryAfterMs || 0);
    if (s.data) showBusy();
    again();
    return;
  }
  s.fails++; if (s.fails >= 2 && s.data) showLost(); again();
}
// A part payment: how much is missing, and whether the top-up window is still open.
function showPart(b) {
  var remaining = Number(b.remaining_sats), received = Number(b.received_sats) || 0;
  if (b.topup_window_open === false) {
    // The window has closed: nothing sent now would count, so say so and stop asking for money.
    s.part = null; setTotals(); closeCard();
    clearLastOpenInvoice();
    setStatusRich("Part of your payment arrived, but the rest didn't come in time.", " Contact the store and quote reference " + id + ". They can refund what you sent or take it off your order.", "", "warn");
    return;
  }
  // A Lightning invoice carries the full amount, so it would overpay: a top-up goes over Ark only.
  // (render() hides the two choices while s.part is set; it runs on every answer, so a page that
  // finishes loading after this still ends up right.)
  s.tab = "ark";
  s.part = { remaining: remaining, received: received };
  s.topupDeadline = Number(b.topup_closes_at_unix) || 0;
  setTotals(); render();
  setStatusRich("Part paid: " + fmtSats(remaining) + " to go.", " Send exactly the rest with Ark to this same payment before the timer runs out, and it completes on its own.", "Already sent some? Don't send the full amount again. That would overpay.", "warn");
}
// Success picture: one of ten mascots, picked from the payment id (a refresh shows the same one).
// The art is part of the server program (/assets/mascot/*, read-only, fixed list); this code only
// builds image elements with those fixed names and never takes a name or address from anywhere else.
function showMascot() {
  var box = $("mascot");
  if (!box || s.mascot) return;
  s.mascot = true;
  var h = 0;
  for (var i = 0; i < id.length; i++) h = (Math.imul(h, 31) + id.charCodeAt(i)) >>> 0;
  var v = h % 10;
  function img(name, cls) { var e = document.createElement("img"); e.src = "/assets/mascot/" + name + ".png"; e.alt = ""; if (cls) e.className = cls; return e; }
  function node(cls, left, top, width, color, delay) {
    var e = document.createElement("div"); e.className = cls;
    if (left) e.style.left = left; if (top) e.style.top = top; if (width) e.style.width = width;
    if (color) e.style.setProperty("--c", color); if (delay) e.style.animationDelay = delay;
    return e;
  }
  function bill(cls) { var e = node("mc-bill " + cls); e.appendChild(document.createElement("b")); return e; }
  if (v === 0) {
    box.appendChild(img("sir-body")); box.appendChild(img("sir-arm", "mc-arm"));
    box.appendChild(bill("t")); box.appendChild(bill("b")); box.appendChild(node("mc-streak"));
  } else if (v === 1) {
    box.appendChild(img("ufo-beam", "mc-beam")); box.appendChild(img("ufo-top", "mc-bob"));
    box.appendChild(node("mc-coin", "44.1%", null, null, null, "0s")); box.appendChild(node("mc-coin", "51.8%", null, null, null, ".8s")); box.appendChild(node("mc-coin", "47.9%", null, null, null, "1.6s"));
  } else if (v === 2) {
    var bow = node("mc-bow"); bow.appendChild(img("fancy-body")); bow.appendChild(img("fancy-hat", "mc-hat")); box.appendChild(bow);
    box.appendChild(node("mc-star tw", "19.4%", "8.2%", "7.6%", "#ffd23f", ".05s")); box.appendChild(node("mc-star tw", "11.8%", "21.8%", "5.3%", "#ff7a8c", ".25s")); box.appendChild(node("mc-star tw", "84.7%", "5.3%", "5.9%", "#5b3df5", ".15s"));
  } else if (v === 3) {
    box.appendChild(img("acro", "mc-acro"));
    box.appendChild(node("mc-star pp", "10.6%", "20.6%", "7%", "#ffd23f", ".1s")); box.appendChild(node("mc-star pp", "85.9%", "32.4%", "5.3%", "#ff7a8c", ".5s")); box.appendChild(node("mc-star pp", "79.4%", "8.8%", "5.9%", "#5b3df5", ".9s"));
  } else if (v === 4) {
    box.appendChild(img("surfer", "mc-surf"));
    box.appendChild(node("mc-star tw", "12%", "14%", "7%", "#ffd23f", ".1s")); box.appendChild(node("mc-star tw", "84%", "24%", "5.5%", "#ff7a8c", ".9s")); box.appendChild(node("mc-star tw", "76%", "8%", "6%", "#7fe0ff", "1.7s"));
  } else if (v === 5) {
    box.appendChild(img("lifter", "mc-lift"));
    box.appendChild(node("mc-star pp", "14%", "22%", "7%", "#ffd23f", ".2s")); box.appendChild(node("mc-star pp", "82%", "18%", "6%", "#ff7a8c", "1s")); box.appendChild(node("mc-star pp", "50%", "4%", "6%", "#7fe0ff", "1.6s"));
  } else if (v === 6) {
    box.appendChild(img("dj", "mc-groove"));
    box.appendChild(node("mc-note", "70%", "34%", null, "#ffd23f", "0s")); box.appendChild(node("mc-note m2", "80%", "40%", null, "#ff7a8c", ".7s")); box.appendChild(node("mc-note m3", "16%", "36%", null, "#7fe0ff", "1.4s"));
  } else if (v === 7) {
    box.appendChild(img("cozy", "mc-breathe"));
    box.appendChild(node("mc-note m4", "22%", "40%", null, "#ff7a8c", "0s")); box.appendChild(node("mc-note m4", "66%", "36%", null, "#ff7a8c", "1.1s")); box.appendChild(node("mc-note m4", "46%", "30%", null, "#ffd23f", "2.2s"));
  } else if (v === 8) {
    box.appendChild(img("drums", "mc-drum"));
    box.appendChild(node("mc-star pp", "10%", "10%", "7%", "#ffd23f", ".1s")); box.appendChild(node("mc-star pp", "88%", "40%", "5.5%", "#ff7a8c", ".6s")); box.appendChild(node("mc-star pp", "78%", "8%", "6%", "#7fe0ff", "1.2s"));
  } else {
    box.appendChild(img("planet", "mc-float"));
    box.appendChild(node("mc-star tw", "8%", "12%", "6%", "#ffd23f", ".2s")); box.appendChild(node("mc-star tw", "90%", "60%", "5%", "#ffffff", "1s")); box.appendChild(node("mc-star tw", "62%", "6%", "5.5%", "#7fe0ff", "1.8s"));
  }
  box.setAttribute("data-v", ["sir", "ufo", "fancy", "acrobat", "surfer", "lifter", "dj", "cozy", "drums", "planet"][v]);
  box.classList.remove("hidden");
}
function poll() {
  if (s.done || s.inflight) return;
  s.poll = null;
  var started = Date.now(), ctl = window.AbortController ? new AbortController() : null;
  var q = s.last ? "?wait=25&seen=" + encodeURIComponent(s.last.status) + "&got=" + encodeURIComponent(Number(s.last.received_sats) || 0) : "";
  s.inflight = ctl || {}; s.inflightAt = started;
  fetch("/i/" + encodeURIComponent(id) + "/status" + q, { headers: { "accept": "application/json" }, signal: ctl ? ctl.signal : undefined, cache: "no-store" })
    .then(function (r) {
      if (r.ok) return r.json();
      if (r.status === 429 || r.status === 503) {
        var err = new Error("busy " + r.status);
        err.busy = true;
        err.retryAfterMs = parseRetryAfterMs(r, 0);
        throw err;
      }
      return null;
    })
    .then(function (b) {
      if (s.inflight !== (ctl || s.inflight)) return; // replaced by a newer request
      s.inflight = null; s.took = Date.now() - started; s.quick = q === "";
      if (!b) throw 0;
      s.last = b;
      s.hintMs = Number(b.poll_after_ms) > 0 ? Math.min(30000, Number(b.poll_after_ms)) : 0;
      s.fails = 0; s.busyDelay = 0; s.lastOk = Date.now();
      if (s.lost || s.pollBusy || s.busyShown || s.offExp) {
        // The server answered, so it decides (this also covers a wrong clock on the phone).
        s.lost = false; s.pollBusy = false; s.busyShown = false; s.offExp = false;
        if (!s.loadBusy) {
          $("pay-card").classList.remove("hidden"); setStatus(WAITING, "");
        }
      }
      if (b.status === "paid" || b.status === "overpaid") {
        s.part = null; setTotals();
        setPaidStatus(b.status);
        applyBackForState(b.status);
        showReceipt(b.receipt_url || (s.data && s.data.receipt_url));
        closeCard();
        showMascot();
        return stop();
      }
      if (b.status === "underpaid") {
        if (typeof b.remaining_sats === "number" && b.remaining_sats > 0) {
          showPart(b);
          if (b.topup_window_open === false) return stop();
        } else {
          setStatus("We received part of your payment, but not all of it. Please contact the store so they can help.", "warn");
          if (b.topup_window_open === false) { closeCard(); return stop(); }
        }
        return again();
      }
      if (b.status === "expired") {
        var got = Number(b.received_sats) || 0;
        s.part = null; setTotals();
        setExpiredStatus(got);
        applyBackForState(got > 0 ? "underpaid" : "expired");
        closeCard();
        return stop();
      }
      if (b.status === "cancelled") {
        s.part = null; setTotals();
        setCancelledStatus();
        applyBackForState("cancelled");
        closeCard();
        return stop();
      }
      again();
    })
    .catch(failed);
}
poll();
})();
