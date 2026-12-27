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

  function formatSats(n) {
    return String(n).replace(/\B(?=(\d{3})+(?!\d))/g, ",") + " sats";
  }

  function computeLabel(qty) {
    if (currency === "SATS") {
      if (!/^\d+$/.test(unit)) return null;
      var sats = parseInt(unit, 10) * qty;
      if (!isFinite(sats) || sats <= 0) return null;
      return formatSats(sats);
    }
    if (currency === "JPY") {
      if (!/^\d+$/.test(unit)) return null;
      var yen = parseInt(unit, 10) * qty;
      if (!isFinite(yen) || yen <= 0) return null;
      return "JPY " + String(yen);
    }
    var m = /^(\d+)(?:\.(\d{1,2}))?$/.exec(unit);
    if (!m) return null;
    var whole = parseInt(m[1], 10);
    var fracStr = m[2] || "";
    var frac = fracStr.length === 1 ? parseInt(fracStr, 10) * 10 : fracStr.length === 2 ? parseInt(fracStr, 10) : 0;
    var minor = (whole * 100 + frac) * qty;
    if (!isFinite(minor) || minor <= 0) return null;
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
  update();
})();
