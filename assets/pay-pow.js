// Progressive anti-spam proof-of-work for public Pay Pages.
// Uses standard browser WebCrypto SHA-256 (no WASM binary, strict CSP).
(function () {
  "use strict";
  var form = document.querySelector("form[data-pow-bits]");
  if (!form) return;
  var challengeInput = form.querySelector('input[name="pow_challenge"]');
  var nonceInput = form.querySelector('input[name="pow_nonce"]');
  var status = document.getElementById("pow-status");
  var buttons = form.querySelectorAll('button[type="submit"]');
  if (!challengeInput || !nonceInput) return;

  window.addEventListener("pageshow", function (e) {
    if (e && e.persisted) window.location.reload();
  });

  var bits = parseInt(form.getAttribute("data-pow-bits") || "14", 10);
  var challenge = challengeInput.value || "";
  function setBusy(busy) {
    for (var i = 0; i < buttons.length; i++) buttons[i].disabled = busy;
  }
  setBusy(true);
  if (status) status.textContent = "Quick anti-spam check…";

  if (!window.crypto || !window.crypto.subtle || typeof TextEncoder === "undefined") {
    if (status) status.textContent = "Quick check needs a modern HTTPS browser; please reload over HTTPS.";
    return;
  }

  var subtle = window.crypto.subtle;
  var enc = new TextEncoder();
  var prefix = challenge + ":";
  var fullBytes = Math.floor(bits / 8);
  var remBits = bits % 8;

  function meetsDifficulty(buf) {
    var bytes = new Uint8Array(buf);
    for (var i = 0; i < fullBytes; i++) {
      if (bytes[i] !== 0) return false;
    }
    return remBits === 0 || (bytes[fullBytes] >> (8 - remBits)) === 0;
  }

  var BATCH = 64;
  var MAX_NONCE = 0x10000000;
  var nonce = 0;

  function runBatch() {
    var jobs = new Array(BATCH);
    var base = nonce;
    for (var i = 0; i < BATCH; i++) {
      jobs[i] = subtle.digest("SHA-256", enc.encode(prefix + String(base + i)));
    }
    Promise.all(jobs)
      .then(function (digests) {
        for (var i = 0; i < digests.length; i++) {
          if (meetsDifficulty(digests[i])) {
            nonceInput.value = String(base + i);
            setBusy(false);
            if (status) status.textContent = "Quick check done.";
            return;
          }
        }
        nonce = base + BATCH;
        if (nonce >= MAX_NONCE) {
          if (status) status.textContent = "Quick check failed; please reload.";
          return;
        }
        setTimeout(runBatch, 0);
      })
      .catch(function () {
        if (status) status.textContent = "Quick check could not run; please reload.";
      });
  }

  runBatch();
})();
