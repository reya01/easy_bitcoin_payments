// Progressive multi-item cart for public Pay Pages (/pay, /pay/{slug}, /pay/cart).
// Zero cookies, zero accounts, zero external dependencies, strict CSP (no innerHTML).
// All totals here are display-only previews; Rust computes the authoritative invoice
// total and enforces availability/stock/currency rules on GET and POST /pay/cart.
(function () {
  "use strict";

  var STORAGE_KEY = "ebp_pay_cart_v1";
  var SLUG_RE = /^[a-z0-9][a-z0-9-]{0,47}$/;
  var MAX_FIAT_MINOR = 900000000000000;
  var DEFAULT_MAX_ITEMS = 20;
  var DEFAULT_MAX_UNITS = 100;

  function storageGet() {
    try {
      return window.sessionStorage ? window.sessionStorage.getItem(STORAGE_KEY) : null;
    } catch (e) {
      return null;
    }
  }

  function storageSet(val) {
    try {
      if (!window.sessionStorage) return;
      if (val === null) window.sessionStorage.removeItem(STORAGE_KEY);
      else window.sessionStorage.setItem(STORAGE_KEY, val);
    } catch (e) {}
  }

  function storageAvailable() {
    try {
      if (!window.sessionStorage) return false;
      var probe = "__ebp_cart_probe__";
      window.sessionStorage.setItem(probe, "1");
      window.sessionStorage.removeItem(probe);
      return true;
    } catch (e) {
      return false;
    }
  }

  function loadCart(maxItems, maxUnits) {
    var capItems = maxItems || DEFAULT_MAX_ITEMS;
    var capUnits = maxUnits || DEFAULT_MAX_UNITS;
    var raw = storageGet();
    if (!raw) return { currency: "", items: [] };
    try {
      var parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object" || !Array.isArray(parsed.items)) {
        return { currency: "", items: [] };
      }
      var cur = typeof parsed.currency === "string" ? parsed.currency.trim().toUpperCase() : "";
      if (!/^[A-Z]{3,4}$/.test(cur)) cur = "";
      var seen = {};
      var items = [];
      var total = 0;
      for (var i = 0; i < parsed.items.length; i++) {
        if (items.length >= capItems) break;
        var it = parsed.items[i];
        if (!it || typeof it !== "object") continue;
        var slug = typeof it.slug === "string" ? it.slug.trim().toLowerCase() : "";
        if (!SLUG_RE.test(slug) || slug === "cart" || seen[slug]) continue;
        var qty = parseInt(it.qty, 10);
        if (!isFinite(qty) || qty < 1) continue;
        var avail = capUnits - total;
        if (avail <= 0) break;
        if (qty > avail) qty = avail;
        seen[slug] = true;
        items.push({ slug: slug, qty: qty });
        total += qty;
      }
      if (!items.length) return { currency: "", items: [] };
      return { currency: cur, items: items };
    } catch (e) {
      return { currency: "", items: [] };
    }
  }

  function saveCart(cart) {
    if (!cart || !cart.items || !cart.items.length) {
      storageSet(null);
      return;
    }
    try {
      storageSet(JSON.stringify({
        currency: (cart.currency || "").toUpperCase(),
        items: cart.items.map(function (it) { return { slug: it.slug, qty: it.qty }; })
      }));
    } catch (e) {}
  }

  function totalCartUnits(cart) {
    var sum = 0;
    for (var i = 0; i < cart.items.length; i++) sum += cart.items[i].qty;
    return sum;
  }

  function findItemIdx(cart, slug) {
    for (var i = 0; i < cart.items.length; i++) {
      if (cart.items[i].slug === slug) return i;
    }
    return -1;
  }

  function encodeSpec(items) {
    var parts = [];
    for (var i = 0; i < items.length; i++) {
      if (items[i].qty > 0) parts.push(items[i].slug + ":" + String(items[i].qty));
    }
    return parts.join(",");
  }

  function cartHref(items) {
    var spec = encodeSpec(items);
    return spec ? ("/pay/cart?i=" + spec) : "/pay/cart";
  }

  function parseUnitMinor(currency, unitStr) {
    var cur = (currency || "").trim().toUpperCase();
    var unit = (unitStr || "").trim();
    if (!cur || !unit) return null;
    if (cur === "SATS" || cur === "JPY") {
      if (!/^\d+$/.test(unit)) return null;
      var n = Number(unit);
      if (!Number.isSafeInteger(n) || n <= 0) return null;
      if (cur === "JPY" && n > MAX_FIAT_MINOR) return null;
      return n;
    }
    var m = /^(\d+)(?:\.(\d{1,2}))?$/.exec(unit);
    if (!m) return null;
    var whole = Number(m[1]);
    if (!Number.isSafeInteger(whole)) return null;
    var fracStr = m[2] || "";
    var frac = fracStr.length === 1
      ? parseInt(fracStr, 10) * 10
      : fracStr.length === 2
        ? parseInt(fracStr, 10)
        : 0;
    var minor = whole * 100 + frac;
    if (!Number.isSafeInteger(minor) || minor <= 0 || minor > MAX_FIAT_MINOR) return null;
    return minor;
  }

  function formatSats(n) {
    return String(n).replace(/\B(?=(\d{3})+(?!\d))/g, ",") + " sats";
  }

  function formatMinor(currency, minor) {
    var cur = (currency || "").trim().toUpperCase();
    if (!Number.isSafeInteger(minor) || minor < 0) return "";
    if (cur === "SATS") return formatSats(minor);
    if (cur === "JPY") return "JPY " + String(minor);
    var maj = Math.floor(minor / 100);
    var rem = minor % 100;
    return cur + " " + String(maj) + "." + (rem < 10 ? "0" : "") + String(rem);
  }

  function clearNode(node) {
    while (node.firstChild) node.removeChild(node.firstChild);
  }

  function mk(tag, cls, text) {
    var el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text !== undefined && text !== null) el.textContent = text;
    return el;
  }

  function itemCountLabel(n) {
    return n === 1 ? "1 item" : (String(n) + " items");
  }

  function parseCap(el, attr, fallback) {
    var v = parseInt((el && el.getAttribute(attr)) || "", 10);
    return (isFinite(v) && v > 0) ? v : fallback;
  }

  // ---------------------------------------------------------------------------
  // Mode 1: Storefront Catalog (/pay)
  // ---------------------------------------------------------------------------
  function initCatalog(grid) {
    if (!storageAvailable()) return;
    var maxItems = parseCap(grid, "data-max-items", DEFAULT_MAX_ITEMS);
    var maxUnits = parseCap(grid, "data-max-units", DEFAULT_MAX_UNITS);
    var bar = document.getElementById("cart-bar");
    var barCount = document.getElementById("cart-bar-count");
    var barTotal = document.getElementById("cart-bar-total");
    var barGo = document.getElementById("cart-bar-go");
    var barClear = document.getElementById("cart-bar-clear");

    var nodes = grid.querySelectorAll("[data-cart-item]");
    var catalog = [];
    var bySlug = {};
    for (var i = 0; i < nodes.length; i++) {
      var el = nodes[i];
      var slug = (el.getAttribute("data-slug") || "").trim().toLowerCase();
      var title = el.getAttribute("data-title") || slug;
      var unit = (el.getAttribute("data-unit") || "").trim();
      var shipRaw = (el.getAttribute("data-shipping") || "").trim();
      var currency = (el.getAttribute("data-currency") || "").trim().toUpperCase();
      var maxQty = parseCap(el, "data-max-qty", 1);
      var href = el.getAttribute("data-href") || ("/pay/" + slug);
      var unitMinor = parseUnitMinor(currency, unit);
      var shippingMinor = shipRaw ? (parseUnitMinor(currency, shipRaw) || 0) : 0;
      if (!SLUG_RE.test(slug) || unitMinor === null) continue;
      var entry = {
        el: el,
        slug: slug,
        title: title,
        unit: unit,
        currency: currency,
        maxQty: maxQty,
        href: href,
        unitMinor: unitMinor,
        shippingMinor: shippingMinor
      };
      catalog.push(entry);
      bySlug[slug] = entry;
    }

    function setItemQty(entry, nextQty) {
      var cart = loadCart(maxItems, maxUnits);
      if (cart.items.length > 0 && cart.currency && cart.currency !== entry.currency) {
        return;
      }
      var idx = findItemIdx(cart, entry.slug);
      var clamped = Math.max(0, Math.min(entry.maxQty, nextQty));
      if (clamped === 0) {
        if (idx >= 0) cart.items.splice(idx, 1);
        if (!cart.items.length) cart.currency = "";
      } else {
        var otherUnits = totalCartUnits(cart) - (idx >= 0 ? cart.items[idx].qty : 0);
        if (otherUnits + clamped > maxUnits) {
          clamped = Math.max(0, maxUnits - otherUnits);
        }
        if (clamped === 0) return;
        if (idx >= 0) {
          cart.items[idx].qty = clamped;
        } else {
          if (cart.items.length >= maxItems) return;
          cart.items.push({ slug: entry.slug, qty: clamped });
        }
        cart.currency = entry.currency;
      }
      saveCart(cart);
      render();
    }

    function render() {
      var active = document.activeElement;
      var focusSlug = "";
      var focusAct = "";
      if (active && grid.contains(active)) {
        var host = active.closest ? active.closest("[data-cart-item]") : null;
        if (host) {
          focusSlug = (host.getAttribute("data-slug") || "").trim().toLowerCase();
          focusAct = active.getAttribute("data-cart-act") || "";
        }
      }

      var cart = loadCart(maxItems, maxUnits);
      // Clamp quantities for items visible in this catalog (e.g. stock dropped).
      var changed = false;
      for (var k = cart.items.length - 1; k >= 0; k--) {
        var known = bySlug[cart.items[k].slug];
        if (known) {
          if (cart.items[k].qty > known.maxQty) {
            cart.items[k].qty = known.maxQty;
            changed = true;
          }
          if (!cart.currency) {
            cart.currency = known.currency;
            changed = true;
          }
        }
      }
      if (changed) saveCart(cart);

      var totalUnits = totalCartUnits(cart);
      var activeCur = cart.items.length > 0 ? cart.currency : "";

      for (var i = 0; i < catalog.length; i++) {
        var item = catalog[i];
        item.el.classList.remove("hidden");
        clearNode(item.el);

        if (activeCur && activeCur !== item.currency) {
          var sep = mk("a", "btn cart-sep-btn", "Buy separately");
          sep.href = item.href;
          sep.setAttribute("data-cart-act", "sep");
          item.el.appendChild(sep);
          item.el.appendChild(mk("span", "cart-cap-hint", "Different currency \u2014 check out separately"));
          continue;
        }

        var idx = findItemIdx(cart, item.slug);
        var qty = idx >= 0 ? cart.items[idx].qty : 0;

        if (qty > 0 && item.maxQty === 1) {
          var row = mk("div", "cart-in-row");
          row.appendChild(mk("span", "cart-in-badge", "\u2713 In cart"));
          var remBtn = mk("button", "cart-remove-btn", "Remove");
          remBtn.type = "button";
          remBtn.setAttribute("data-cart-act", "remove");
          remBtn.setAttribute("aria-label", "Remove " + item.title + " from cart");
          (function (it) {
            remBtn.addEventListener("click", function () { setItemQty(it, 0); });
          })(item);
          row.appendChild(remBtn);
          item.el.appendChild(row);
        } else if (qty > 0) {
          var step = mk("div", "cart-step cart-step-card");
          var dec = mk("button", "cart-step-btn", "\u2212");
          dec.type = "button";
          dec.setAttribute("data-cart-act", "dec");
          dec.setAttribute("aria-label", qty === 1 ? ("Remove " + item.title + " from cart") : ("Decrease quantity of " + item.title));
          var num = mk("span", "cart-step-qty", String(qty));
          var inc = mk("button", "cart-step-btn", "+");
          inc.type = "button";
          inc.setAttribute("data-cart-act", "inc");
          inc.setAttribute("aria-label", "Increase quantity of " + item.title);
          var hitItemCap = qty >= item.maxQty;
          var hitCartCap = totalUnits >= maxUnits;
          if (hitItemCap || hitCartCap) inc.disabled = true;
          (function (it, q) {
            dec.addEventListener("click", function () { setItemQty(it, q - 1); });
            inc.addEventListener("click", function () { setItemQty(it, q + 1); });
          })(item, qty);
          step.appendChild(dec);
          step.appendChild(num);
          step.appendChild(inc);
          item.el.appendChild(step);
          if (hitItemCap) {
            item.el.appendChild(mk("span", "cart-cap-hint", "Max " + String(item.maxQty) + " per order"));
          } else if (hitCartCap) {
            item.el.appendChild(mk("span", "cart-cap-hint", "Cart full (max " + String(maxUnits) + " items)"));
          }
        } else {
          var addBtn = mk("button", "btn cart-add-btn", "+ Add to cart");
          addBtn.type = "button";
          addBtn.setAttribute("data-cart-act", "add");
          if (cart.items.length >= maxItems || totalUnits >= maxUnits) {
            addBtn.disabled = true;
            addBtn.textContent = "Cart full";
            item.el.appendChild(addBtn);
            item.el.appendChild(mk(
              "span",
              "cart-cap-hint",
              cart.items.length >= maxItems
                ? ("Max " + String(maxItems) + " different items")
                : ("Max " + String(maxUnits) + " total items")
            ));
          } else {
            (function (it) {
              addBtn.addEventListener("click", function () { setItemQty(it, 1); });
            })(item);
            item.el.appendChild(addBtn);
          }
        }
      }

      if (focusSlug && bySlug[focusSlug]) {
        var box = bySlug[focusSlug].el;
        var order = focusAct === "add"
          ? ["inc", "dec", "remove", "add"]
          : (focusAct === "inc"
              ? ["inc", "dec", "remove", "add"]
              : (focusAct === "dec" || focusAct === "remove"
                  ? ["dec", "add", "remove", "inc"]
                  : [focusAct, "add", "dec", "inc", "remove"]));
        var nextFocus = null;
        for (var f = 0; f < order.length; f++) {
          if (!order[f]) continue;
          var cand = box.querySelector('[data-cart-act="' + order[f] + '"]:not(:disabled)');
          if (cand) { nextFocus = cand; break; }
        }
        if (!nextFocus) nextFocus = box.querySelector("button:not(:disabled), a");
        if (nextFocus) {
          try { nextFocus.focus({ preventScroll: true }); }
          catch (e) { try { nextFocus.focus(); } catch (e2) {} }
        }
      }

      if (bar) {
        if (totalUnits > 0) {
          bar.classList.remove("hidden");
          document.body.classList.add("has-cart-bar");
          if (barCount) barCount.textContent = itemCountLabel(totalUnits);
          if (barTotal) {
            var allKnown = true;
            var totalMinor = 0;
            var maxShipMinor = 0;
            for (var j = 0; j < cart.items.length; j++) {
              var ci = bySlug[cart.items[j].slug];
              if (!ci || (activeCur && ci.currency !== activeCur)) {
                allKnown = false;
                break;
              }
              totalMinor += ci.unitMinor * cart.items[j].qty;
              if (ci.shippingMinor > maxShipMinor) maxShipMinor = ci.shippingMinor;
            }
            var grandMinor = totalMinor + maxShipMinor;
            var disp = (allKnown && activeCur) ? formatMinor(activeCur, grandMinor) : "";
            var shipDisp = (allKnown && activeCur && maxShipMinor > 0) ? formatMinor(activeCur, maxShipMinor) : "";
            if (disp && shipDisp) {
              barTotal.textContent = " \u00b7 " + disp + " (incl. " + shipDisp + " shipping)";
            } else {
              barTotal.textContent = disp ? (" \u00b7 " + disp) : "";
            }
          }
          if (barGo) barGo.href = cartHref(cart.items);
        } else {
          bar.classList.add("hidden");
          document.body.classList.remove("has-cart-bar");
        }
      }
    }

    if (barClear) {
      barClear.addEventListener("click", function () {
        saveCart({ currency: "", items: [] });
        render();
      });
    }
    window.addEventListener("pageshow", render);
    render();
  }

  // ---------------------------------------------------------------------------
  // Mode 2: Single Item Page (/pay/{slug})
  // ---------------------------------------------------------------------------
  function initSingle(box) {
    if (!storageAvailable()) return;
    var slug = (box.getAttribute("data-slug") || "").trim().toLowerCase();
    var currency = (box.getAttribute("data-currency") || "").trim().toUpperCase();
    var unit = (box.getAttribute("data-unit") || "").trim();
    var maxQty = parseCap(box, "data-max-qty", 1);
    var maxItems = parseCap(box, "data-max-items", DEFAULT_MAX_ITEMS);
    var maxUnits = parseCap(box, "data-max-units", DEFAULT_MAX_UNITS);
    var unitMinor = parseUnitMinor(currency, unit);
    if (!SLUG_RE.test(slug) || unitMinor === null) return;

    var addBtn = document.getElementById("item-add-cart-btn");
    var feedback = document.getElementById("item-cart-feedback");
    var pill = document.getElementById("cart-header-pill");
    var qtySelect = document.getElementById("quantity");
    var paySubmitBtn = document.getElementById("pay-submit-btn");
    var soloDivider = document.getElementById("item-solo-divider");
    if (!addBtn) return;

    box.classList.remove("hidden");

    function updateSoloEmphasis(hasPrimaryCartCta) {
      if (paySubmitBtn) {
        if (hasPrimaryCartCta) paySubmitBtn.classList.remove("primary");
        else paySubmitBtn.classList.add("primary");
      }
      if (soloDivider) {
        if (hasPrimaryCartCta) soloDivider.classList.remove("hidden");
        else soloDivider.classList.add("hidden");
      }
    }

    function updatePill(cart) {
      if (!pill) return;
      var total = totalCartUnits(cart);
      if (total > 0) {
        pill.textContent = "Cart (" + String(total) + ")";
        pill.href = cartHref(cart.items);
        pill.classList.remove("hidden");
      } else {
        pill.classList.add("hidden");
      }
    }

    function showAddedFeedback(cart, leadText) {
      if (!feedback) return;
      clearNode(feedback);
      var total = totalCartUnits(cart);
      var msg = mk("div", "cart-added-msg", leadText);
      var links = mk("div", "cart-added-links");
      if (total > 0) {
        var go = mk("a", "btn primary cart-added-go", "Review cart (" + String(total) + ") & pay \u2192");
        go.href = cartHref(cart.items);
        links.appendChild(go);
      }
      var shop = mk("a", "cart-added-shop", "Continue shopping");
      shop.href = "/pay";
      links.appendChild(shop);
      feedback.appendChild(msg);
      feedback.appendChild(links);
      feedback.classList.remove("hidden");
      updateSoloEmphasis(total > 0);
    }

    function showMismatchFeedback(cart) {
      if (!feedback) return;
      clearNode(feedback);
      var msg = mk(
        "div",
        "cart-added-msg",
        "Your cart has " + cart.currency + " items. Pay for this " + currency + " item below, or clear your cart to start a new " + currency + " cart."
      );
      var links = mk("div", "cart-added-links");
      var resetBtn = mk("button", "btn cart-secondary-btn", "Clear cart & add this");
      resetBtn.type = "button";
      resetBtn.addEventListener("click", function () {
        var desired = qtySelect ? parseInt(qtySelect.value, 10) : 1;
        if (!isFinite(desired) || desired < 1) desired = 1;
        var clamped = Math.min(maxQty, Math.min(maxUnits, desired));
        var fresh = { currency: currency, items: [{ slug: slug, qty: clamped }] };
        saveCart(fresh);
        syncView(true, "\u2713 Added to cart");
      });
      var viewOld = mk("a", "cart-added-shop", "View " + cart.currency + " cart");
      viewOld.href = cartHref(cart.items);
      links.appendChild(resetBtn);
      links.appendChild(viewOld);
      feedback.appendChild(msg);
      feedback.appendChild(links);
      feedback.classList.remove("hidden");
      updateSoloEmphasis(false);
    }

    function syncView(justAdded, noteText) {
      var cart = loadCart(maxItems, maxUnits);
      var idx = findItemIdx(cart, slug);
      var inCart = idx >= 0 ? cart.items[idx].qty : 0;
      var repaired = false;
      if (idx >= 0 && inCart > maxQty) {
        cart.items[idx].qty = maxQty;
        inCart = maxQty;
        repaired = true;
      }
      if (idx >= 0 && !cart.currency) {
        cart.currency = currency;
        repaired = true;
      }
      if (repaired) saveCart(cart);
      updatePill(cart);
      var totalUnits = totalCartUnits(cart);
      var otherUnits = totalUnits - inCart;
      var capForThis = Math.min(maxQty, Math.max(0, maxUnits - otherUnits));

      if (inCart > 0 && cart.currency === currency) {
        if (inCart >= capForThis) {
          addBtn.disabled = true;
          addBtn.textContent = inCart >= maxQty
            ? (maxQty === 1 ? "\u2713 In cart" : ("In cart (" + String(inCart) + " max)"))
            : ("In cart (" + String(inCart) + " \u00b7 cart full)");
        } else {
          addBtn.disabled = false;
          addBtn.textContent = "Add more to cart (" + String(inCart) + " in cart)";
        }
        var lead = noteText
          || (justAdded
              ? "\u2713 Added to cart"
              : (inCart < maxQty && totalUnits >= maxUnits
                  ? ("Cart is limited to " + String(maxUnits) + " total items.")
                  : ("In your cart: " + String(inCart))));
        showAddedFeedback(cart, lead);
      } else if (cart.items.length > 0 && cart.currency === currency && (cart.items.length >= maxItems || totalUnits >= maxUnits)) {
        addBtn.disabled = true;
        addBtn.textContent = "Cart full";
        var fullLead = noteText || (cart.items.length >= maxItems
          ? ("Cart is limited to " + String(maxItems) + " different items.")
          : ("Cart is limited to " + String(maxUnits) + " total items."));
        showAddedFeedback(cart, fullLead);
      } else {
        addBtn.disabled = false;
        addBtn.textContent = "Add to cart";
        if (noteText) {
          showAddedFeedback(cart, noteText);
        } else if (!justAdded && feedback) {
          clearNode(feedback);
          feedback.classList.add("hidden");
          updateSoloEmphasis(false);
        }
      }
    }

    addBtn.addEventListener("click", function () {
      var cart = loadCart(maxItems, maxUnits);
      if (cart.items.length > 0 && cart.currency && cart.currency !== currency) {
        showMismatchFeedback(cart);
        return;
      }
      var desired = qtySelect ? parseInt(qtySelect.value, 10) : 1;
      if (!isFinite(desired) || desired < 1) desired = 1;
      var idx = findItemIdx(cart, slug);
      var curQty = idx >= 0 ? cart.items[idx].qty : 0;
      var otherUnits = totalCartUnits(cart) - curQty;
      if (idx < 0 && cart.items.length >= maxItems) {
        syncView(true, "Cart is limited to " + String(maxItems) + " different items.");
        return;
      }
      var capForThis = Math.min(maxQty, Math.max(0, maxUnits - otherUnits));
      if (curQty >= capForThis) {
        var capMsg = (totalCartUnits(cart) >= maxUnits && curQty < maxQty)
          ? ("Cart is limited to " + String(maxUnits) + " total items.")
          : "Maximum available quantity is already in your cart.";
        syncView(true, capMsg);
        return;
      }
      var nextQty = Math.min(capForThis, curQty + desired);
      var clamped = nextQty < curQty + desired;
      if (idx >= 0) cart.items[idx].qty = nextQty;
      else cart.items.push({ slug: slug, qty: nextQty });
      cart.currency = currency;
      saveCart(cart);
      var addedNote = clamped
        ? ("\u2713 Added \u2014 cart capped at " + String(nextQty) + " (maximum available)")
        : "\u2713 Added to cart";
      syncView(true, addedNote);
    });

    window.addEventListener("pageshow", function () { syncView(false); });
    syncView(false);
  }

  // ---------------------------------------------------------------------------
  // Mode 3: Cart Review & Checkout Page (/pay/cart)
  // ---------------------------------------------------------------------------
  function initCartPage(main) {
    var hadQuery = main.getAttribute("data-had-query") === "1";
    var currency = (main.getAttribute("data-currency") || "").trim().toUpperCase();
    var maxItems = parseCap(main, "data-max-items", DEFAULT_MAX_ITEMS);
    var maxUnits = parseCap(main, "data-max-units", DEFAULT_MAX_UNITS);

    var list = document.getElementById("cart-list");
    var form = document.getElementById("cart-checkout-form");
    var emptyState = document.getElementById("cart-empty-state");
    var itemsInput = document.getElementById("cart-items-input");
    var unitCountEl = document.getElementById("cart-unit-count");
    var breakdownEl = document.getElementById("cart-breakdown");
    var subtotalEl = document.getElementById("cart-subtotal");
    var shippingEl = document.getElementById("cart-shipping");
    var grandTotalEl = document.getElementById("cart-grand-total");
    var shipReqsEl = document.getElementById("cart-ship-reqs");
    var submitBtn = document.getElementById("cart-submit-btn");
    var contactBox = document.getElementById("cart-contact-box");
    var noteWrap = document.getElementById("cart-note-wrap");
    var noteInput = document.getElementById("note");
    var capNote = document.getElementById("cart-cap-note");

    var initialRows = list ? list.querySelectorAll("[data-cart-row]") : [];

    // When payments are temporarily paused, render_cart_html omits the form
    // (and keeps #cart-empty-state hidden). Never redirect or wipe the buyer's
    // saved cart while paused so they can retry once the store resumes.
    var isPaused = main.getAttribute("data-paused") === "1"
      || (initialRows.length === 0 && emptyState && emptyState.classList.contains("hidden"));
    if (isPaused) return;

    window.addEventListener("pageshow", function (e) {
      if (!e || !e.persisted || !storageAvailable()) return;
      var latest = loadCart(maxItems, maxUnits);
      var curSpec = itemsInput ? (itemsInput.value || "") : "";
      if (encodeSpec(latest.items) !== curSpec) {
        // Coordinate with pay-pow.js so its pageshow reload of window.location.href
        // does not override this redirect and resurrect an already-paid ?i=... cart.
        window.__ebpCartReplacing = true;
        window.location.replace(cartHref(latest.items));
      }
    });

    // Hydrate bare /pay/cart from sessionStorage once (never loop when ?i= was
    // already evaluated by the server and all items were removed as unavailable).
    if (!hadQuery && initialRows.length === 0) {
      var stored = loadCart(maxItems, maxUnits);
      if (stored.items.length > 0) {
        window.location.replace(cartHref(stored.items));
        return;
      }
      return;
    }

    if (initialRows.length === 0) {
      // Server evaluated ?i= and zero items survived (e.g. all sold out): sync
      // sessionStorage to empty so stale items don't loop back later.
      saveCart({ currency: "", items: [] });
      return;
    }

    var rows = [];
    for (var i = 0; i < initialRows.length; i++) {
      var rowEl = initialRows[i];
      var slug = (rowEl.getAttribute("data-slug") || "").trim().toLowerCase();
      var title = (rowEl.getAttribute("data-title") || slug).trim();
      var unit = (rowEl.getAttribute("data-unit") || "").trim();
      var shipRaw = (rowEl.getAttribute("data-shipping") || "").trim();
      var shipNote = (rowEl.getAttribute("data-shipping-note") || "").trim();
      var rowCur = (rowEl.getAttribute("data-currency") || currency).trim().toUpperCase();
      var qty = parseCap(rowEl, "data-qty", 1);
      var maxQty = parseCap(rowEl, "data-max-qty", 1);
      var unitMinor = parseUnitMinor(rowCur, unit);
      var shippingMinor = shipRaw ? (parseUnitMinor(rowCur, shipRaw) || 0) : 0;
      if (!SLUG_RE.test(slug) || unitMinor === null) continue;
      if (!currency) currency = rowCur;

      var staticQty = rowEl.querySelector("[data-cart-static-qty]");
      var step = rowEl.querySelector("[data-cart-step]");
      var decBtn = rowEl.querySelector("[data-cart-dec]");
      var incBtn = rowEl.querySelector("[data-cart-inc]");
      var qtySpan = rowEl.querySelector("[data-cart-qty]");
      var lineTotalEl = rowEl.querySelector("[data-cart-line-total]");
      var remBtn = rowEl.querySelector("[data-cart-remove]");

      if (step) {
        step.classList.remove("hidden");
        if (staticQty) staticQty.classList.add("hidden");
      }
      if (remBtn) remBtn.classList.remove("hidden");

      var model = {
        el: rowEl,
        slug: slug,
        title: title,
        currency: rowCur,
        unitMinor: unitMinor,
        shippingMinor: shippingMinor,
        shippingNote: shipNote,
        qty: qty,
        maxQty: maxQty,
        requireContact: rowEl.getAttribute("data-require-contact") === "1",
        allowNote: rowEl.getAttribute("data-allow-note") === "1",
        decBtn: decBtn,
        incBtn: incBtn,
        qtySpan: qtySpan,
        lineTotalEl: lineTotalEl
      };
      rows.push(model);

      (function (m) {
        if (m.decBtn) {
          m.decBtn.addEventListener("click", function () {
            if (m.qty > 1) {
              m.qty -= 1;
              syncCartDom();
            }
          });
        }
        if (m.incBtn) {
          m.incBtn.addEventListener("click", function () {
            var curTotal = 0;
            for (var k = 0; k < rows.length; k++) curTotal += rows[k].qty;
            if (m.qty < m.maxQty && curTotal < maxUnits) {
              m.qty += 1;
              syncCartDom();
            }
          });
        }
        if (remBtn) {
          remBtn.addEventListener("click", function () {
            var pos = rows.indexOf(m);
            if (pos >= 0) rows.splice(pos, 1);
            if (m.el.parentNode) m.el.parentNode.removeChild(m.el);
            syncCartDom();
            var nextFocus = null;
            if (rows.length > 0) {
              var nextRow = rows[Math.min(Math.max(pos, 0), rows.length - 1)].el;
              nextFocus = nextRow.querySelector("[data-cart-remove], .cart-row-title");
            } else if (emptyState) {
              nextFocus = emptyState.querySelector("a");
            }
            if (nextFocus) {
              try { nextFocus.focus({ preventScroll: true }); }
              catch (e) { try { nextFocus.focus(); } catch (e2) {} }
            }
          });
        }
      })(model);
    }

    function syncCartDom() {
      var totalUnits = 0;
      var subtotalMinor = 0;
      var maxShipMinor = 0;
      var anyContact = false;
      var anyNote = false;
      var items = [];
      var shipNoteGroups = [];

      for (var i = 0; i < rows.length; i++) {
        var m = rows[i];
        totalUnits += m.qty;
        subtotalMinor += m.unitMinor * m.qty;
        if (m.shippingMinor > maxShipMinor) maxShipMinor = m.shippingMinor;
        if (m.shippingNote) {
          var foundGroup = null;
          for (var g = 0; g < shipNoteGroups.length; g++) {
            if (shipNoteGroups[g].note === m.shippingNote) {
              foundGroup = shipNoteGroups[g];
              break;
            }
          }
          if (foundGroup) foundGroup.titles.push(m.title);
          else shipNoteGroups.push({ note: m.shippingNote, titles: [m.title] });
        }
        if (m.requireContact) anyContact = true;
        if (m.allowNote) anyNote = true;
        items.push({ slug: m.slug, qty: m.qty });
      }

      for (var j = 0; j < rows.length; j++) {
        var r = rows[j];
        r.el.setAttribute("data-qty", String(r.qty));
        if (r.qtySpan) r.qtySpan.textContent = String(r.qty);
        if (r.lineTotalEl) r.lineTotalEl.textContent = formatMinor(r.currency, r.unitMinor * r.qty);
        if (r.decBtn) r.decBtn.disabled = r.qty <= 1;
        if (r.incBtn) r.incBtn.disabled = r.qty >= r.maxQty || totalUnits >= maxUnits;
      }

      if (items.length === 0) {
        saveCart({ currency: "", items: [] });
        if (itemsInput) itemsInput.value = "";
        if (form) form.classList.add("hidden");
        if (emptyState) emptyState.classList.remove("hidden");
        try { window.history.replaceState(null, "", "/pay/cart"); } catch (e) {}
        return;
      }

      saveCart({ currency: currency, items: items });
      var spec = encodeSpec(items);
      if (itemsInput) itemsInput.value = spec;
      var grandMinor = subtotalMinor + maxShipMinor;
      var subDisp = formatMinor(currency, subtotalMinor);
      var shipDisp = maxShipMinor > 0 ? formatMinor(currency, maxShipMinor) : "";
      var totalDisp = formatMinor(currency, grandMinor);
      if (unitCountEl) unitCountEl.textContent = itemCountLabel(totalUnits);
      if (breakdownEl) {
        if (maxShipMinor > 0 && subDisp && shipDisp) {
          if (subtotalEl) subtotalEl.textContent = subDisp;
          if (shippingEl) shippingEl.textContent = shipDisp;
          breakdownEl.classList.remove("hidden");
        } else {
          breakdownEl.classList.add("hidden");
        }
      }
      if (grandTotalEl && totalDisp) grandTotalEl.textContent = totalDisp;
      if (shipReqsEl) {
        clearNode(shipReqsEl);
        if (shipNoteGroups.length > 0) {
          for (var ng = 0; ng < shipNoteGroups.length; ng++) {
            var lineText = shipNoteGroups.length === 1
              ? shipNoteGroups[ng].note
              : (shipNoteGroups[ng].titles.join(", ") + ": " + shipNoteGroups[ng].note);
            shipReqsEl.appendChild(mk("p", "", lineText));
          }
          shipReqsEl.classList.remove("hidden");
        } else {
          shipReqsEl.classList.add("hidden");
        }
      }
      if (submitBtn && totalDisp) submitBtn.textContent = "Pay " + totalDisp + " with Bitcoin";

      if (contactBox) {
        contactBox.disabled = !anyContact;
        if (anyContact) contactBox.classList.remove("hidden");
        else contactBox.classList.add("hidden");
        var contactHint = document.getElementById("cart-contact-hint");
        if (contactHint) {
          var purpose = (maxShipMinor > 0 || shipNoteGroups.length > 0)
            ? "The seller will use this to coordinate shipping and fulfill your order; automatically deleted after 90 days."
            : "Used only to fulfill your order and automatically deleted after 90 days.";
          contactHint.textContent = "For X, enter your @handle. For Nostr, enter your npub1\u2026 that can be contacted via White Noise chat. " + purpose;
        }
      }
      if (noteWrap) {
        if (noteInput) noteInput.disabled = !anyNote;
        if (anyNote) noteWrap.classList.remove("hidden");
        else noteWrap.classList.add("hidden");
        var noteShipHint = document.getElementById("note-ship-hint");
        if (noteShipHint) {
          if (maxShipMinor > 0 || shipNoteGroups.length > 0) noteShipHint.classList.remove("hidden");
          else noteShipHint.classList.add("hidden");
        }
      }
      if (capNote) {
        if (totalUnits >= maxUnits) {
          capNote.textContent = "Maximum " + String(maxUnits) + " total items per checkout reached.";
          capNote.classList.remove("hidden");
        } else {
          capNote.textContent = "";
          capNote.classList.add("hidden");
        }
      }
      try { window.history.replaceState(null, "", cartHref(items)); } catch (e) {}
    }

    syncCartDom();
  }

  function initHeaderPillOnly() {
    var pill = document.getElementById("cart-header-pill");
    if (!pill || !storageAvailable()) return;
    function syncPill() {
      var cart = loadCart(DEFAULT_MAX_ITEMS, DEFAULT_MAX_UNITS);
      var total = totalCartUnits(cart);
      if (total > 0) {
        pill.textContent = "Cart (" + String(total) + ")";
        pill.href = cartHref(cart.items);
        pill.classList.remove("hidden");
      } else {
        pill.classList.add("hidden");
      }
    }
    window.addEventListener("pageshow", syncPill);
    syncPill();
  }

  function initOpenLimitLink() {
    var errEl = document.getElementById("pay-open-limit-err");
    if (!errEl || errEl.getAttribute("data-open-limit") !== "1" || !storageAvailable()) return;
    try {
      var raw = window.sessionStorage.getItem("ebp_last_open_invoice_v1");
      if (!raw) return;
      var info = JSON.parse(raw);
      if (!info || typeof info.url !== "string" || !/^\/i\/[a-z0-9_-]+$/i.test(info.url)) return;
      var nowSec = Math.floor(Date.now() / 1000);
      if (info.exp && Number(info.exp) > 0 && nowSec >= Number(info.exp)) {
        window.sessionStorage.removeItem("ebp_last_open_invoice_v1");
        return;
      }
      var wrap = mk("p", "open-limit-action");
      var link = mk("a", "btn primary", "Return to your open payment \u2192");
      link.href = info.url;
      wrap.appendChild(link);
      errEl.appendChild(wrap);
    } catch (e) {}
  }

  var catalogGrid = document.querySelector('[data-cart-catalog="1"]');
  if (catalogGrid) initCatalog(catalogGrid);

  var singleBox = document.querySelector("[data-cart-single]");
  if (singleBox) initSingle(singleBox);

  var cartMain = document.querySelector('[data-cart-page="1"]');
  if (cartMain) initCartPage(cartMain);

  if (!catalogGrid && !singleBox && !cartMain) initHeaderPillOnly();
  initOpenLimitLink();
})();
