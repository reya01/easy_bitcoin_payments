#!/usr/bin/env python3
"""Playwright E2E tests for the lean multi-item Pay Page storefront cart.

Tests `/assets/pay-cart.js`, `/assets/pay.css`, and `/assets/checkout.js` under
EBP's exact strict Content-Security-Policy (read from `src/routes/mod.rs`):
  1. `/pay` storefront catalog: `+ Add to cart`, `− qty +` steppers, maxQty=1
     `In cart / Remove`, sticky `#cart-bar` totals/Clear, and mixed-currency
     automatic `Buy separately` fallback (390px mobile, zero horizontal overflow).
  2. `/pay/{slug}` single-item page: `Add to cart`, live `Cart (N)` header pill,
     quantity dropdown integration, and calm currency-mismatch `Clear cart & add this`.
  3. `/pay/cart` review & checkout page: bare `/pay/cart` hydration from
     `sessionStorage`, in-place `−`/`+`/`Remove` preserving typed email & note,
     hiding contact/note sections when remaining items don't need them, and empty
     cart `Browse items` fallback.
  4. All-sold-out `/pay/cart?i=...` (`data-had-query="1"`) clears stale
     `sessionStorage` cleanly with zero redirect loop.
  5. Checkout `/i/{id}` preserves `sessionStorage` cart while pending (Back link
     -> `/pay/cart`) and clears it ONLY once paid (Back link -> `/pay`).
  6. Zero-JS progressive enhancement: `.card-actions`, `.cart-step`, and
     `.cart-remove-btn` stay hidden when JavaScript is disabled, leaving clean
     clickable cards and a working SSR checkout form.

Run: python3 tests/e2e/pay_cart.py
"""
import json
import os
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

from playwright.sync_api import sync_playwright
from page_assets import HEADERS, ROOT, watch_csp

PAY_CSS = open(os.path.join(ROOT, "assets", "pay.css"), "rb").read()
PAY_CART_JS = open(os.path.join(ROOT, "assets", "pay-cart.js"), "rb").read()
PAY_QTY_JS = open(os.path.join(ROOT, "assets", "pay-qty.js"), "rb").read()
PAY_PAGE_JS = open(os.path.join(ROOT, "assets", "pay-page.js"), "rb").read()
CHECKOUT_HTML = open(os.path.join(ROOT, "assets", "checkout.html"), "rb").read()
CHECKOUT_CSS = open(os.path.join(ROOT, "assets", "checkout.css"), "rb").read()
CHECKOUT_JS = open(os.path.join(ROOT, "assets", "checkout.js"), "rb").read()
TINY_PNG = bytes([
    0x89, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
    8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 10, 73, 68, 65, 84, 0x78, 0x9C, 0x63,
    0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0, 0, 0, 0, 73, 69,
    78, 68, 0xAE, 0x42, 0x60, 0x82,
])


CATALOG_HTML = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="color-scheme" content="light dark">
<title>Pay Roast &amp; Press</title>
<link rel="stylesheet" href="/assets/pay.css">
</head>
<body>
<main class="store-main">
<article class="sheet">
<header><div class="brand"><span class="dot" aria-hidden="true"></span><div><h1>Roast &amp; Press</h1><div class="sub">Pay with Bitcoin (Lightning or Ark)</div></div></div></header>
<div class="catalog-grid" data-cart-catalog="1" data-max-items="20" data-max-units="100">
<article class="catalog-card catalog-card-rich">
  <a class="card-link" href="/pay/coffee"><div class="card-body"><strong>Coffee Beans</strong><span class="item-desc">Fresh dark roast</span><div class="card-meta"><span class="pill">USD 19.99</span><span class="pill pill-stock">3 left</span></div></div></a>
  <div class="card-actions hidden" data-cart-item data-slug="coffee" data-title="Coffee Beans" data-unit="19.99" data-currency="USD" data-max-qty="3" data-href="/pay/coffee"><button type="button" class="btn cart-add-btn">+ Add to cart</button></div>
</article>
<article class="catalog-card catalog-card-rich">
  <a class="card-link" href="/pay/mug"><div class="card-body"><strong>Bitcoin Mug</strong><span class="item-desc">Ceramic 12oz</span><div class="card-meta"><span class="pill">USD 15.01</span><span class="pill pill-stock">Only 1 left</span></div></div></a>
  <div class="card-actions hidden" data-cart-item data-slug="mug" data-title="Bitcoin Mug" data-unit="15.01" data-currency="USD" data-max-qty="1" data-href="/pay/mug"><button type="button" class="btn cart-add-btn">+ Add to cart</button></div>
</article>
<article class="catalog-card catalog-card-rich">
  <a class="card-link" href="/pay/tea"><div class="card-body"><strong>Euro Tea</strong><div class="card-meta"><span class="pill">EUR 10.00</span></div></div></a>
  <div class="card-actions hidden" data-cart-item data-slug="tea" data-title="Euro Tea" data-unit="10.00" data-currency="EUR" data-max-qty="5" data-href="/pay/tea"><button type="button" class="btn cart-add-btn">+ Add to cart</button></div>
</article>
<article class="catalog-card catalog-card-rich">
  <a class="card-link" href="/pay/poster"><div class="card-body"><strong>Signed Poster</strong><span class="item-desc">Heavy stock</span><div class="card-meta"><span class="pill">USD 20.00</span><span class="card-ship">+ USD 5.00 flat shipping</span></div></div></a>
  <div class="card-actions hidden" data-cart-item data-slug="poster" data-title="Signed Poster" data-unit="20.00" data-shipping="5.00" data-currency="USD" data-max-qty="5" data-href="/pay/poster"><button type="button" class="btn cart-add-btn">+ Add to cart</button></div>
</article>
<article class="catalog-card catalog-card-rich">
  <a class="card-link" href="/pay/hoodie"><div class="card-body"><strong>Bitcoin Hoodie</strong><span class="item-desc">Midweight fleece</span><div class="card-meta"><span class="pill">USD 45.00</span><span class="card-ship">+ USD 8.00 flat shipping</span></div></div></a>
  <div class="card-actions hidden" data-cart-item data-slug="hoodie" data-title="Bitcoin Hoodie" data-unit="45.00" data-shipping="8.00" data-currency="USD" data-max-qty="3" data-href="/pay/hoodie"><button type="button" class="btn cart-add-btn">+ Add to cart</button></div>
</article>
<article class="catalog-card catalog-card-rich">
  <a class="card-link" href="/pay/tips"><div class="card-body"><strong>Tip Jar</strong><div class="card-meta"><span class="pill">Choose amount</span></div></div></a>
</article>
</div>
<footer><span>Bitcoin payments cannot be reversed.</span><span>Powered by Easy Bitcoin Payments</span></footer>
</article>
</main>
<div id="cart-bar" class="cart-bar hidden" role="region" aria-label="Shopping cart">
<div class="cart-bar-inner">
<div class="cart-bar-summary"><strong id="cart-bar-count">0 items</strong><span id="cart-bar-total" class="cart-bar-total"></span></div>
<div class="cart-bar-actions"><button type="button" id="cart-bar-clear" class="cart-clear-link">Clear</button><a id="cart-bar-go" class="btn primary cart-go-btn" href="/pay/cart">Review &amp; pay →</a></div>
</div>
</div>
<script src="/assets/pay-cart.js" defer></script>
</body>
</html>"""


def single_item_html(slug, title, unit, currency, max_qty, allow_qty, shipping=None, shipping_note=None, cart_enabled=True, open_limit_err=False):
    qty_block = ""
    ship_attr = f' data-shipping="{shipping}"' if shipping else ""
    ship_note = f'<div class="ship-note">+ {currency} {shipping} flat shipping (once per order)</div>' if shipping else ""
    ship_reqs = f'<div class="ship-reqs">{shipping_note}</div>' if shipping_note else ""
    cart_box = (
        f'<div id="item-cart-box" class="item-cart-box hidden" data-cart-single data-slug="{slug}" data-title="{title}" data-unit="{unit}" data-currency="{currency}" data-max-qty="{max_qty}" data-max-items="20" data-max-units="100">'
        f'<button type="button" class="btn cart-secondary-btn" id="item-add-cart-btn">Add to cart</button>'
        f'<div id="item-cart-feedback" class="cart-added-box hidden" role="status" aria-live="polite"></div>'
        f'</div>'
        f'<div id="item-solo-divider" class="contact-or hidden"><span>or buy just this item now</span></div>'
    ) if cart_enabled else ""
    err_html = (
        '<div class="err" id="pay-open-limit-err" data-open-limit="1" role="alert">You already have several open unpaid payment requests on this connection. Finish paying one or wait about 10 minutes for the oldest one to expire before starting another.</div>'
    ) if open_limit_err else ""
    if allow_qty and max_qty > 1:
        opts = "".join(f'<option value="{q}">{q}</option>' for q in range(1, max_qty + 1))
        qty_block = (
            f'<div class="amt-box" data-unit="{unit}" data-currency="{currency}"{ship_attr}>'
            f'<div class="amt-lbl">Price each</div><div class="amt">{currency} {unit}</div>'
            f'{ship_note}{ship_reqs}'
            f'<div class="amt-total" id="qty-total" aria-live="polite"></div></div>'
            f'<label class="lbl" for="quantity">Quantity</label>'
            f'<select id="quantity" name="quantity">{opts}</select>'
            f'{cart_box}'
            f'<button class="btn primary" id="pay-submit-btn" type="submit">Pay with Bitcoin</button>'
        )
        qty_js = '<script src="/assets/pay-qty.js" defer></script>'
    else:
        qty_block = (
            f'<div class="amt-box"><div class="amt-lbl">Amount</div>'
            f'<div class="amt">{currency} {unit}</div>{ship_note}{ship_reqs}</div>'
            f'{cart_box}'
            f'<button class="btn primary" id="pay-submit-btn" type="submit">Pay {currency} {unit} with Bitcoin</button>'
        )
        qty_js = ""
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>{title} — Roast &amp; Press</title>
<link rel="stylesheet" href="/assets/pay.css">
</head>
<body>
<main>
<article class="sheet">
<header><div class="brand"><span class="dot" aria-hidden="true"></span><div><h1>Roast &amp; Press</h1><div class="sub">Bitcoin payment (Lightning or Ark)</div></div></div></header>
<div class="back-catalog-wrap cart-top-row"><a class="back-catalog" href="/pay">← All items</a><a id="cart-header-pill" class="cart-pill hidden" href="/pay/cart">Cart (0)</a></div>
<h2 class="title">{title}</h2>
{err_html}
<form method="post" action="/pay/{slug}">
{qty_block}
</form>
<footer><span>No account or tracking.</span><span>Easy Bitcoin Payments</span></footer>
</article>
</main>
{qty_js}
<script src="/assets/pay-cart.js" defer></script>
</body>
</html>"""


LONG_SLUG = "a" * 48

ITEMS_META = {
    "coffee": ("Coffee Beans", "19.99", "USD", 1999, 3, True, True, None, 0, None),
    "mug": ("Bitcoin Mug", "15.01", "USD", 1501, 1, False, False, None, 0, None),
    "tea": ("Euro Tea", "10.00", "EUR", 1000, 5, False, False, None, 0, None),
    "poster": ("Signed Poster", "20.00", "USD", 2000, 5, True, True, "5.00", 500, "We only ship to the continental 48 US states — email for elsewhere."),
    "hoodie": ("Bitcoin Hoodie", "45.00", "USD", 4500, 3, True, False, "8.00", 800, "Ships worldwide via tracked post."),
    LONG_SLUG: ("Long Slug Item", "5.00", "USD", 500, 100, False, False, None, 0, None),
}


def render_cart_page(spec, paused=False):
    had_query = bool(spec.strip())
    rows_html = []
    notices = []
    pairs = []
    ship_note_groups = []
    subtotal_minor = 0
    max_ship_minor = 0
    total_units = 0
    cur = ""
    any_contact = False
    any_note = False

    for seg in [s.strip() for s in spec.split(",") if s.strip()]:
        slug, qty_s = (seg.split(":", 1) + ["1"])[:2]
        slug = slug.strip().lower()
        qty = max(1, int(qty_s)) if qty_s.strip().isdigit() else 1
        if slug not in ITEMS_META:
            notices.append(f"Item ({slug}) is sold out and was removed from your cart.")
            continue
        title, unit, item_cur, unit_minor, max_qty, req_c, allow_n, ship_str, ship_minor, ship_note_str = ITEMS_META[slug]
        if cur and cur != item_cur:
            notices.append(f"{title} uses {item_cur} and was skipped.")
            continue
        cur = item_cur
        qty = min(qty, max_qty)
        line_minor = unit_minor * qty
        subtotal_minor += line_minor
        if ship_minor > max_ship_minor:
            max_ship_minor = ship_minor
        if ship_note_str:
            existing = next((g for g in ship_note_groups if g[0] == ship_note_str), None)
            if existing is not None:
                existing[1].append(title)
            else:
                ship_note_groups.append((ship_note_str, [title]))
        total_units += qty
        any_contact = any_contact or req_c
        any_note = any_note or allow_n
        pairs.append(f"{slug}:{qty}")
        line_disp = f"{cur} {line_minor // 100}.{line_minor % 100:02d}"
        ship_attr = f' data-shipping="{ship_str}"' if ship_str else ""
        ship_note_attr = f' data-shipping-note="{ship_note_str}"' if ship_note_str else ""
        ship_meta = f" · + {cur} {ship_str} flat shipping" if ship_str else ""
        step_html = ""
        if max_qty > 1:
            dec_dis = " disabled" if qty <= 1 else ""
            inc_dis = " disabled" if qty >= max_qty else ""
            step_html = (
                f'<div class="cart-step hidden" data-cart-step>'
                f'<button type="button" class="cart-step-btn" data-cart-dec aria-label="Decrease quantity of {title}"{dec_dis}>−</button>'
                f'<span class="cart-step-qty" data-cart-qty>{qty}</span>'
                f'<button type="button" class="cart-step-btn" data-cart-inc aria-label="Increase quantity of {title}"{inc_dis}>+</button>'
                f"</div>"
            )
        rows_html.append(
            f'<div class="cart-row" data-cart-row data-slug="{slug}" data-title="{title}" data-unit="{unit}"{ship_attr}{ship_note_attr} data-currency="{cur}" '
            f'data-qty="{qty}" data-max-qty="{max_qty}" data-require-contact="{1 if req_c else 0}" data-allow-note="{1 if allow_n else 0}">'
            f'<div class="cart-row-info"><a class="cart-row-title" href="/pay/{slug}">{title}</a>'
            f'<div class="cart-row-meta">{cur} {unit} each{ship_meta}</div></div>'
            f'<div class="cart-row-ctrl">'
            f'<span class="cart-static-qty" data-cart-static-qty>Qty {qty}</span>'
            f"{step_html}"
            f'<div class="cart-row-total" data-cart-line-total>{line_disp}</div>'
            f'<button type="button" class="cart-remove-btn hidden" data-cart-remove aria-label="Remove {title}">Remove</button>'
            f"</div></div>"
        )

    paused_html = (
        '<div class="err" role="alert">Payments are paused right now. Please try again later.</div>'
        if paused else ""
    )
    notice_html = ""
    if notices:
        notice_html = '<div class="cart-notice" role="status">' + "".join(f"<p>{n}</p>" for n in notices) + "</div>"

    form_html = ""
    if not paused and rows_html:
        grand_minor = subtotal_minor + max_ship_minor
        sub_disp = f"{cur} {subtotal_minor // 100}.{subtotal_minor % 100:02d}"
        ship_disp = f"{cur} {max_ship_minor // 100}.{max_ship_minor % 100:02d}" if max_ship_minor > 0 else ""
        total_disp = f"{cur} {grand_minor // 100}.{grand_minor % 100:02d}"
        unit_word = "item" if total_units == 1 else "items"
        bd_hidden = "" if max_ship_minor > 0 else " hidden"
        reqs_hidden = "" if ship_note_groups else " hidden"
        if len(ship_note_groups) == 1:
            reqs_inner = f"<p>{ship_note_groups[0][0]}</p>"
        else:
            reqs_inner = "".join(f"<p>{', '.join(ts)}: {note}</p>" for note, ts in ship_note_groups)
        contact_purpose = (
            "The seller will use this to coordinate shipping and fulfill your order; automatically deleted after 90 days."
            if (max_ship_minor > 0 or ship_note_groups)
            else "Used only to fulfill your order and automatically deleted after 90 days."
        )
        contact_html = (
            '<fieldset class="contact-box" id="cart-contact-box">'
            '<legend class="contact-legend">How should the seller reach you? (enter at least one)</legend>'
            '<label class="lbl" for="contact_email">Email address</label>'
            '<input id="contact_email" name="contact_email" type="email" placeholder="you@example.com">'
            '<label class="lbl" for="contact_handle">Nostr npub (White Noise chat) or X @handle</label>'
            '<input id="contact_handle" name="contact_handle" type="text" placeholder="npub1… or @yourhandle">'
            f'<p class="contact-hint" id="cart-contact-hint">For X, enter your @handle. For Nostr, enter your npub1… that can be contacted via White Noise chat. {contact_purpose}</p>'
            "</fieldset>"
        ) if any_contact else ""
        note_html = (
            '<div id="cart-note-wrap"><label class="lbl" for="note">Note (optional)</label>'
            '<input id="note" name="note" type="text" placeholder="For example, your order or message"></div>'
        ) if any_note else ""
        form_html = (
            f'<form method="post" action="/pay/cart" id="cart-checkout-form">'
            f'<input type="hidden" name="items" id="cart-items-input" value="{",".join(pairs)}">'
            f'<div class="cart-list" id="cart-list">{"".join(rows_html)}</div>'
            f'<div class="amt-box cart-total-box" aria-live="polite" aria-atomic="true">'
            f'<div class="cart-breakdown{bd_hidden}" id="cart-breakdown">'
            f'<div class="cart-bd-row"><span>Items subtotal</span><span id="cart-subtotal">{sub_disp}</span></div>'
            f'<div class="cart-bd-row"><span>Flat shipping (once per order)</span><span id="cart-shipping">{ship_disp}</span></div>'
            f'</div>'
            f'<div class="amt-lbl">Total (<span id="cart-unit-count">{total_units} {unit_word}</span>)</div>'
            f'<div class="amt" id="cart-grand-total">{total_disp}</div>'
            f'<div class="ship-reqs{reqs_hidden}" id="cart-ship-reqs">{reqs_inner}</div></div>'
            f"{contact_html}{note_html}"
            f'<p class="muted cart-cap-note hidden" id="cart-cap-note" role="status" aria-live="polite"></p>'
            f'<button class="btn primary" id="cart-submit-btn" type="submit">Pay {total_disp} with Bitcoin</button>'
            f"</form>"
        )
    empty_cls = "cart-empty" if (not paused and not rows_html) else "cart-empty hidden"
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>Your cart — Roast &amp; Press</title>
<link rel="stylesheet" href="/assets/pay.css">
</head>
<body>
<main data-cart-page="1" data-had-query="{1 if had_query else 0}" data-paused="{1 if paused else 0}" data-currency="{cur}" data-max-items="20" data-max-units="100">
<article class="sheet">
<header><div class="brand"><span class="dot" aria-hidden="true"></span><div><h1>Roast &amp; Press</h1><div class="sub">Your cart · Bitcoin checkout</div></div></div></header>
<p class="back-catalog-wrap"><a class="back-catalog" href="/pay">← All items</a></p>
<h2 class="title">Review your cart</h2>
{paused_html}
{notice_html}
{form_html}
<div id="cart-empty-state" class="{empty_cls}">
<p class="desc">Your cart is empty. Pick items from the storefront to pay for them together in one Bitcoin payment.</p>
<p><a class="btn primary" href="/pay">Browse items</a></p>
</div>
<footer><span>Bitcoin payments cannot be reversed.</span><span>Easy Bitcoin Payments</span></footer>
</article>
</main>
<script src="/assets/pay-cart.js" defer></script>
</body>
</html>"""


class CartServer:
    def __init__(self):
        self.inv_status = "pending"
        self.cart_hits = 0
        self.paused = False
        self.last_post = None
        srv = self

        class H(BaseHTTPRequestHandler):
            def send_with_headers(self, code, ctype, body):
                self.send_response(code)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(body)))
                for k, v in HEADERS.items():
                    self.send_header(k, v)
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self):
                parsed = urlparse(self.path)
                if parsed.path == "/pay/cart":
                    n = int(self.headers.get("Content-Length") or "0")
                    body = self.rfile.read(n).decode("utf-8", errors="replace")
                    srv.last_post = parse_qs(body)
                    self.send_response(303)
                    self.send_header("Location", "/i/inv_cart_1")
                    for k, v in HEADERS.items():
                        self.send_header(k, v)
                    self.end_headers()
                    return
                return self.send_with_headers(404, "text/plain", b"not found")

            def do_GET(self):
                parsed = urlparse(self.path)
                path = parsed.path
                if path == "/assets/pay.css":
                    return self.send_with_headers(200, "text/css; charset=utf-8", PAY_CSS)
                if path == "/assets/pay-cart.js":
                    return self.send_with_headers(200, "application/javascript; charset=utf-8", PAY_CART_JS)
                if path == "/assets/pay-qty.js":
                    return self.send_with_headers(200, "application/javascript; charset=utf-8", PAY_QTY_JS)
                if path == "/assets/pay-page.js":
                    return self.send_with_headers(200, "application/javascript; charset=utf-8", PAY_PAGE_JS)
                if path == "/assets/checkout.css":
                    return self.send_with_headers(200, "text/css; charset=utf-8", CHECKOUT_CSS)
                if path == "/assets/checkout.js":
                    return self.send_with_headers(200, "application/javascript; charset=utf-8", CHECKOUT_JS)
                if path == "/pay/jacket/image":
                    return self.send_with_headers(200, "image/png", TINY_PNG)
                if path == "/pay/jacket":
                    html = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>Shop Jacket — Roast &amp; Press</title>
<link rel="stylesheet" href="/assets/pay.css">
</head>
<body>
<main><article class="sheet">
<header><div class="brand"><span class="dot" aria-hidden="true"></span><div><h1>Roast &amp; Press</h1><div class="sub">Bitcoin checkout</div></div></div></header>
<div class="gallery" data-gallery data-total="3">
<div class="gallery-stage">
<img class="item-hero" id="item-hero-img" src="/pay/jacket/image?n=0&amp;v=aaa" alt="">
<button type="button" class="gallery-nav gallery-prev hidden" data-gallery-prev aria-label="Previous photo">‹</button>
<button type="button" class="gallery-nav gallery-next hidden" data-gallery-next aria-label="Next photo">›</button>
<span class="gallery-count" id="gallery-count" aria-live="polite">1 / 3</span>
</div>
<div class="gallery-thumbs" role="group" aria-label="Product photos">
<a class="gallery-thumb is-active" href="/pay/jacket/image?n=0&amp;v=aaa" data-gallery-thumb="0" data-src="/pay/jacket/image?n=0&amp;v=aaa" aria-label="Photo 1 of 3" aria-current="true"><img src="/pay/jacket/image?n=0&amp;v=aaa" alt="" loading="lazy"></a>
<a class="gallery-thumb" href="/pay/jacket/image?n=1&amp;v=bbb" data-gallery-thumb="1" data-src="/pay/jacket/image?n=1&amp;v=bbb" aria-label="Photo 2 of 3"><img src="/pay/jacket/image?n=1&amp;v=bbb" alt="" loading="lazy"></a>
<a class="gallery-thumb" href="/pay/jacket/image?n=2&amp;v=ccc" data-gallery-thumb="2" data-src="/pay/jacket/image?n=2&amp;v=ccc" aria-label="Photo 3 of 3"><img src="/pay/jacket/image?n=2&amp;v=ccc" alt="" loading="lazy"></a>
</div>
</div>
<h2 class="title">Shop Jacket</h2>
<form method="post" action="/pay/jacket">
<div class="amt-box"><div class="amt-lbl">Amount</div><div class="amt">USD 85.00</div></div>
<fieldset class="questions-box">
<legend class="contact-legend">Order details</legend>
<label class="lbl" for="q_q1">T-shirt size<span class="req-mark" aria-hidden="true"> *</span></label>
<select id="q_q1" name="q_q1" required><option value="">Choose an option…</option><option value="Small">Small</option><option value="Large">Large</option></select>
<label class="lbl" for="q_q2">Engraving text (optional)</label>
<input id="q_q2" name="q_q2" type="text" maxlength="160" placeholder="Optional">
</fieldset>
<button class="btn primary" type="submit">Pay with Bitcoin</button>
</form>
<footer><span>Bitcoin payments cannot be reversed.</span><span>Easy Bitcoin Payments</span></footer>
</article></main>
<script src="/assets/pay-page.js" defer></script>
</body></html>"""
                    return self.send_with_headers(200, "text/html; charset=utf-8", html.encode("utf-8"))
                if path in ("/pay/drop", "/pay/drop-live", "/pay/drop-skewed"):
                    if path == "/pay/drop":
                        drop_at, server_now = 4102444800, 1770000000
                    elif path == "/pay/drop-skewed":
                        # Even though drop_at is in the past relative to wall clock,
                        # server_now is 3600s earlier, so pay-page.js must NOT reveal "Drop is live".
                        drop_at, server_now = 1700003600, 1700000000
                    else:
                        drop_at, server_now = 1700000000, 1700001000
                    html = f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>Limited Print — Roast &amp; Press</title>
<link rel="stylesheet" href="/assets/pay.css">
</head>
<body>
<main><article class="sheet">
<header><div class="brand"><span class="dot" aria-hidden="true"></span><div><h1>Roast &amp; Press</h1><div class="sub">Bitcoin checkout</div></div></div></header>
<h2 class="title">Limited Print</h2>
<div class="amt-box"><div class="amt-lbl">Drop price</div><div class="amt">USD 40.00</div></div>
<div class="drop-box" data-drop-at="{drop_at}" data-server-now="{server_now}" role="status">
<div class="drop-title">Scheduled drop</div>
<div class="drop-time">Opens <strong data-drop-time>2100-01-01 00:00 UTC</strong></div>
<div class="drop-countdown muted" data-drop-countdown aria-live="polite"></div>
<div class="drop-ready hidden" data-drop-ready><a class="btn primary" href="/pay/drop">Drop is live — reload to buy</a></div>
</div>
<form class="waitlist-form" method="post" action="/pay/drop/waitlist">
<fieldset class="contact-box">
<legend class="contact-legend">Get notified when it opens</legend>
<label class="lbl" for="waitlist_contact">Email, Nostr npub (White Noise chat), or X @handle</label>
<input id="waitlist_contact" name="waitlist_contact" type="text" required placeholder="you@example.com, npub1…, or @handle">
</fieldset>
<button class="btn primary" type="submit">Notify me</button>
</form>
<footer><span>Bitcoin payments cannot be reversed.</span><span>Easy Bitcoin Payments</span></footer>
</article></main>
<script src="/assets/pay-page.js" defer></script>
</body></html>"""
                    return self.send_with_headers(200, "text/html; charset=utf-8", html.encode("utf-8"))
                if path == "/pay/dir-drop":
                    html = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>Pay Roast &amp; Press</title>
<link rel="stylesheet" href="/assets/pay.css">
</head>
<body>
<main class="store-main"><article class="sheet">
<header><div class="brand"><span class="dot" aria-hidden="true"></span><div><h1>Roast &amp; Press</h1><div class="sub">Pay with Bitcoin</div></div></div></header>
<div class="catalog-grid">
<article class="catalog-card catalog-card-rich">
  <a class="card-link" href="/pay/drop"><div class="card-body"><strong>Limited Print</strong><div class="card-meta"><span class="pill">USD 40.00</span><span class="pill pill-drop" data-drop-date="4102444800">Drops 2100-01-01 UTC</span></div></div></a>
</article>
</div>
<footer><span>Bitcoin payments cannot be reversed.</span><span>Powered by Easy Bitcoin Payments</span></footer>
</article></main>
<script src="/assets/pay-page.js" defer></script>
</body></html>"""
                    return self.send_with_headers(200, "text/html; charset=utf-8", html.encode("utf-8"))
                if path == "/pay/cart-q":
                    html = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>Your cart — Roast &amp; Press</title>
<link rel="stylesheet" href="/assets/pay.css">
</head>
<body>
<main data-cart-page="1" data-had-query="1" data-paused="0" data-currency="USD" data-max-items="20" data-max-units="100">
<article class="sheet">
<header><div class="brand"><span class="dot" aria-hidden="true"></span><div><h1>Roast &amp; Press</h1><div class="sub">Your cart · Bitcoin checkout</div></div></div></header>
<h2 class="title">Review your cart</h2>
<form method="post" action="/pay/cart" id="cart-checkout-form">
<input type="hidden" name="items" id="cart-items-input" value="coffee:1,mug:1">
<div class="cart-list" id="cart-list">
<div class="cart-row" data-cart-row data-slug="coffee" data-title="Coffee Beans" data-unit="19.99" data-currency="USD" data-qty="1" data-max-qty="3" data-require-contact="1" data-allow-note="0">
<div class="cart-row-info"><a class="cart-row-title" href="/pay/coffee">Coffee Beans</a><div class="cart-row-meta">USD 19.99 each</div></div>
<div class="cart-row-ctrl">
<span class="cart-static-qty" data-cart-static-qty>Qty 1</span>
<div class="cart-row-total" data-cart-line-total>USD 19.99</div>
<button type="button" class="cart-remove-btn hidden" data-cart-remove aria-label="Remove Coffee Beans">Remove</button>
</div>
<fieldset class="cart-row-questions" data-cart-row-questions><legend class="sr-only">Coffee Beans details</legend>
<label class="lbl" for="q_coffee__q1">Grind<span class="req-mark" aria-hidden="true"> *</span></label>
<select id="q_coffee__q1" name="q_coffee__q1" required><option value="">Choose an option…</option><option value="Whole bean">Whole bean</option><option value="Espresso">Espresso</option></select>
</fieldset>
</div>
<div class="cart-row" data-cart-row data-slug="mug" data-title="Bitcoin Mug" data-unit="15.01" data-currency="USD" data-qty="1" data-max-qty="5" data-require-contact="1" data-allow-note="0">
<div class="cart-row-info"><a class="cart-row-title" href="/pay/mug">Bitcoin Mug</a><div class="cart-row-meta">USD 15.01 each</div></div>
<div class="cart-row-ctrl">
<span class="cart-static-qty" data-cart-static-qty>Qty 1</span>
<div class="cart-row-total" data-cart-line-total>USD 15.01</div>
<button type="button" class="cart-remove-btn hidden" data-cart-remove aria-label="Remove Bitcoin Mug">Remove</button>
</div>
<fieldset class="cart-row-questions" data-cart-row-questions><legend class="sr-only">Bitcoin Mug details</legend>
<label class="lbl" for="q_mug__q2">Engraving text (optional)</label>
<input id="q_mug__q2" name="q_mug__q2" type="text" maxlength="160" placeholder="Optional">
</fieldset>
</div>
</div>
<div class="amt-box cart-total-box" aria-live="polite" aria-atomic="true">
<div class="amt-lbl">Total (<span id="cart-unit-count">2 items</span>)</div>
<div class="amt" id="cart-grand-total">USD 35.00</div>
</div>
<button class="btn primary" id="cart-submit-btn" type="submit">Pay USD 35.00 with Bitcoin</button>
</form>
<div id="cart-empty-state" class="cart-empty hidden"><p class="desc">Your cart is empty.</p></div>
<footer><span>Bitcoin payments cannot be reversed.</span><span>Easy Bitcoin Payments</span></footer>
</article></main>
<script src="/assets/pay-cart.js" defer></script>
</body></html>"""
                    return self.send_with_headers(200, "text/html; charset=utf-8", html.encode("utf-8"))
                if path == "/pay/dir-req":
                    html = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>Sticker Shop</title>
<link rel="stylesheet" href="/assets/pay.css">
</head>
<body>
<main class="store-main"><article class="sheet">
<header><div class="brand"><span class="dot" aria-hidden="true"></span><div><h1>Sticker Shop</h1><div class="sub">Pay with Bitcoin</div></div></div></header>
<div class="catalog-grid" data-cart-catalog="1" data-max-items="20" data-max-units="100">
<article class="catalog-card catalog-card-rich">
  <a class="card-link" href="/pay/sticker-a"><div class="card-body"><strong>Sticker A</strong><div class="card-meta"><span class="pill">USD 1.99</span></div></div></a>
  <div class="card-actions hidden" data-cart-item data-slug="sticker-a" data-title="Sticker A" data-unit="1.99" data-currency="USD" data-max-qty="5" data-has-req-questions="1" data-require-contact="1" data-href="/pay/sticker-a"><button type="button" class="btn cart-add-btn">+ Add to cart</button></div>
</article>
<article class="catalog-card catalog-card-rich">
  <a class="card-link" href="/pay/sticker-b"><div class="card-body"><strong>Sticker B</strong><div class="card-meta"><span class="pill">USD 2.99</span></div></div></a>
  <div class="card-actions hidden" data-cart-item data-slug="sticker-b" data-title="Sticker B" data-unit="2.99" data-currency="USD" data-max-qty="5" data-has-req-questions="1" data-require-contact="1" data-href="/pay/sticker-b"><button type="button" class="btn cart-add-btn">+ Add to cart</button></div>
</article>
<article class="catalog-card catalog-card-rich">
  <a class="card-link" href="/pay/contact-only"><div class="card-body"><strong>Plain Sticker</strong><div class="card-meta"><span class="pill">USD 1.50</span></div></div></a>
  <div class="card-actions hidden" data-cart-item data-slug="contact-only" data-title="Plain Sticker" data-unit="1.50" data-currency="USD" data-max-qty="5" data-require-contact="1" data-href="/pay/contact-only"><button type="button" class="btn cart-add-btn">+ Add to cart</button></div>
</article>
</div>
<footer><span>Bitcoin payments cannot be reversed.</span><span>Powered by Easy Bitcoin Payments</span></footer>
</article></main>
<div id="cart-bar" class="cart-bar hidden" role="region" aria-label="Shopping cart"><div class="cart-bar-inner"><div class="cart-bar-summary"><strong id="cart-bar-count">0 items</strong><span id="cart-bar-total" class="cart-bar-total"></span></div><div class="cart-bar-actions"><button type="button" id="cart-bar-clear" class="cart-clear-link">Clear</button><a id="cart-bar-go" class="btn primary cart-go-btn" href="/pay/cart">Review cart &amp; pay →</a></div></div></div>
<script src="/assets/pay-cart.js" defer></script>
</body></html>"""
                    return self.send_with_headers(200, "text/html; charset=utf-8", html.encode("utf-8"))
                if path in ("/pay/sticker-a", "/pay/sticker-b"):
                    slug = "sticker-a" if path == "/pay/sticker-a" else "sticker-b"
                    title = "Sticker A" if slug == "sticker-a" else "Sticker B"
                    unit = "1.99" if slug == "sticker-a" else "2.99"
                    html = f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>{title} — Sticker Shop</title>
<link rel="stylesheet" href="/assets/pay.css">
</head>
<body>
<main><article class="sheet">
<header><div class="brand"><span class="dot" aria-hidden="true"></span><div><h1>Sticker Shop</h1><div class="sub">Bitcoin checkout</div></div></div></header>
<div class="back-catalog-wrap cart-top-row"><a class="back-catalog" href="/pay/dir-req">← All items</a><a id="cart-header-pill" class="cart-pill hidden" href="/pay/cart">Cart (0)</a></div>
<h2 class="title">{title}</h2>
<form method="post" action="/pay/{slug}">
<div class="amt-box"><div class="amt-lbl">Price each</div><div class="amt">USD {unit}</div></div>
<label class="lbl" for="quantity">Quantity</label>
<select id="quantity" name="quantity"><option value="1">1</option><option value="2">2</option></select>
<fieldset class="questions-box">
<legend class="contact-legend">Order details</legend>
<input type="hidden" name="q_ver" value="v1">
<label class="lbl" for="q_q1">Sticker Size<span class="req-mark" aria-hidden="true"> *</span></label>
<select id="q_q1" name="q_q1" required><option value="">Choose one…</option><option value="Small 2 inch">Small 2 inch</option><option value="Big 3 inch">Big 3 inch</option></select>
</fieldset>
<fieldset class="contact-box">
<legend class="contact-legend">How should the seller reach you? (enter at least one)</legend>
<p id="contact-saved-hint" class="cart-saved-hint hidden" role="status"></p>
<label class="lbl" for="contact_email">Email address</label>
<input id="contact_email" name="contact_email" type="email" placeholder="you@example.com">
<label class="lbl" for="contact_handle">Or X @handle / Nostr npub</label>
<input id="contact_handle" name="contact_handle" type="text" placeholder="@yourhandle or npub1…">
</fieldset>
<div id="item-cart-box" class="item-cart-box hidden" data-cart-single data-slug="{slug}" data-title="{title}" data-unit="{unit}" data-currency="USD" data-max-qty="5" data-max-items="20" data-max-units="100" data-require-contact="1">
<button type="button" class="btn cart-secondary-btn" id="item-add-cart-btn">Add to cart</button>
<p id="item-cart-req-hint" class="cart-cap-hint hidden" role="status" aria-live="polite"></p>
<div id="item-cart-feedback" class="cart-added-box hidden" role="status" aria-live="polite"></div>
</div>
<div id="item-solo-divider" class="contact-or hidden" aria-hidden="true"><span>or buy just this item now</span></div>
<button class="btn primary" id="pay-submit-btn" type="submit">Pay USD {unit} with Bitcoin</button>
</form>
<footer><span>Bitcoin payments cannot be reversed.</span><span>Easy Bitcoin Payments</span></footer>
</article></main>
<script src="/assets/pay-cart.js" defer></script>
</body></html>"""
                    return self.send_with_headers(200, "text/html; charset=utf-8", html.encode("utf-8"))
                if path == "/pay/cart-req":
                    html = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>Your cart — Sticker Shop</title>
<link rel="stylesheet" href="/assets/pay.css">
</head>
<body>
<main data-cart-page="1" data-had-query="1" data-paused="0" data-currency="USD" data-max-items="20" data-max-units="100">
<article class="sheet">
<header><div class="brand"><span class="dot" aria-hidden="true"></span><div><h1>Sticker Shop</h1><div class="sub">Your cart · Bitcoin checkout</div></div></div></header>
<h2 class="title">Review your cart</h2>
<form method="post" action="/pay/cart" id="cart-checkout-form">
<input type="hidden" name="items" id="cart-items-input" value="sticker-a:1,sticker-b:1">
<div class="cart-list" id="cart-list">
<div class="cart-row" data-cart-row data-slug="sticker-a" data-title="Sticker A" data-unit="1.99" data-currency="USD" data-qty="1" data-max-qty="5" data-require-contact="1" data-allow-note="0">
<div class="cart-row-info"><a class="cart-row-title" href="/pay/sticker-a">Sticker A</a><div class="cart-row-meta">USD 1.99 each</div></div>
<div class="cart-row-ctrl"><span class="cart-static-qty" data-cart-static-qty>Qty 1</span><div class="cart-row-total" data-cart-line-total>USD 1.99</div><button type="button" class="cart-remove-btn hidden" data-cart-remove>Remove</button></div>
<fieldset class="cart-row-questions" data-cart-row-questions><legend class="sr-only">Sticker A details</legend>
<label class="lbl" for="q_sticker-a__q1">Sticker Size *</label>
<select id="q_sticker-a__q1" name="q_sticker-a__q1" required><option value="">Choose one…</option><option value="Small 2 inch">Small 2 inch</option><option value="Big 3 inch">Big 3 inch</option></select>
</fieldset>
</div>
<div class="cart-row" data-cart-row data-slug="sticker-b" data-title="Sticker B" data-unit="2.99" data-currency="USD" data-qty="1" data-max-qty="5" data-require-contact="1" data-allow-note="0">
<div class="cart-row-info"><a class="cart-row-title" href="/pay/sticker-b">Sticker B</a><div class="cart-row-meta">USD 2.99 each</div></div>
<div class="cart-row-ctrl"><span class="cart-static-qty" data-cart-static-qty>Qty 1</span><div class="cart-row-total" data-cart-line-total>USD 2.99</div><button type="button" class="cart-remove-btn hidden" data-cart-remove>Remove</button></div>
<fieldset class="cart-row-questions" data-cart-row-questions><legend class="sr-only">Sticker B details</legend>
<label class="lbl" for="q_sticker-b__q1">Sticker Size *</label>
<select id="q_sticker-b__q1" name="q_sticker-b__q1" required><option value="">Choose one…</option><option value="Small 2 inch">Small 2 inch</option><option value="Big 3 inch">Big 3 inch</option></select>
</fieldset>
</div>
</div>
<div class="amt-box cart-total-box"><div class="amt-lbl">Total (<span id="cart-unit-count">2 items</span>)</div><div class="amt" id="cart-grand-total">USD 4.98</div></div>
<fieldset class="contact-box" id="cart-contact-box">
<legend class="contact-legend">How should the seller reach you? (enter at least one)</legend>
<label class="lbl" for="contact_email">Email address</label>
<input id="contact_email" name="contact_email" type="email" placeholder="you@example.com">
<label class="lbl" for="contact_handle">Or X @handle / Nostr npub</label>
<input id="contact_handle" name="contact_handle" type="text" placeholder="@yourhandle or npub1…">
</fieldset>
<button class="btn primary" id="cart-submit-btn" type="submit">Pay USD 4.98 with Bitcoin</button>
</form>
<div id="cart-empty-state" class="cart-empty hidden"><p class="desc">Your cart is empty.</p></div>
<footer><span>Bitcoin payments cannot be reversed.</span><span>Easy Bitcoin Payments</span></footer>
</article></main>
<script src="/assets/pay-cart.js" defer></script>
</body></html>"""
                    return self.send_with_headers(200, "text/html; charset=utf-8", html.encode("utf-8"))
                if path == "/pay":
                    return self.send_with_headers(200, "text/html; charset=utf-8", CATALOG_HTML.encode("utf-8"))
                if path == "/pay/coffee":
                    return self.send_with_headers(
                        200, "text/html; charset=utf-8",
                        single_item_html("coffee", "Coffee Beans", "19.99", "USD", 3, True).encode("utf-8"),
                    )
                if path == "/pay/tea":
                    return self.send_with_headers(
                        200, "text/html; charset=utf-8",
                        single_item_html("tea", "Euro Tea", "10.00", "EUR", 5, False).encode("utf-8"),
                    )
                if path == "/pay/tips":
                    return self.send_with_headers(
                        200, "text/html; charset=utf-8",
                        single_item_html("tips", "Tip Jar", "5.00", "USD", 1, False, cart_enabled=False).encode("utf-8"),
                    )
                if path == "/pay/open-limit":
                    return self.send_with_headers(
                        429, "text/html; charset=utf-8",
                        single_item_html("coffee", "Coffee Beans", "19.99", "USD", 3, True, open_limit_err=True).encode("utf-8"),
                    )
                if path == "/pay/poster":
                    return self.send_with_headers(
                        200, "text/html; charset=utf-8",
                        single_item_html(
                            "poster", "Signed Poster", "20.00", "USD", 5, True,
                            shipping="5.00",
                            shipping_note="We only ship to the continental 48 US states — email for elsewhere.",
                        ).encode("utf-8"),
                    )
                if path == f"/pay/{LONG_SLUG}":
                    return self.send_with_headers(
                        200, "text/html; charset=utf-8",
                        single_item_html(LONG_SLUG, "Long Slug Item", "5.00", "USD", 100, True).encode("utf-8"),
                    )
                if path == "/pay/cart":
                    srv.cart_hits += 1
                    q = parse_qs(parsed.query)
                    spec = (q.get("i") or [""])[0]
                    return self.send_with_headers(200, "text/html; charset=utf-8", render_cart_page(spec, paused=srv.paused).encode("utf-8"))
                if path == "/i/inv_cart_1":
                    return self.send_with_headers(200, "text/html; charset=utf-8", CHECKOUT_HTML)
                if path == "/i/inv_cart_1/json":
                    paid = srv.inv_status == "paid"
                    payload = {
                        "id": "inv_cart_1",
                        "store_name": "Roast & Press",
                        "status": srv.inv_status,
                        "payable": not paid,
                        "amount_sats": 54990,
                        "received_sats": 54990 if paid else 0,
                        "fiat_currency": "USD",
                        "fiat_amount": "54.99",
                        "expires_at_unix": 4000000000,
                        "ark_address": "tark1cartexampleaddr",
                        "lightning": {"bolt11": "lntbs549900n1test"},
                        "return_url": f"http://127.0.0.1:{srv.port}/pay",
                        "retry_url": "/pay/cart",
                        "auto_return": False,
                        "item_label": "Coffee Beans × 2, Bitcoin Mug",
                        "is_store_order": True,
                        "has_contact": True,
                        "test_mode": True,
                        "receipt_url": "/r/rcpt_" + ("a" * 64) if paid else None,
                    }
                    return self.send_with_headers(200, "application/json", json.dumps(payload).encode("utf-8"))
                if path == "/i/inv_cart_1/status":
                    paid = srv.inv_status == "paid"
                    payload = {
                        "status": srv.inv_status,
                        "received_sats": 54990 if paid else 0,
                        "remaining_sats": 0 if paid else 54990,
                        "receipt_url": "/r/rcpt_" + ("a" * 64) if paid else None,
                    }
                    return self.send_with_headers(200, "application/json", json.dumps(payload).encode("utf-8"))
                if path.startswith("/i/inv_cart_1/qr/") or path.startswith("/assets/mascot/"):
                    return self.send_with_headers(200, "image/svg+xml", b'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"></svg>')
                return self.send_with_headers(404, "text/plain", b"not found")

            def log_message(self, *a):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), H)
        self.port = self.server.server_address[1]
        self.origin = f"http://127.0.0.1:{self.port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def stop(self):
        self.server.shutdown()


results = []


def check(name, problems):
    print(("FAIL  " if problems else "PASS  ") + name + ("  -> " + "; ".join(problems) if problems else ""))
    results.append(not problems)


def overflow_problem(page, label):
    over = page.evaluate("document.documentElement.scrollWidth > document.documentElement.clientWidth")
    return [f"{label}: horizontal overflow on mobile"] if over else []


def main():
    srv = CartServer()
    try:
        with sync_playwright() as pw:
            browser = pw.chromium.launch()

            # 1. Catalog: add, stepper, maxQty=1, sticky bar, mixed-currency Buy separately, Clear (390px phone).
            ctx = browser.new_context(viewport={"width": 390, "height": 844})
            p = ctx.new_page()
            errs = []
            p.on("pageerror", lambda e: errs.append(str(e)))
            watch_csp(p, errs)
            p.goto(srv.origin + "/pay")
            p.wait_for_timeout(150)

            pr = []
            if not p.is_visible('[data-slug="coffee"] .cart-add-btn'):
                pr.append("coffee + Add to cart must unhide when JS runs")
            if p.is_visible("#cart-bar"):
                pr.append("#cart-bar must stay hidden when cart is empty")
            pr.extend(overflow_problem(p, "/pay empty"))

            p.click('[data-slug="coffee"] .cart-add-btn')
            p.wait_for_timeout(100)
            if not p.is_visible("#cart-bar"):
                pr.append("#cart-bar must appear after adding item")
            if p.inner_text("#cart-bar-count").strip() != "1 item":
                pr.append(f"expected '1 item', got {p.inner_text('#cart-bar-count')!r}")
            if "USD 19.99" not in p.inner_text("#cart-bar-total"):
                pr.append(f"expected USD 19.99 in bar, got {p.inner_text('#cart-bar-total')!r}")
            if not p.locator('[data-slug="tea"] a.cart-sep-btn:text-is("Buy separately")').count():
                pr.append("EUR tea item must switch to 'Buy separately' link while cart has USD items")
            if "Different currency" not in p.inner_text('[data-slug="tea"] .cart-cap-hint'):
                pr.append(f"EUR tea must explain why it says Buy separately, got {p.inner_text('[data-slug=\"tea\"]')!r}")

            # Increment coffee to 2, then 3 (maxQty=3) to verify cap hint, then back to 2 and add mug (maxQty=1).
            p.click('[data-slug="coffee"] button[aria-label="Increase quantity of Coffee Beans"]')
            p.click('[data-slug="coffee"] button[aria-label="Increase quantity of Coffee Beans"]')
            p.wait_for_timeout(80)
            if "Max 3 per order" not in p.inner_text('[data-slug="coffee"] .cart-cap-hint'):
                pr.append("coffee at maxQty=3 must explain 'Max 3 per order'")
            p.click('[data-slug="coffee"] button[aria-label="Decrease quantity of Coffee Beans"]')
            p.click('[data-slug="mug"] .cart-add-btn')
            p.wait_for_timeout(100)
            if p.inner_text("#cart-bar-count").strip() != "3 items":
                pr.append(f"expected '3 items', got {p.inner_text('#cart-bar-count')!r}")
            if "USD 54.99" not in p.inner_text("#cart-bar-total"):
                pr.append(f"expected USD 54.99 in bar, got {p.inner_text('#cart-bar-total')!r}")
            go_href = p.get_attribute("#cart-bar-go", "href")
            if go_href != "/pay/cart?i=coffee:2,mug:1":
                pr.append(f"unexpected cart-bar-go href: {go_href!r}")
            if not p.locator('[data-slug="mug"] .cart-in-badge').count():
                pr.append("maxQty=1 mug must show 'In cart' badge + Remove")
            pr.extend(overflow_problem(p, "/pay with cart bar"))

            # Clear restores empty state & EUR tea button.
            p.click("#cart-bar-clear")
            p.wait_for_timeout(100)
            if p.is_visible("#cart-bar"):
                pr.append("Clear must hide #cart-bar")
            if not p.locator('[data-slug="tea"] .cart-add-btn').count():
                pr.append("EUR tea must restore + Add to cart after Clear")
            pr.extend(errs)
            errs.clear()
            check("catalog add, stepper, sticky bar, mixed-currency Buy separately, Clear (390px)", pr)

            # 2. Single-item page: Add to cart, Cart pill, currency mismatch prompt & Clear-and-add.
            p.goto(srv.origin + "/pay/coffee")
            p.wait_for_timeout(150)
            pr = []
            p.select_option("#quantity", "2")
            p.click("#item-add-cart-btn")
            p.wait_for_timeout(100)
            if not p.is_visible("#item-solo-divider"):
                pr.append("single-item page must reveal #item-solo-divider once cart CTA is shown")
            if "primary" in (p.get_attribute("#pay-submit-btn", "class") or "").split():
                pr.append("single-item submit button must demote from .primary when Review cart & pay CTA is visible")
            if not p.is_visible("#cart-header-pill") or p.inner_text("#cart-header-pill").strip() != "Cart (2)":
                pr.append(f"expected visible 'Cart (2)' pill, got {p.inner_text('#cart-header-pill')!r}")
            if "Added to cart" not in p.inner_text("#item-cart-feedback"):
                pr.append(f"expected added confirmation, got {p.inner_text('#item-cart-feedback')!r}")
            pr.extend(overflow_problem(p, "/pay/coffee added"))

            # Non-cart directory page (/pay/tips) still hydrates Cart (2) pill so the buyer never loses their cart.
            p.goto(srv.origin + "/pay/tips")
            p.wait_for_timeout(150)
            if not p.is_visible("#cart-header-pill") or p.inner_text("#cart-header-pill").strip() != "Cart (2)":
                pr.append(f"non-cart page /pay/tips must still hydrate Cart (2) pill, got {p.inner_text('#cart-header-pill')!r}")

            p.goto(srv.origin + "/pay/tea")
            p.wait_for_timeout(150)
            if p.inner_text("#cart-header-pill").strip() != "Cart (2)":
                pr.append("Cart (2) pill must persist across item pages")
            p.click("#item-add-cart-btn")
            p.wait_for_timeout(100)
            fb = p.inner_text("#item-cart-feedback")
            if "Your cart has USD items" not in fb:
                pr.append(f"expected currency-mismatch message, got {fb!r}")
            p.click('#item-cart-feedback button:text-is("Clear cart & add this")')
            p.wait_for_timeout(100)
            if p.inner_text("#cart-header-pill").strip() != "Cart (1)":
                pr.append(f"expected Cart (1) after Clear & add, got {p.inner_text('#cart-header-pill')!r}")
            pr.extend(errs)
            errs.clear()
            check("single-item Add to cart, Cart pill & currency-mismatch recovery", pr)

            # 3. /pay/cart hydration, in-place +/-/Remove preserving email & note, contact hiding & empty state.
            p.evaluate(
                'window.sessionStorage.setItem("ebp_pay_cart_v1", JSON.stringify({currency:"USD",items:[{slug:"coffee",qty:2},{slug:"mug",qty:1}]}))'
            )
            p.goto(srv.origin + "/pay/cart")
            p.wait_for_url("**/pay/cart?i=coffee:2,mug:1", timeout=3000)
            p.wait_for_timeout(150)
            pr = []
            p.fill("#contact_email", "buyer@example.com")
            p.fill("#note", "Leave by door")
            p.click('[data-slug="coffee"] [data-cart-inc]')
            p.wait_for_timeout(100)
            if p.inner_text("#cart-grand-total").strip() != "USD 74.98":
                pr.append(f"expected USD 74.98 after +, got {p.inner_text('#cart-grand-total')!r}")
            if p.inner_text("#cart-submit-btn").strip() != "Pay USD 74.98 with Bitcoin":
                pr.append(f"unexpected submit label: {p.inner_text('#cart-submit-btn')!r}")
            if p.input_value("#cart-items-input") != "coffee:3,mug:1":
                pr.append(f"unexpected hidden items value: {p.input_value('#cart-items-input')!r}")
            if p.input_value("#contact_email") != "buyer@example.com" or p.input_value("#note") != "Leave by door":
                pr.append("in-place cart quantity change must preserve typed email and note")
            if not p.is_disabled('[data-slug="coffee"] [data-cart-inc]'):
                pr.append("coffee + button must disable at maxQty=3")
            pr.extend(overflow_problem(p, "/pay/cart populated"))

            # Remove coffee (only item requiring contact & note) -> contact & note hide & disable, focus moves cleanly.
            p.click('[data-slug="coffee"] [data-cart-remove]')
            p.wait_for_timeout(100)
            if p.inner_text("#cart-grand-total").strip() != "USD 15.01":
                pr.append(f"expected USD 15.01 after removing coffee, got {p.inner_text('#cart-grand-total')!r}")
            if p.is_visible("#cart-contact-box") or p.is_visible("#cart-note-wrap"):
                pr.append("contact and note fields must hide when remaining items don't use them")
            if not p.is_disabled("#contact_email") or not p.is_disabled("#note"):
                pr.append("hidden contact and note inputs must be disabled so stale values don't submit or block validation")
            if not p.evaluate('document.activeElement && document.activeElement.closest("[data-slug=\\"mug\\"]") !== null'):
                pr.append("removing a cart row must move focus to the remaining row instead of dropping to body")

            # Remove last item -> empty state with Browse items CTA focused, sessionStorage cleared.
            p.click('[data-slug="mug"] [data-cart-remove]')
            p.wait_for_timeout(100)
            if p.is_visible("#cart-checkout-form") or not p.is_visible("#cart-empty-state"):
                pr.append("removing last item must show #cart-empty-state")
            if p.evaluate('window.sessionStorage.getItem("ebp_pay_cart_v1")') is not None:
                pr.append("removing last item must clear sessionStorage cart")
            if not p.evaluate('document.activeElement && document.activeElement.closest("#cart-empty-state") !== null'):
                pr.append("removing last item must focus the Browse items CTA")
            pr.extend(errs)
            errs.clear()
            check("/pay/cart hydration, in-place edits preserving inputs & empty state", pr)

            # 3b. Partial invalid email typed before removing contact-requiring item must NOT block submit or submit stale PII.
            pr = []
            srv.last_post = None
            p.goto(srv.origin + "/pay/cart?i=coffee:1,mug:1")
            p.wait_for_timeout(150)
            p.fill("#contact_email", "not-an-email")
            p.fill("#note", "Secret stale note")
            p.click('[data-slug="coffee"] [data-cart-remove]')
            p.wait_for_timeout(100)
            p.click("#cart-submit-btn")
            p.wait_for_url("**/i/inv_cart_1")
            if not srv.last_post:
                pr.append("form submission failed when hidden contact_email held an invalid partial value")
            else:
                if srv.last_post.get("items") != ["mug:1"]:
                    pr.append(f"unexpected submitted items: {srv.last_post!r}")
                if "contact_email" in srv.last_post or "contact_handle" in srv.last_post or "note" in srv.last_post:
                    pr.append(f"disabled contact/note fields leaked in POST body: {srv.last_post!r}")
            pr.extend(errs)
            errs.clear()
            check("hidden contact/note fields disable cleanly and never block submit or leak PII", pr)

            # 3c. 48-char slug works across sessionStorage & /pay/cart, and 100-unit cart cap gives clear feedback on /pay/coffee.
            pr = []
            p.goto(srv.origin + f"/pay/{LONG_SLUG}")
            p.wait_for_timeout(150)
            p.evaluate(
                f'window.sessionStorage.setItem("ebp_pay_cart_v1", JSON.stringify({{currency:"USD",items:[{{slug:"{LONG_SLUG}",qty:100}}]}}))'
            )
            p.goto(srv.origin + "/pay/coffee")
            p.wait_for_timeout(150)
            if not p.is_disabled("#item-add-cart-btn") or p.inner_text("#item-add-cart-btn").strip() != "Cart full":
                pr.append(f"100-unit full cart must disable #item-add-cart-btn with 'Cart full', got {p.inner_text('#item-add-cart-btn')!r}")
            fb_cap = p.inner_text("#item-cart-feedback")
            if "Cart is limited to 100 total items." not in fb_cap or "Review cart (100)" not in fb_cap:
                pr.append(f"expected 100-unit cap feedback with review link, got {fb_cap!r}")
            p.goto(srv.origin + "/pay/cart")
            p.wait_for_url(f"**/pay/cart?i={LONG_SLUG}:100")
            if p.locator(f'[data-slug="{LONG_SLUG}"]').count() != 1:
                pr.append("48-char slug item must hydrate and render on /pay/cart")
            pr.extend(errs)
            errs.clear()
            check("48-char slug support and 100-unit cart cap feedback on single-item page", pr)

            # 3d. Paused /pay/cart preserves sessionStorage (never wipes buyer's saved cart).
            pr = []
            p.evaluate(
                'window.sessionStorage.setItem("ebp_pay_cart_v1", JSON.stringify({currency:"USD",items:[{slug:"coffee",qty:2}]}))'
            )
            srv.paused = True
            hits_before = srv.cart_hits
            p.goto(srv.origin + "/pay/cart?i=coffee:2")
            p.wait_for_timeout(200)
            srv.paused = False
            if srv.cart_hits - hits_before != 1:
                pr.append("paused /pay/cart must not redirect-loop")
            stored_after_pause = p.evaluate('window.sessionStorage.getItem("ebp_pay_cart_v1")')
            if not stored_after_pause or '"coffee"' not in stored_after_pause:
                pr.append(f"paused /pay/cart wiped sessionStorage cart: {stored_after_pause!r}")
            pr.extend(errs)
            errs.clear()
            check("paused /pay/cart preserves buyer's sessionStorage cart", pr)

            # 3e. Catalog + Add to cart keeps keyboard focus inside the item card across re-render.
            pr = []
            p.evaluate('window.sessionStorage.removeItem("ebp_pay_cart_v1")')
            p.goto(srv.origin + "/pay")
            p.wait_for_timeout(150)
            p.focus('[data-slug="coffee"] .cart-add-btn')
            p.keyboard.press("Enter")
            p.wait_for_timeout(100)
            if not p.evaluate('document.activeElement && document.activeElement.closest("[data-slug=\\"coffee\\"]") !== null'):
                pr.append("pressing Enter on catalog + Add to cart dropped keyboard focus out of card")
            pr.extend(errs)
            errs.clear()
            check("catalog cart button re-render preserves keyboard focus", pr)

            # 4. All-sold-out ?i= clears sessionStorage without redirect loop.
            pr = []
            p.evaluate(
                'window.sessionStorage.setItem("ebp_pay_cart_v1", JSON.stringify({currency:"USD",items:[{slug:"soldout",qty:1}]}))'
            )
            hits_before = srv.cart_hits
            p.goto(srv.origin + "/pay/cart?i=soldout:1")
            p.wait_for_timeout(250)
            if srv.cart_hits - hits_before != 1:
                pr.append(f"expected exactly 1 /pay/cart hit (no redirect loop), got {srv.cart_hits - hits_before}")
            if p.evaluate('window.sessionStorage.getItem("ebp_pay_cart_v1")') is not None:
                pr.append("all-sold-out ?i= must clear stale sessionStorage cart")
            if not p.is_visible("#cart-empty-state"):
                pr.append("all-sold-out ?i= must show #cart-empty-state")
            pr.extend(errs)
            errs.clear()
            check("all-sold-out /pay/cart clears storage without redirect loop", pr)

            # 5. Checkout preserves cart while pending, clears ONLY when paid, routes paid Back link to /pay.
            pr = []
            p.evaluate(
                'window.sessionStorage.setItem("ebp_pay_cart_v1", JSON.stringify({currency:"USD",items:[{slug:"coffee",qty:2},{slug:"mug",qty:1}]}))'
            )
            srv.inv_status = "pending"
            p.goto(srv.origin + "/i/inv_cart_1")
            p.wait_for_timeout(350)
            if p.evaluate('window.sessionStorage.getItem("ebp_pay_cart_v1")') is None:
                pr.append("pending checkout must NOT clear sessionStorage cart")
            if p.get_attribute("#back-link", "href") != "/pay/cart":
                pr.append(f"pending cart checkout Back link must go to /pay/cart, got {p.get_attribute('#back-link', 'href')!r}")

            srv.inv_status = "paid"
            p.reload()
            p.wait_for_timeout(350)
            if p.evaluate('window.sessionStorage.getItem("ebp_pay_cart_v1")') is not None:
                pr.append("paid cart checkout must clear sessionStorage cart")
            back_paid = p.get_attribute("#back-link", "href")
            if not back_paid or not back_paid.endswith("/pay"):
                pr.append(f"paid cart checkout Back link must go to /pay, got {back_paid!r}")
            pr.extend(errs)
            errs.clear()
            check("checkout keeps cart while pending and clears only when paid", pr)
            ctx.close()

            # 6. Zero-JS graceful degradation check.
            nojs_ctx = browser.new_context(viewport={"width": 390, "height": 844}, java_script_enabled=False)
            np = nojs_ctx.new_page()
            pr = []
            np.goto(srv.origin + "/pay")
            if np.locator('.card-actions[data-slug="coffee"]').count() != 1:
                pr.append("expected .card-actions[data-slug='coffee'] element in DOM")
            if np.is_visible('.card-actions[data-slug="coffee"]') or np.is_visible("#cart-bar"):
                pr.append("with JS disabled, .card-actions and #cart-bar must remain hidden")
            np.goto(srv.origin + "/pay/cart?i=coffee:2,mug:1")
            if np.is_visible('[data-slug="coffee"] [data-cart-step]') or np.is_visible('[data-slug="coffee"] [data-cart-remove]'):
                pr.append("with JS disabled, JS-only stepper and Remove buttons must stay hidden")
            if not np.is_visible('[data-slug="coffee"] [data-cart-static-qty]'):
                pr.append("with JS disabled, static Qty label must remain visible")
            if "Pay USD 54.99 with Bitcoin" not in np.inner_text("#cart-submit-btn"):
                pr.append("with JS disabled, SSR submit total must remain intact")
            check("zero-JS progressive enhancement hides inert buttons", pr)
            nojs_ctx.close()

            # 7. Blocked sessionStorage (e.g. hardened iframe / privacy mode) keeps cart buttons hidden with zero errors.
            nostor_ctx = browser.new_context(viewport={"width": 390, "height": 844})
            nostor_ctx.add_init_script(
                'Object.defineProperty(window, "sessionStorage", { get() { throw new Error("blocked"); } });'
            )
            sp = nostor_ctx.new_page()
            serrs = []
            sp.on("pageerror", lambda e: serrs.append(str(e)))
            watch_csp(sp, serrs)
            pr = []
            sp.goto(srv.origin + "/pay")
            sp.wait_for_timeout(150)
            if sp.is_visible('.card-actions[data-slug="coffee"]') or sp.is_visible("#cart-bar"):
                pr.append("with blocked sessionStorage, .card-actions and #cart-bar must stay hidden")
            sp.goto(srv.origin + "/pay/coffee")
            sp.wait_for_timeout(150)
            if sp.is_visible("#item-cart-box"):
                pr.append("with blocked sessionStorage, #item-cart-box must stay hidden")
            pr.extend(serrs)
            check("blocked sessionStorage keeps cart controls hidden without errors", pr)
            nostor_ctx.close()

            # 8. Flat-rate shipping: live pay-qty.js total, /pay sticky bar max-shipping preview, and /pay/cart breakdown updates/hiding (390px).
            ship_ctx = browser.new_context(viewport={"width": 390, "height": 844})
            shp = ship_ctx.new_page()
            sherrs = []
            shp.on("pageerror", lambda e: sherrs.append(str(e)))
            watch_csp(shp, sherrs)
            pr = []

            # 8a. Single-item /pay/poster ($20.00 + $5.00 flat shipping once per order + shipping requirements note)
            shp.goto(srv.origin + "/pay/poster")
            shp.wait_for_timeout(150)
            if shp.inner_text("#pay-submit-btn").strip() != "Pay USD 25.00 with Bitcoin":
                pr.append(f"qty=1 submit must include $5 shipping -> USD 25.00, got {shp.inner_text('#pay-submit-btn')!r}")
            if "Total: USD 25.00 (includes USD 5.00 shipping)" not in shp.inner_text("#qty-total"):
                pr.append(f"qty=1 #qty-total unexpected: {shp.inner_text('#qty-total')!r}")
            if "continental 48 US states" not in shp.inner_text(".ship-reqs"):
                pr.append(f"/pay/poster must display shipping requirements note, got {shp.inner_text('.ship-reqs')!r}")
            shp.select_option("#quantity", "3")
            shp.wait_for_timeout(100)
            if shp.inner_text("#pay-submit-btn").strip() != "Pay USD 65.00 with Bitcoin":
                pr.append(f"qty=3 submit must add shipping once -> USD 65.00, got {shp.inner_text('#pay-submit-btn')!r}")
            if "Total for 3: USD 60.00 + USD 5.00 shipping = USD 65.00" not in shp.inner_text("#qty-total"):
                pr.append(f"qty=3 #qty-total unexpected: {shp.inner_text('#qty-total')!r}")
            pr.extend(overflow_problem(shp, "/pay/poster shipping"))

            # 8b. /pay storefront sticky cart bar applies max flat shipping across poster ($5) + hoodie ($8) + coffee (none).
            shp.goto(srv.origin + "/pay")
            shp.wait_for_timeout(150)
            shp.click('[data-slug="poster"] .cart-add-btn')
            shp.wait_for_timeout(100)
            if "USD 25.00 (incl. USD 5.00 shipping)" not in shp.inner_text("#cart-bar-total"):
                pr.append(f"expected $25.00 incl. $5.00 shipping in bar, got {shp.inner_text('#cart-bar-total')!r}")
            shp.click('[data-slug="hoodie"] .cart-add-btn')
            shp.click('[data-slug="coffee"] .cart-add-btn')
            shp.wait_for_timeout(100)
            # 20.00 + 45.00 + 19.99 = 84.99 subtotal + max(5, 8, 0) = 8.00 -> 92.99
            if "USD 92.99 (incl. USD 8.00 shipping)" not in shp.inner_text("#cart-bar-total"):
                pr.append(f"expected $92.99 incl. $8.00 shipping in bar, got {shp.inner_text('#cart-bar-total')!r}")
            pr.extend(overflow_problem(shp, "/pay shipping bar"))

            # 8c. /pay/cart breakdown & #cart-ship-reqs update dynamically from $8 -> $5 -> hidden when removing shipped items.
            shp.goto(srv.origin + "/pay/cart?i=poster:2,hoodie:1,coffee:1")
            shp.wait_for_timeout(150)
            if not shp.is_visible("#cart-breakdown"):
                pr.append("#cart-breakdown must be visible when shipped items are present")
            if shp.inner_text("#cart-subtotal").strip() != "USD 104.99":
                pr.append(f"expected subtotal USD 104.99, got {shp.inner_text('#cart-subtotal')!r}")
            if shp.inner_text("#cart-shipping").strip() != "USD 8.00":
                pr.append(f"expected shipping USD 8.00, got {shp.inner_text('#cart-shipping')!r}")
            if shp.inner_text("#cart-grand-total").strip() != "USD 112.99":
                pr.append(f"expected grand total USD 112.99, got {shp.inner_text('#cart-grand-total')!r}")
            reqs_txt = shp.inner_text("#cart-ship-reqs").strip()
            if "Signed Poster: We only ship to the continental 48 US states" not in reqs_txt or "Bitcoin Hoodie: Ships worldwide via tracked post." not in reqs_txt:
                pr.append(f"expected both labeled shipping notes in #cart-ship-reqs, got {reqs_txt!r}")
            if "coordinate shipping and fulfill your order" not in shp.inner_text("#cart-contact-hint"):
                pr.append(f"expected shipping contact hint while shipped items in cart, got {shp.inner_text('#cart-contact-hint')!r}")
            pr.extend(overflow_problem(shp, "/pay/cart shipping breakdown"))

            # Remove hoodie ($8 shipping) -> shipping drops to poster's $5.00 and #cart-ship-reqs simplifies to poster's note alone!
            shp.click('[data-slug="hoodie"] [data-cart-remove]')
            shp.wait_for_timeout(100)
            if shp.inner_text("#cart-subtotal").strip() != "USD 59.99" or shp.inner_text("#cart-shipping").strip() != "USD 5.00" or shp.inner_text("#cart-grand-total").strip() != "USD 64.99":
                pr.append(f"removing hoodie should drop shipping to $5.00 -> total $64.99, got sub={shp.inner_text('#cart-subtotal')!r} ship={shp.inner_text('#cart-shipping')!r} total={shp.inner_text('#cart-grand-total')!r}")
            reqs_after = shp.inner_text("#cart-ship-reqs").strip()
            if reqs_after != "We only ship to the continental 48 US states — email for elsewhere.":
                pr.append(f"removing hoodie should show single clean shipping note, got {reqs_after!r}")

            # Remove poster ($5 shipping) -> only coffee (no shipping) remains -> #cart-breakdown, #cart-ship-reqs hide and contact hint clears shipping wording!
            shp.click('[data-slug="poster"] [data-cart-remove]')
            shp.wait_for_timeout(100)
            if shp.is_visible("#cart-breakdown"):
                pr.append("#cart-breakdown must hide once all shipped items are removed")
            if shp.is_visible("#cart-ship-reqs"):
                pr.append("#cart-ship-reqs must hide once all items with shipping notes are removed")
            if "coordinate shipping" in shp.inner_text("#cart-contact-hint") or "Used only to fulfill your order" not in shp.inner_text("#cart-contact-hint"):
                pr.append(f"#cart-contact-hint must clear shipping copy once all shipped items are removed, got {shp.inner_text('#cart-contact-hint')!r}")
            if shp.inner_text("#cart-grand-total").strip() != "USD 19.99" or shp.inner_text("#cart-submit-btn").strip() != "Pay USD 19.99 with Bitcoin":
                pr.append(f"remaining unshipped item total mismatch: {shp.inner_text('#cart-grand-total')!r} / {shp.inner_text('#cart-submit-btn')!r}")

            pr.extend(sherrs)
            check("flat-rate shipping live previews on /pay/{slug}, /pay bar, and /pay/cart breakdown (390px)", pr)
            ship_ctx.close()

            # 9. Open-limit recovery: pending checkout records ebp_last_open_invoice_v1 and
            #    #pay-open-limit-err appends a 'Return to your open payment →' link.
            ol_ctx = browser.new_context(viewport={"width": 390, "height": 844})
            olp = ol_ctx.new_page()
            olerrs = []
            olp.on("pageerror", lambda e: olerrs.append(str(e)))
            watch_csp(olp, olerrs)
            pr = []
            srv.inv_status = "pending"
            olp.goto(srv.origin + "/i/inv_cart_1")
            olp.wait_for_timeout(400)
            olp.goto(srv.origin + "/pay/open-limit")
            olp.wait_for_timeout(150)
            ret_link = olp.locator('#pay-open-limit-err .open-limit-action a')
            if not ret_link.count():
                pr.append("#pay-open-limit-err must append Return to your open payment link when open invoice is tracked")
            else:
                if ret_link.get_attribute("href") != "/i/inv_cart_1":
                    pr.append(f"unexpected open-limit return href: {ret_link.get_attribute('href')!r}")
                if "Return to your open payment" not in ret_link.inner_text():
                    pr.append(f"unexpected open-limit return text: {ret_link.inner_text()!r}")
            pr.extend(overflow_problem(olp, "/pay/open-limit"))
            pr.extend(olerrs)
            check("per-IP open-limit banner links back to the buyer's last open checkout", pr)
            ol_ctx.close()

            # 10. Multi-photo gallery (/assets/pay-page.js), scheduled drop countdown &
            #     live reveal, and per-item custom checkout questions in cart.
            pg_ctx = browser.new_context(viewport={"width": 390, "height": 844})
            pgp = pg_ctx.new_page()
            pgerrs = []
            pgp.on("pageerror", lambda e: pgerrs.append(str(e)))
            watch_csp(pgp, pgerrs)
            pr = []

            pgp.goto(srv.origin + "/pay/jacket")
            pgp.wait_for_timeout(150)
            if not pgp.is_visible("[data-gallery-prev]") or not pgp.is_visible("[data-gallery-next]"):
                pr.append("gallery prev/next buttons must reveal under JS")
            pgp.click('[data-gallery-thumb="1"]')
            pgp.wait_for_timeout(80)
            if pgp.get_attribute("#item-hero-img", "src") != "/pay/jacket/image?n=1&v=bbb":
                pr.append(f"thumb 2 click did not update hero src: {pgp.get_attribute('#item-hero-img', 'src')!r}")
            if pgp.inner_text("#gallery-count").strip() != "2 / 3":
                pr.append(f"expected gallery count '2 / 3', got {pgp.inner_text('#gallery-count')!r}")
            pgp.click("[data-gallery-next]")
            pgp.wait_for_timeout(80)
            if pgp.inner_text("#gallery-count").strip() != "3 / 3":
                pr.append(f"expected gallery count '3 / 3' after next, got {pgp.inner_text('#gallery-count')!r}")
            pgp.keyboard.press("ArrowLeft")
            pgp.wait_for_timeout(80)
            if pgp.inner_text("#gallery-count").strip() != "2 / 3":
                pr.append(f"expected gallery count '2 / 3' after ArrowLeft, got {pgp.inner_text('#gallery-count')!r}")
            # Focusing a thumbnail and pressing ArrowRight must move keyboard focus to the new active thumb.
            pgp.focus('[data-gallery-thumb="1"]')
            pgp.keyboard.press("ArrowRight")
            pgp.wait_for_timeout(80)
            if pgp.inner_text("#gallery-count").strip() != "3 / 3":
                pr.append(f"expected gallery count '3 / 3' after thumb ArrowRight, got {pgp.inner_text('#gallery-count')!r}")
            focused_thumb = pgp.evaluate("document.activeElement && document.activeElement.getAttribute('data-gallery-thumb')")
            if focused_thumb != "2":
                pr.append(f"expected keyboard focus to follow active thumb '2', got {focused_thumb!r}")
            if not pgp.is_visible('select[name="q_q1"]') or not pgp.is_visible('input[name="q_q2"]'):
                pr.append("custom checkout questions must be visible on /pay/jacket")
            pr.extend(overflow_problem(pgp, "/pay/jacket"))

            pgp.goto(srv.origin + "/pay/drop")
            pgp.wait_for_timeout(150)
            cd_txt = pgp.inner_text("[data-drop-countdown]").strip()
            if "Opens in " not in cd_txt:
                pr.append(f"expected future drop countdown to start with 'Opens in ', got {cd_txt!r}")
            if pgp.is_visible("[data-drop-ready]"):
                pr.append("[data-drop-ready] must stay hidden before drop time")
            if not pgp.is_visible(".waitlist-form input[name='waitlist_contact']"):
                pr.append("waitlist contact input must be visible on /pay/drop")
            pr.extend(overflow_problem(pgp, "/pay/drop"))

            pgp.goto(srv.origin + "/pay/drop-skewed")
            pgp.wait_for_timeout(150)
            skew_txt = pgp.inner_text("[data-drop-countdown]").strip()
            if "Opens in " not in skew_txt:
                pr.append(f"data-server-now clock skew must keep countdown active, got {skew_txt!r}")
            if pgp.is_visible("[data-drop-ready]"):
                pr.append("[data-drop-ready] must stay hidden when server_now < drop_at despite fast client clock")

            pgp.goto(srv.origin + "/pay/dir-drop")
            pgp.wait_for_timeout(150)
            pill_txt = pgp.inner_text("[data-drop-date]").strip()
            if not pill_txt.startswith("Drops ") or "UTC" in pill_txt:
                pr.append(f"expected /pay drop pill to localize away from UTC, got {pill_txt!r}")

            pgp.goto(srv.origin + "/pay/drop-live")
            pgp.wait_for_timeout(150)
            live_txt = pgp.inner_text("[data-drop-countdown]").strip()
            if live_txt != "Drop is live now!":
                pr.append(f"expected past drop countdown 'Drop is live now!', got {live_txt!r}")
            if not pgp.is_visible("[data-drop-ready]"):
                pr.append("[data-drop-ready] must reveal once drop time has passed")
            pr.extend(overflow_problem(pgp, "/pay/drop-live"))

            pgp.goto(srv.origin + "/pay/cart-q")
            pgp.wait_for_timeout(150)
            if not pgp.locator('select[name="q_coffee__q1"]').count() or not pgp.locator('input[name="q_mug__q2"]').count():
                pr.append("cart per-item custom questions must render for both rows")
            pr.extend(overflow_problem(pgp, "/pay/cart-q"))
            pgp.click('[data-slug="coffee"] [data-cart-remove]')
            pgp.wait_for_timeout(100)
            if pgp.locator('select[name="q_coffee__q1"]').count():
                pr.append("removing coffee row must remove its custom question from DOM")
            if not pgp.locator('input[name="q_mug__q2"]').count():
                pr.append("removing coffee row must keep mug's custom question intact")

            pr.extend(pgerrs)
            check("multi-photo gallery, scheduled drop countdown/live reveal, and cart custom questions (390px)", pr)
            pg_ctx.close()

            # 11. Required-field gating on directory & item pages + cross-page answer/contact persistence.
            req_ctx = browser.new_context(viewport={"width": 390, "height": 844})
            rp = req_ctx.new_page()
            rerrs = []
            rp.on("pageerror", lambda e: rerrs.append(str(e)))
            watch_csp(rp, rerrs)
            rr = []

            rp.goto(srv.origin + "/pay/dir-req")
            rp.wait_for_timeout(150)
            sa_link = rp.locator('[data-slug="sticker-a"] a.cart-options-btn')
            sb_link = rp.locator('[data-slug="sticker-b"] a.cart-options-btn')
            co_link = rp.locator('[data-slug="contact-only"] a.cart-options-btn')
            if sa_link.count() != 1 or sa_link.inner_text().strip() != "Select options":
                rr.append("sticker-a with required question must render 'Select options' link on directory")
            if sb_link.count() != 1 or sb_link.inner_text().strip() != "Select options":
                rr.append("sticker-b with required question must render 'Select options' link on directory")
            if co_link.count() != 1 or co_link.inner_text().strip() != "View & add to cart":
                rr.append("contact-only item must render 'View & add to cart' link before contact is saved")
            if rp.locator('[data-cart-item] button.cart-add-btn').count() != 0:
                rr.append("directory must not expose direct Add to cart buttons for items with unmet required fields")
            rr.extend(overflow_problem(rp, "/pay/dir-req"))

            # Navigate to sticker-a via Select options link and verify placement + gating.
            sa_link.click()
            rp.wait_for_url("**/pay/sticker-a")
            rp.wait_for_timeout(150)
            order_ok = rp.evaluate("""() => {
                const q = document.querySelector('.questions-box');
                const c = document.querySelector('.contact-box');
                const cart = document.getElementById('item-cart-box');
                const pay = document.getElementById('pay-submit-btn');
                if (!q || !c || !cart || !pay) return false;
                return Boolean(
                    (q.compareDocumentPosition(c) & Node.DOCUMENT_POSITION_FOLLOWING) &&
                    (c.compareDocumentPosition(cart) & Node.DOCUMENT_POSITION_FOLLOWING) &&
                    (cart.compareDocumentPosition(pay) & Node.DOCUMENT_POSITION_FOLLOWING)
                );
            }""")
            if not order_ok:
                rr.append("item-cart-box must appear after questions-box and contact-box and before pay-submit-btn")
            if not rp.is_disabled("#item-add-cart-btn"):
                rr.append("Add to cart on /pay/sticker-a must start disabled until required fields are filled")
            if not rp.is_visible("#item-cart-req-hint"):
                rr.append("#item-cart-req-hint must be visible while Add to cart is gated")
            rp.select_option("#q_q1", "Big 3 inch")
            rp.wait_for_timeout(80)
            if not rp.is_disabled("#item-add-cart-btn"):
                rr.append("Add to cart must remain disabled after question when required contact is still blank")
            if "email or X / Nostr handle" not in rp.inner_text("#item-cart-req-hint"):
                rr.append(f"unexpected contact hint text: {rp.inner_text('#item-cart-req-hint')!r}")
            rp.fill("#contact_email", "alice@example.com")
            rp.wait_for_timeout(80)
            if rp.is_disabled("#item-add-cart-btn"):
                rr.append("Add to cart must enable once required question and email are entered")
            if rp.is_visible("#item-cart-req-hint"):
                rr.append("#item-cart-req-hint must hide once required fields are satisfied")
            rp.click("#item-add-cart-btn")
            rp.wait_for_timeout(120)
            if not rp.is_visible("#item-cart-feedback"):
                rr.append("clicking Add to cart on /pay/sticker-a must show added feedback")
            rr.extend(overflow_problem(rp, "/pay/sticker-a"))

            # Return to directory: sticker-a is in cart, sticker-b still requires Select options,
            # while contact-only upgrades to + Add to cart because contact is already saved.
            rp.goto(srv.origin + "/pay/dir-req")
            rp.wait_for_timeout(150)
            if rp.locator('[data-slug="sticker-a"] .cart-step-qty').inner_text().strip() != "1":
                rr.append("sticker-a must show stepper qty 1 on directory after adding")
            if rp.locator('[data-slug="sticker-b"] a.cart-options-btn').count() != 1:
                rr.append("sticker-b must STILL require 'Select options' on directory")
            if rp.locator('[data-slug="contact-only"] button.cart-add-btn').count() != 1:
                rr.append("contact-only item should upgrade to '+ Add to cart' once contact is saved in cart")

            # Visit sticker-b: contact should auto-prefill without re-entry, while required question still gates Add to cart.
            rp.locator('[data-slug="sticker-b"] a.cart-options-btn').click()
            rp.wait_for_url("**/pay/sticker-b")
            rp.wait_for_timeout(150)
            if rp.input_value("#contact_email") != "alice@example.com":
                rr.append(f"expected pre-filled contact_email on sticker-b, got {rp.input_value('#contact_email')!r}")
            if not rp.is_visible("#contact-saved-hint"):
                rr.append("#contact-saved-hint must be visible when contact was pre-filled from cart")
            if not rp.is_disabled("#item-add-cart-btn"):
                rr.append("Add to cart on sticker-b must remain disabled until its required question is answered")
            if "Answer the required question above" not in rp.inner_text("#item-cart-req-hint"):
                rr.append(f"unexpected question-only hint text: {rp.inner_text('#item-cart-req-hint')!r}")
            rp.select_option("#q_q1", "Small 2 inch")
            rp.wait_for_timeout(80)
            if rp.is_disabled("#item-add-cart-btn"):
                rr.append("Add to cart on sticker-b must enable once its required question is answered")
            rp.click("#item-add-cart-btn")
            rp.wait_for_timeout(120)

            # Open /pay/cart-req and confirm both items' dropdown selections and buyer email persisted.
            rp.goto(srv.origin + "/pay/cart-req")
            rp.wait_for_timeout(150)
            if rp.input_value('select[name="q_sticker-a__q1"]') != "Big 3 inch":
                rr.append(f"sticker-a answer did not persist to cart: {rp.input_value('select[name=\"q_sticker-a__q1\"]')!r}")
            if rp.input_value('select[name="q_sticker-b__q1"]') != "Small 2 inch":
                rr.append(f"sticker-b answer did not persist to cart: {rp.input_value('select[name=\"q_sticker-b__q1\"]')!r}")
            if rp.input_value("#contact_email") != "alice@example.com":
                rr.append(f"buyer contact_email did not persist to cart: {rp.input_value('#contact_email')!r}")
            rr.extend(overflow_problem(rp, "/pay/cart-req"))

            rr.extend(rerrs)
            check("cart required-field gating, item-page button placement, and cross-page answer/contact persistence (390px)", rr)
            req_ctx.close()
            browser.close()
    finally:
        srv.stop()

    print(f"\n{sum(results)}/{len(results)} cart E2E checks passed.")
    if not all(results):
        sys.exit(1)


if __name__ == "__main__":
    main()
