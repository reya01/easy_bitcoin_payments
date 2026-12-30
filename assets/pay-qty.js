// Display-only live total preview for fixed-price Pay Pages with quantity selection.
// Purely progressive enhancement: the form submits and Rust computes the authoritative
// total even when JavaScript is disabled. Strict CSP, zero external dependencies.
(function () {
  "use strict";
  var sel = document.getElementById("quantity");
  var box = document.querySelector(".amt-box[data-unit][data-currency]");
  var btn = document.getElementById("pay-submit-btn");
  var totalEl = document.getElementById("qty-total");
  if (!sel || !box) return;

  var unit = (box.getAttribute("data-unit") || "").trim();
  var shipRaw = (box.getAttribute("data-shipping") || "").trim();
  var currency = (box.getAttribute("data-currency") || "").trim().toUpperCase();
  if (!unit || !currency) return;

  var MAX_FIAT_MINOR = 900000000000000;

  function formatSats(n) {
    return String(n).replace(/\B(?=(\d{3})+(?!\d))/g, ",") + " sats";
  }

  function parseMinor(raw) {
    if (!raw) return null;
    if (currency === "SATS" || currency === "JPY") {
      if (!/^\d+$/.test(raw)) return null;
      var n = Number(raw);
      if (!Number.isSafeInteger(n) || n <= 0) return null;
      if (currency === "JPY" && n > MAX_FIAT_MINOR) return null;
      return n;
    }
    var m = /^(\d+)(?:\.(\d{1,2}))?$/.exec(raw);
    if (!m) return null;
    var whole = Number(m[1]);
    if (!Number.isSafeInteger(whole)) return null;
    var fracStr = m[2] || "";
    var frac = fracStr.length === 1 ? parseInt(fracStr, 10) * 10 : fracStr.length === 2 ? parseInt(fracStr, 10) : 0;
    var minor = whole * 100 + frac;
    if (!Number.isSafeInteger(minor) || minor <= 0 || minor > MAX_FIAT_MINOR) return null;
    return minor;
  }

  function formatMinor(minor) {
    if (!Number.isSafeInteger(minor) || minor <= 0) return null;
    if (currency === "SATS") return formatSats(minor);
    if (currency === "JPY") return minor <= MAX_FIAT_MINOR ? ("JPY " + String(minor)) : null;
    if (minor > MAX_FIAT_MINOR) return null;
    var maj = Math.floor(minor / 100);
    var rem = minor % 100;
    return currency + " " + String(maj) + "." + (rem < 10 ? "0" : "") + String(rem);
  }

  var unitMinor = parseMinor(unit);
  if (unitMinor === null) return;
  var shippingMinor = shipRaw ? (parseMinor(shipRaw) || 0) : 0;
  var shipLabel = shippingMinor > 0 ? formatMinor(shippingMinor) : null;

  function update() {
    var qty = parseInt(sel.value, 10);
    if (!isFinite(qty) || qty < 1) qty = 1;
    var subMinor = unitMinor * qty;
    var totalMinor = subMinor + shippingMinor;
    if (!Number.isSafeInteger(subMinor) || !Number.isSafeInteger(totalMinor)) return;
    var subLabel = formatMinor(subMinor);
    var totalLabel = formatMinor(totalMinor);
    if (!subLabel || !totalLabel) return;
    if (btn) btn.textContent = "Pay " + totalLabel + " with Bitcoin";
    if (totalEl) {
      if (shipLabel) {
        totalEl.textContent = qty > 1
          ? ("Total for " + qty + ": " + subLabel + " + " + shipLabel + " shipping = " + totalLabel)
          : ("Total: " + totalLabel + " (includes " + shipLabel + " shipping)");
      } else {
        totalEl.textContent = qty > 1 ? ("Total for " + qty + ": " + totalLabel) : "";
      }
    }
  }

  sel.addEventListener("change", update);
  sel.addEventListener("input", update);
  window.addEventListener("pageshow", update);
  update();
})();
