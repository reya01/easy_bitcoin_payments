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

  var submitting = false;
  window.addEventListener("pageshow", function (e) {
    if (e && e.persisted) {
      if (window.__ebpCartReplacing) return;
      window.location.replace(window.location.href);
      return;
    }
    submitting = false;
  });

  var rawBits = parseInt(form.getAttribute("data-pow-bits") || "14", 10);
  var bits = isFinite(rawBits) ? Math.max(1, Math.min(32, rawBits)) : 14;
  var challenge = challengeInput.defaultValue || challengeInput.value || "";
  challengeInput.value = challenge;
  nonceInput.value = "";
  function setBusy(busy) {
    for (var i = 0; i < buttons.length; i++) buttons[i].disabled = busy;
  }
  function showPowErr(msg) {
    if (!status) return;
    status.textContent = msg + " ";
    status.classList.remove("muted");
    status.classList.add("err");
    var reloadBtn = document.createElement("button");
    reloadBtn.type = "button";
    reloadBtn.className = "btn pow-reload-btn";
    reloadBtn.textContent = "Reload page";
    reloadBtn.addEventListener("click", function () {
      window.location.assign(window.location.href);
    });
    status.appendChild(reloadBtn);
  }
  form.addEventListener("submit", function (e) {
    if (submitting) {
      e.preventDefault();
      return;
    }
    submitting = true;
    // Defer disabling until after browser constructs the form POST body so
    // clicked preset submit buttons keep their name="preset" value.
    setTimeout(function () { setBusy(true); }, 0);
  });
  setBusy(true);
  if (status) status.textContent = "Quick anti-spam check…";

  if (!window.crypto || !window.crypto.subtle || typeof TextEncoder === "undefined") {
    showPowErr("Quick check needs a modern HTTPS browser; please reload over HTTPS.");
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

  var MIN_BATCH = 128;
  var MAX_BATCH = 2048;
  var TARGET_SLICE_MS = 10;
  var batch = 512;
  var MAX_NONCE = 0x10000000;
  var nonce = 0;
  var stopped = false;

  var prefixBytes = enc.encode(prefix);
  var prefixLen = prefixBytes.length;
  var stride = prefixLen + 12;
  var slabCap = 0;
  var slab = null;
  function ensureSlab(n) {
    if (n <= slabCap) return;
    slab = new Uint8Array(n * stride);
    for (var i = 0; i < n; i++) {
      slab.set(prefixBytes, i * stride);
    }
    slabCap = n;
  }

  var nowMs = (typeof performance !== "undefined" && performance.now)
    ? function () { return performance.now(); }
    : function () { return Date.now(); };

  var mc = null;
  var scheduleNext;
  if (typeof MessageChannel !== "undefined") {
    mc = new MessageChannel();
    mc.port1.onmessage = function () { if (!stopped) runBatch(); };
    scheduleNext = function () { if (!stopped && mc) mc.port2.postMessage(null); };
  } else {
    scheduleNext = function () { if (!stopped) setTimeout(runBatch, 0); };
  }
  function cleanup() {
    stopped = true;
    if (mc) {
      try { mc.port1.close(); } catch (e) {}
      try { mc.port2.close(); } catch (e) {}
      mc = null;
    }
  }
  window.addEventListener("pagehide", cleanup);

  function runBatch() {
    if (stopped) return;
    var rem = MAX_NONCE - nonce;
    var count = rem < batch ? rem : batch;
    ensureSlab(count);
    var jobs = new Array(count);
    var base = nonce;
    var t0 = nowMs();
    for (var i = 0; i < count; i++) {
      var off = i * stride;
      var p = off + prefixLen;
      var v = base + i;
      if (v === 0) {
        slab[p++] = 48;
      } else {
        var dStart = p;
        while (v > 0) {
          slab[p++] = 48 + (v % 10);
          v = (v / 10) | 0;
        }
        for (var l = dStart, r = p - 1; l < r; l++, r--) {
          var tmp = slab[l];
          slab[l] = slab[r];
          slab[r] = tmp;
        }
      }
      jobs[i] = subtle.digest("SHA-256", slab.subarray(off, p));
    }
    Promise.all(jobs)
      .then(function (digests) {
        if (stopped) return;
        for (var i = 0; i < digests.length; i++) {
          if (meetsDifficulty(digests[i])) {
            cleanup();
            nonceInput.value = String(base + i);
            setBusy(false);
            if (status) status.textContent = "Quick check done.";
            return;
          }
        }
        nonce = base + count;
        if (nonce >= MAX_NONCE) {
          cleanup();
          showPowErr("Quick check failed; please reload.");
          return;
        }
        var dt = nowMs() - t0;
        if (dt < TARGET_SLICE_MS * 0.5 && batch < MAX_BATCH) {
          batch = Math.min(MAX_BATCH, batch * 2);
        } else if (dt > TARGET_SLICE_MS * 1.6 && batch > MIN_BATCH) {
          batch = Math.max(MIN_BATCH, batch >> 1);
        }
        scheduleNext();
      })
      .catch(function () {
        cleanup();
        showPowErr("Quick check could not run; please reload.");
      });
  }

  runBatch();
})();
