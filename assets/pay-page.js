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

    if (prevBtn) prevBtn.classList.remove("hidden");
    if (nextBtn) nextBtn.classList.remove("hidden");

    function show(idx) {
      var next = ((idx % total) + total) % total;
      var target = thumbs[next];
      if (!target) return;
      var src = target.getAttribute("data-src") || target.getAttribute("href") || "";
      if (!src || src.charAt(0) !== "/" || src.indexOf("//") === 0) return;
      current = next;
      hero.setAttribute("src", src);
      for (var i = 0; i < total; i++) {
        var active = i === current;
        thumbs[i].classList.toggle("is-active", active);
        if (active) thumbs[i].setAttribute("aria-current", "true");
        else thumbs[i].removeAttribute("aria-current");
      }
      if (countEl) {
        countEl.textContent = String(current + 1) + " / " + String(total);
      }
    }

    for (var i = 0; i < total; i++) {
      (function (idx) {
        thumbs[idx].addEventListener("click", function (e) {
          e.preventDefault();
          show(idx);
        });
      })(i);
    }

    if (prevBtn) {
      prevBtn.addEventListener("click", function () {
        show(current - 1);
      });
    }
    if (nextBtn) {
      nextBtn.addEventListener("click", function () {
        show(current + 1);
      });
    }

    root.addEventListener("keydown", function (e) {
      if (e.key === "ArrowLeft") {
        e.preventDefault();
        show(current - 1);
      } else if (e.key === "ArrowRight") {
        e.preventDefault();
        show(current + 1);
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

  function initDropCountdown() {
    var box = document.querySelector("[data-drop-at]");
    if (!box) return;
    var dropAt = parseInt(box.getAttribute("data-drop-at") || "", 10);
    if (!isFinite(dropAt) || dropAt <= 0) return;

    var timeEl = box.querySelector("[data-drop-time]");
    var countEl = box.querySelector("[data-drop-countdown]");
    var readyEl = box.querySelector("[data-drop-ready]");

    var localStr = formatLocalDropTime(dropAt);
    if (timeEl && localStr) {
      timeEl.textContent = localStr;
    }

    var timer = null;
    function tick() {
      var nowSec = Math.floor(Date.now() / 1000);
      var rem = dropAt - nowSec;
      if (rem <= 0) {
        if (countEl) countEl.textContent = "Drop is live now!";
        if (readyEl) readyEl.classList.remove("hidden");
        if (timer !== null) {
          clearInterval(timer);
          timer = null;
        }
        return;
      }
      if (countEl) countEl.textContent = formatCountdown(rem);
    }

    tick();
    if (dropAt > Math.floor(Date.now() / 1000)) {
      timer = window.setInterval(tick, 1000);
      window.addEventListener("pagehide", function () {
        if (timer !== null) {
          clearInterval(timer);
          timer = null;
        }
      });
    }
  }

  initGallery();
  initDropCountdown();
})();
