/* Easy Bitcoin Payments — optional self-hosted Pay Page button embed (v1).
 * Display-only, zero dependencies, zero third-party requests, zero tracking.
 *
 * Works with:
 *   1. Plain Pay Page button links (`<a href=".../pay/<slug>" data-ebp-pay="<slug>">`)
 *   2. Optional panel mode (`data-ebp-mode="panel"`) — shows an accessible checkout
 *      handoff panel naming the verified EBP server hostname before opening checkout
 *      in a new tab (`noopener noreferrer`), keeping EBP's clickjacking protection
 *      (`X-Frame-Options: DENY` and `frame-ancestors 'none'`) intact.
 *   3. Declarative containers (`<div data-ebp-pay="<slug>" data-ebp-label="..."></div>`)
 *
 * Forward-compatible contract: unknown `data-ebp-*` attributes are ignored so
 * future 1.x releases can add optional attributes without breaking v1 snippets.
 */
(function () {
  "use strict";

  var SLUG_RE = /^[a-z0-9][a-z0-9-]{0,63}$/;
  var HEX_RE = /^#[0-9a-f]{6}$/i;
  var DEFAULT_BG = "#ff8a00";

  function isLoopbackHost(host) {
    var h = String(host || "").toLowerCase();
    return h === "localhost" || h === "127.0.0.1" || h === "[::1]" || h === "::1";
  }

  function resolveOrigin() {
    var script = document.currentScript;
    if (!script || !script.src) {
      var list = document.querySelectorAll('script[src*="/assets/embed.js"]');
      script = list.length ? list[list.length - 1] : null;
    }
    if (!script || !script.src) return null;
    try {
      var u = new URL(script.src, window.location.href);
      if (u.protocol === "https:" || (u.protocol === "http:" && isLoopbackHost(u.hostname))) {
        return u.origin;
      }
    } catch (_) {
      return null;
    }
    return null;
  }

  var ORIGIN = resolveOrigin();
  if (!ORIGIN) return;

  // Idempotency guard: merchants who paste two or more Pay Page button snippets
  // onto the same page include this script tag multiple times. Reuse the first
  // instance so modal state and window.EbpEmbed.close() stay unified.
  if (window.EbpEmbed && window.EbpEmbed.origin === ORIGIN && typeof window.EbpEmbed.enhance === "function") {
    if (document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", function () { window.EbpEmbed.enhance(document); });
    } else {
      window.EbpEmbed.enhance(document);
    }
    return;
  }

  var ORIGIN_HOST = (function () {
    try {
      return new URL(ORIGIN).host;
    } catch (_) {
      return ORIGIN;
    }
  })();

  function cleanLabel(raw) {
    var s = String(raw == null ? "" : raw)
      .replace(/[\u0000-\u001f\u007f]/g, "")
      .replace(/\s+/g, " ")
      .trim();
    return s ? s.slice(0, 60) : "Pay with Bitcoin";
  }

  function wcagLum(hex) {
    var n = parseInt(hex.slice(1), 16);
    var lin = function (b) {
      var c = b / 255;
      return c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
    };
    return 0.2126 * lin((n >> 16) & 255) + 0.7152 * lin((n >> 8) & 255) + 0.0722 * lin(n & 255);
  }

  var DARK_INK_L = wcagLum("#1d1530");

  function buttonColors(hex) {
    var bg = hex && HEX_RE.test(hex) ? hex.toLowerCase() : DEFAULT_BG;
    var l = wcagLum(bg);
    var vsWhite = (1.0 + 0.05) / (l + 0.05);
    var vsDark = (l + 0.05) / (DARK_INK_L + 0.05);
    return { bg: bg, fg: vsWhite >= vsDark ? "#ffffff" : "#1d1530" };
  }

  function lightBorder(bgHex) {
    return wcagLum(bgHex) > 0.78 ? "1.5px solid rgba(29, 21, 48, 0.22)" : "0";
  }

  function styleButton(node, colorHex) {
    var cols = buttonColors(colorHex);
    node.style.display = "inline-block";
    node.style.padding = "12px 20px";
    node.style.background = cols.bg;
    node.style.color = cols.fg;
    node.style.fontFamily = "system-ui,-apple-system,sans-serif";
    node.style.fontWeight = "600";
    node.style.fontSize = "16px";
    node.style.lineHeight = "1.2";
    node.style.borderRadius = "10px";
    node.style.border = lightBorder(cols.bg);
    node.style.textDecoration = "none";
    node.style.cursor = "pointer";
  }

  function payUrlFor(slug) {
    if (!SLUG_RE.test(slug)) return null;
    return ORIGIN + "/pay/" + slug;
  }

  var activeOverlay = null;
  var activeTrigger = null;
  var activeFocusables = [];
  var panelSeq = 0;

  function closePanel(restoreFocus) {
    var shouldRestore = restoreFocus !== false;
    if (activeOverlay && activeOverlay.parentNode) {
      activeOverlay.parentNode.removeChild(activeOverlay);
    }
    activeOverlay = null;
    activeFocusables = [];
    var trig = activeTrigger;
    activeTrigger = null;
    if (shouldRestore && trig && typeof trig.focus === "function") {
      try { trig.focus(); } catch (_) {}
    }
  }

  function openPanel(url, label, colorHex, trigger) {
    closePanel(false);
    activeTrigger = trigger || null;

    var cols = buttonColors(colorHex);
    var dark = !!(window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches);
    var surface = dark ? "#211846" : "#ffffff";
    var ink = dark ? "#fff8ec" : "#1d1530";
    var muted = dark ? "#c4bbd8" : "#5c5470";
    var line = dark ? "#8f80d8" : "#1d1530";
    var soft = dark ? "#4a3d7a" : "#d0cadb";
    var titleId = "ebp-embed-title-" + (++panelSeq);
    var overlay = document.createElement("div");
    overlay.setAttribute("data-ebp-panel-overlay", "1");
    overlay.style.position = "fixed";
    overlay.style.inset = "0";
    overlay.style.zIndex = "2147483647";
    overlay.style.background = "rgba(18, 8, 34, 0.72)";
    overlay.style.display = "flex";
    overlay.style.alignItems = "center";
    overlay.style.justifyContent = "center";
    overlay.style.padding = "16px";
    overlay.style.boxSizing = "border-box";

    var dialog = document.createElement("div");
    dialog.setAttribute("role", "dialog");
    dialog.setAttribute("aria-modal", "true");
    dialog.setAttribute("aria-labelledby", titleId);
    dialog.style.background = surface;
    dialog.style.color = ink;
    dialog.style.borderRadius = "16px";
    dialog.style.border = "2px solid " + line;
    dialog.style.boxShadow = "0 18px 48px rgba(0, 0, 0, 0.35)";
    dialog.style.maxWidth = "400px";
    dialog.style.width = "100%";
    dialog.style.maxHeight = "calc(100vh - 32px)";
    dialog.style.overflowY = "auto";
    dialog.style.padding = "22px";
    dialog.style.boxSizing = "border-box";
    dialog.style.fontFamily = "system-ui,-apple-system,sans-serif";
    dialog.style.textAlign = "left";

    var head = document.createElement("div");
    head.style.display = "flex";
    head.style.alignItems = "center";
    head.style.justifyContent = "space-between";
    head.style.gap = "12px";
    head.style.marginBottom = "12px";

    var title = document.createElement("h2");
    title.id = titleId;
    title.textContent = label;
    title.style.margin = "0";
    title.style.color = ink;
    title.style.fontSize = "20px";
    title.style.lineHeight = "1.25";
    title.style.fontWeight = "700";
    title.style.overflowWrap = "anywhere";

    var closeBtn = document.createElement("button");
    closeBtn.type = "button";
    closeBtn.textContent = "\u00d7";
    closeBtn.setAttribute("aria-label", "Close");
    closeBtn.style.background = "transparent";
    closeBtn.style.color = ink;
    closeBtn.style.border = "1.5px solid " + soft;
    closeBtn.style.borderRadius = "8px";
    closeBtn.style.width = "44px";
    closeBtn.style.height = "44px";
    closeBtn.style.padding = "0";
    closeBtn.style.margin = "0";
    closeBtn.style.flexShrink = "0";
    closeBtn.style.fontFamily = "inherit";
    closeBtn.style.fontSize = "22px";
    closeBtn.style.lineHeight = "1";
    closeBtn.style.cursor = "pointer";
    closeBtn.addEventListener("click", function () { closePanel(true); });

    head.appendChild(title);
    head.appendChild(closeBtn);
    dialog.appendChild(head);

    var hostLine = document.createElement("p");
    hostLine.textContent = "Opens directly on " + ORIGIN_HOST + " (Lightning or Ark).";
    hostLine.style.margin = "0 0 8px";
    hostLine.style.color = ink;
    hostLine.style.fontSize = "15px";
    hostLine.style.lineHeight = "1.45";
    hostLine.style.fontWeight = "600";
    hostLine.style.overflowWrap = "anywhere";
    dialog.appendChild(hostLine);

    var note = document.createElement("p");
    note.textContent = "No account and no tracking. Check the browser address bar after opening.";
    note.style.margin = "0 0 18px";
    note.style.fontSize = "14px";
    note.style.lineHeight = "1.45";
    note.style.color = muted;
    dialog.appendChild(note);

    var actions = document.createElement("div");
    actions.style.display = "flex";
    actions.style.flexWrap = "wrap";
    actions.style.gap = "10px";

    var go = document.createElement("a");
    go.href = url;
    go.target = "_blank"; go.rel = "noopener noreferrer";
    go.textContent = "Continue to Bitcoin checkout";
    go.setAttribute("data-ebp-panel-go", "1");
    go.style.display = "inline-flex";
    go.style.alignItems = "center";
    go.style.justifyContent = "center";
    go.style.minHeight = "44px";
    go.style.padding = "10px 18px";
    go.style.boxSizing = "border-box";
    go.style.textAlign = "center";
    go.style.lineHeight = "1.25";
    go.style.borderRadius = "10px";
    go.style.border = lightBorder(cols.bg);
    go.style.background = cols.bg;
    go.style.color = cols.fg;
    go.style.fontWeight = "700";
    go.style.fontSize = "15px";
    go.style.textDecoration = "none";
    go.style.flex = "1 1 auto";
    go.addEventListener("click", function () {
      window.setTimeout(function () { closePanel(false); }, 50);
    });

    var cancel = document.createElement("button");
    cancel.type = "button";
    cancel.textContent = "Cancel";
    cancel.style.minHeight = "44px";
    cancel.style.padding = "0 16px";
    cancel.style.margin = "0";
    cancel.style.fontFamily = "inherit";
    cancel.style.borderRadius = "10px";
    cancel.style.border = "1.5px solid " + soft;
    cancel.style.background = surface;
    cancel.style.color = ink;
    cancel.style.fontWeight = "600";
    cancel.style.fontSize = "15px";
    cancel.style.cursor = "pointer";
    cancel.addEventListener("click", function () { closePanel(true); });

    actions.appendChild(go);
    actions.appendChild(cancel);
    dialog.appendChild(actions);

    overlay.addEventListener("click", function (ev) {
      if (ev.target === overlay) closePanel(true);
    });

    overlay.appendChild(dialog);
    document.body.appendChild(overlay);
    activeOverlay = overlay;
    activeFocusables = [closeBtn, go, cancel];
    try { go.focus(); } catch (_) {}
  }

  document.addEventListener("keydown", function (ev) {
    if (!activeOverlay) return;
    if (ev.key === "Escape") {
      closePanel(true);
      return;
    }
    if (ev.key === "Tab" && activeFocusables.length > 0) {
      var first = activeFocusables[0];
      var last = activeFocusables[activeFocusables.length - 1];
      var cur = document.activeElement;
      if (ev.shiftKey) {
        if (cur === first || activeFocusables.indexOf(cur) === -1) {
          ev.preventDefault();
          try { last.focus(); } catch (_) {}
        }
      } else if (cur === last || activeFocusables.indexOf(cur) === -1) {
        ev.preventDefault();
        try { first.focus(); } catch (_) {}
      }
    }
  });

  function enhanceElement(el) {
    if (!el || el.getAttribute("data-ebp-enhanced") === "1") return;
    var slug = String(el.getAttribute("data-ebp-pay") || "").trim();
    var url = payUrlFor(slug);
    if (!url) return;

    el.setAttribute("data-ebp-enhanced", "1");
    var mode = String(el.getAttribute("data-ebp-mode") || "").trim().toLowerCase();
    var colorHex = el.getAttribute("data-ebp-color") || "";
    var label = cleanLabel(el.getAttribute("data-ebp-label") || el.textContent);
    var tag = el.tagName ? el.tagName.toUpperCase() : "";

    if (tag === "A") {
      // Always pin href to the canonical validated /pay/<slug> URL on our own origin.
      el.setAttribute("href", url);
      var targetVal = String(el.getAttribute("target") || "").trim().toLowerCase();
      if (targetVal && targetVal !== "_self") {
        el.setAttribute("rel", "noopener noreferrer");
      }
      if (mode === "panel") {
        el.addEventListener("click", function (ev) {
          // Let modifier-clicks (new tab / middle click) work normally.
          if (ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey || ev.button !== 0) return;
          ev.preventDefault();
          openPanel(url, label, colorHex, el);
        });
      }
      return;
    }

    // Declarative non-anchor container (e.g. `<div data-ebp-pay="coffee"></div>`):
    // render a real accessible link inside it so it degrades cleanly without popups.
    var link = document.createElement("a");
    link.href = url;
    link.target = "_blank"; link.rel = "noopener noreferrer";
    link.textContent = label;
    if (!el.hasAttribute("data-ebp-unstyled")) {
      styleButton(link, colorHex);
    }
    if (mode === "panel") {
      link.addEventListener("click", function (ev) {
        if (ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey || ev.button !== 0) return;
        ev.preventDefault();
        openPanel(url, label, colorHex, link);
      });
    }
    while (el.firstChild) el.removeChild(el.firstChild);
    el.appendChild(link);
  }

  function enhanceAll(root) {
    var scope = root && typeof root.querySelectorAll === "function" ? root : document;
    var nodes = scope.querySelectorAll("[data-ebp-pay]");
    for (var i = 0; i < nodes.length; i++) {
      enhanceElement(nodes[i]);
    }
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", function () { enhanceAll(document); });
  } else {
    enhanceAll(document);
  }

  window.EbpEmbed = Object.freeze({
    version: 1,
    origin: ORIGIN,
    enhance: enhanceAll,
    close: closePanel
  });
})();
