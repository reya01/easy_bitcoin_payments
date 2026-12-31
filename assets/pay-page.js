// Progressive enhancement for public Pay Pages (/pay/{slug}):
// 1. Multi-photo gallery switching (up to 5 photos, click/keyboard navigation).
// 2. Scheduled drop local-time formatting & live countdown.
// Purely display-only: Rust enforces availability and serves every photo as a
// plain link even with JavaScript disabled. Strict CSP, zero dependencies.
(function () {
  "use strict";

  function initGallery() {
    var root = document.querySelector("[data-gallery]");
    if (!root) return;
    var hero = document.getElementById("item-hero-img");
    var countEl = document.getElementById("gallery-count");
    var prevBtn = root.querySelector("[data-gallery-prev]");
    var nextBtn = root.querySelector("[data-gallery-next]");
    var thumbs = root.querySelectorAll("[data-gallery-thumb]");
    if (!hero || thumbs.length < 2) return;

    var total = thumbs.length;
    var current = 0;
    var lastGoodIdx = 0;
    var lastGoodSrc = hero.getAttribute("src") || "";

    if (prevBtn) prevBtn.classList.remove("hidden");
    if (nextBtn) nextBtn.classList.remove("hidden");

    function syncActiveUi(idx) {
      for (var i = 0; i < total; i++) {
        var active = i === idx;
        thumbs[i].classList.toggle("is-active", active);
        if (active) thumbs[i].setAttribute("aria-current", "true");
        else thumbs[i].removeAttribute("aria-current");
      }
      if (countEl) {
        countEl.textContent = String(idx + 1) + " / " + String(total);
      }
    }

    hero.addEventListener("load", function () {
      var cur = hero.getAttribute("src") || "";
      if (cur && cur.charAt(0) === "/" && cur.indexOf("//") !== 0) {
        lastGoodSrc = cur;
        lastGoodIdx = current;
      }
      hero.classList.remove("is-broken");
    });
    hero.addEventListener("error", function () {
      hero.classList.add("is-broken");
      if (lastGoodSrc && hero.getAttribute("src") !== lastGoodSrc) {
        current = lastGoodIdx;
        syncActiveUi(current);
        hero.setAttribute("src", lastGoodSrc);
      }
    });

    function show(idx, focusThumb) {
      var next = ((idx % total) + total) % total;
      var target = thumbs[next];
      if (!target) return;
      var src = target.getAttribute("data-src") || target.getAttribute("href") || "";
      if (!src || src.charAt(0) !== "/" || src.indexOf("//") === 0) return;
      current = next;
      hero.setAttribute("src", src);
      syncActiveUi(current);
      if (focusThumb && typeof target.focus === "function") {
        target.focus();
      }
    }

    for (var i = 0; i < total; i++) {
      (function (idx) {
        thumbs[idx].addEventListener("click", function (e) {
          e.preventDefault();
          show(idx, false);
        });
      })(i);
    }

    if (prevBtn) {
      prevBtn.addEventListener("click", function () {
        show(current - 1, false);
      });
    }
    if (nextBtn) {
      nextBtn.addEventListener("click", function () {
        show(current + 1, false);
      });
    }

    root.addEventListener("keydown", function (e) {
      if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
        e.preventDefault();
        var activeEl = document.activeElement;
        var thumbFocused = !!(activeEl && activeEl.hasAttribute && activeEl.hasAttribute("data-gallery-thumb"));
        show(e.key === "ArrowLeft" ? current - 1 : current + 1, thumbFocused);
      }
    });
  }

  function formatLocalDropTime(unixSec) {
    var d = new Date(unixSec * 1000);
    if (isNaN(d.getTime())) return null;
    try {
      if (typeof Intl !== "undefined" && Intl.DateTimeFormat) {
        return new Intl.DateTimeFormat(undefined, {
          dateStyle: "medium",
          timeStyle: "short"
        }).format(d);
      }
    } catch (e) {}
    return d.toLocaleString();
  }

  function formatLocalDropDate(unixSec) {
    var d = new Date(unixSec * 1000);
    if (isNaN(d.getTime())) return null;
    try {
      if (typeof Intl !== "undefined" && Intl.DateTimeFormat) {
        return new Intl.DateTimeFormat(undefined, {
          dateStyle: "medium"
        }).format(d);
      }
    } catch (e) {}
    return d.toLocaleDateString();
  }

  function formatCountdown(remSec) {
    if (remSec <= 0) return "Drop is live now!";
    var days = Math.floor(remSec / 86400);
    var hours = Math.floor((remSec % 86400) / 3600);
    var mins = Math.floor((remSec % 3600) / 60);
    var secs = remSec % 60;
    if (days > 0) {
      return "Opens in " + days + "d " + hours + "h " + mins + "m";
    }
    if (hours > 0) {
      return "Opens in " + hours + "h " + mins + "m " + secs + "s";
    }
    if (mins > 0) {
      return "Opens in " + mins + "m " + secs + "s";
    }
    return "Opens in " + secs + "s";
  }

  function initDropDates() {
    var pills = document.querySelectorAll("[data-drop-date]");
    for (var i = 0; i < pills.length; i++) {
      var ts = parseInt(pills[i].getAttribute("data-drop-date") || "", 10);
      if (!isFinite(ts) || ts <= 0) continue;
      var local = formatLocalDropDate(ts);
      if (local) {
        pills[i].textContent = "Drops " + local;
      }
    }
  }

  function initDropCountdown() {
    var box = document.querySelector("[data-drop-at]");
    if (!box) return;
    var dropAt = parseInt(box.getAttribute("data-drop-at") || "", 10);
    if (!isFinite(dropAt) || dropAt <= 0) return;

    // Anchor countdown to server clock when provided so device clock skew
    // never reveals "Drop is live — reload to buy" early or lags behind.
    var serverNow = parseInt(box.getAttribute("data-server-now") || "", 10);
    var loadedClientSec = Math.floor(Date.now() / 1000);
    var clockOffsetSec = (isFinite(serverNow) && serverNow > 0)
      ? (serverNow - loadedClientSec)
      : 0;
    function syncedNowSec() {
      return Math.floor(Date.now() / 1000) + clockOffsetSec;
    }

    var timeEl = box.querySelector("[data-drop-time]");
    var countEl = box.querySelector("[data-drop-countdown]");
    var readyEl = box.querySelector("[data-drop-ready]");

    var localStr = formatLocalDropTime(dropAt);
    if (timeEl && localStr) {
      timeEl.textContent = localStr;
    }

    var timer = null;
    function stopTimer() {
      if (timer !== null) {
        clearInterval(timer);
        timer = null;
      }
    }
    function tick() {
      var rem = dropAt - syncedNowSec();
      if (rem <= 0) {
        if (countEl) countEl.textContent = "Drop is live now!";
        if (readyEl) readyEl.classList.remove("hidden");
        var wlForm = document.querySelector(".waitlist-form");
        if (wlForm) {
          var wlBox = (wlForm.closest && wlForm.closest(".waitlist-box")) || wlForm;
          wlBox.classList.add("hidden");
        }
        stopTimer();
        return;
      }
      if (countEl) countEl.textContent = formatCountdown(rem);
    }
    function startTimer() {
      stopTimer();
      tick();
      if (dropAt > syncedNowSec()) {
        timer = window.setInterval(tick, 1000);
      }
    }

    startTimer();
    window.addEventListener("pagehide", stopTimer);
    window.addEventListener("pageshow", function () {
      startTimer();
    });
  }

  initGallery();
  initDropDates();
  initDropCountdown();
})();
