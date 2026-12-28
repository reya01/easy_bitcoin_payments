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
  var currency = (box.getAttribute("data-currency") || "").trim().toUpperCase();
  if (!unit || !currency) return;

  var MAX_FIAT_MINOR = 900000000000000;

  function formatSats(n) {
    return String(n).replace(/\B(?=(\d{3})+(?!\d))/g, ",") + " sats";
  }

  function computeLabel(qty) {
    if (currency === "SATS") {
      if (!/^\d+$/.test(unit)) return null;
      var unitSats = Number(unit);
      if (!Number.isSafeInteger(unitSats) || unitSats <= 0) return null;
      var sats = unitSats * qty;
      if (!Number.isSafeInteger(sats) || sats <= 0) return null;
      return formatSats(sats);
    }
    if (currency === "JPY") {
      if (!/^\d+$/.test(unit)) return null;
      var unitYen = Number(unit);
      if (!Number.isSafeInteger(unitYen) || unitYen <= 0) return null;
      var yen = unitYen * qty;
      if (!Number.isSafeInteger(yen) || yen <= 0 || yen > MAX_FIAT_MINOR) return null;
      return "JPY " + String(yen);
    }
    var m = /^(\d+)(?:\.(\d{1,2}))?$/.exec(unit);
    if (!m) return null;
    var whole = Number(m[1]);
    if (!Number.isSafeInteger(whole)) return null;
    var fracStr = m[2] || "";
    var frac = fracStr.length === 1 ? parseInt(fracStr, 10) * 10 : fracStr.length === 2 ? parseInt(fracStr, 10) : 0;
    var unitMinor = whole * 100 + frac;
    if (!Number.isSafeInteger(unitMinor) || unitMinor <= 0) return null;
    var minor = unitMinor * qty;
    if (!Number.isSafeInteger(minor) || minor <= 0 || minor > MAX_FIAT_MINOR) return null;
    var maj = Math.floor(minor / 100);
    var rem = minor % 100;
    return currency + " " + String(maj) + "." + (rem < 10 ? "0" : "") + String(rem);
  }

  function update() {
    var qty = parseInt(sel.value, 10);
    if (!isFinite(qty) || qty < 1) qty = 1;
    var label = computeLabel(qty);
    if (!label) return;
    if (btn) btn.textContent = "Pay " + label + " with Bitcoin";
    if (totalEl) {
      totalEl.textContent = qty > 1 ? ("Total for " + qty + ": " + label) : "";
    }
  }

  sel.addEventListener("change", update);
  sel.addEventListener("input", update);
  window.addEventListener("pageshow", update);
  update();
})();
