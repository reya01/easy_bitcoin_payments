# Developer API Quickstart

Add self-hosted Bitcoin checkout (**Lightning + Ark**) to any custom website, SaaS, or backend in 5 minutes using Easy Bitcoin Payments' existing REST API and signed webhooks — no WooCommerce plugin required, no extra services, and no software fees.

> **Don't want to write code?** Open **Get Paid → Pay Pages** on your payment server for copy-paste website buttons, hosted tip/donation pages, or a built-in One-page store with multi-item cart.
>
> **Status:** EBP is still experimental. Start with small amounts, or test first on a signet server (`EBP_MODE=test` / play money).

---

## What you need (on your payment server)

Set up your EBP server first ([START_HERE.md](START_HERE.md) or [START_HERE_ADVANCED.md](START_HERE_ADVANCED.md)), then grab two values from **your payment server** (`/admin`):

1. **Base URL + Store API key (`ebp_sk_…`)**
   - Shown once when setup finishes (save it in your password manager or secrets store).
   - Need a fresh one? On your payment server, open **Connect → Connect your WooCommerce shop** and click **Make a new API key**.
   - **Blast-radius limit by design:** a store API key can only create, read, list, export, and cancel `source = "shop"` invoices. It cannot see manual invoices, buyer contact details, balances, recovery words, or payout settings.
2. **Webhook URL + signing secret (`whsec_…`)**
   - Either save **Your shop's webhook address** under **Connect → Connect your WooCommerce shop** (receives all `invoice.*` events for API-created invoices, including `invoice.underpaid` and `invoice.expired`), **or** add a dedicated HTTPS endpoint under **Connect → Paid notifications for your own tools (Pay Pages & custom webhooks)** (up to 5 endpoints; the dashboard UI offers checkboxes for `pay_link.paid`/`pay_link.overpaid` and `invoice.paid`/`invoice.overpaid`, and the admin API also accepts `invoice.underpaid` and `invoice.expired`).
   - Both sign requests with the exact same `X-EBP-Signature` header and use the same durable retry outbox.

---

## Step 1 — Create an invoice & redirect to checkout

Call `POST /api/v1/invoices` from **your backend** (never expose `ebp_sk_…` in browser JavaScript) with either `fiat` **or** `sats` (not both). Supported fiat currencies: `USD`, `EUR`, `GBP`, `CHF`, `CAD`, `AUD`, `JPY`.

### `curl`

```bash
curl -sS -X POST "$EBP_URL/api/v1/invoices" \
  -H "Authorization: Bearer $EBP_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "order_id": "ord_1042",
    "fiat": { "currency": "USD", "amount": "25.00" },
    "expiry_minutes": 20,
    "return_url": "https://example.com/orders/ord_1042",
    "metadata": { "plan": "pro" }
  }'
```

*(For a sats-priced invoice, replace `"fiat": { ... }` with `"sats": 25000`.)*

### JavaScript (Node 18+ `fetch`)

```js
const res = await fetch(`${process.env.EBP_URL}/api/v1/invoices`, {
  method: "POST",
  headers: {
    "Authorization": `Bearer ${process.env.EBP_API_KEY}`,
    "Content-Type": "application/json",
  },
  body: JSON.stringify({
    order_id: "ord_1042",
    fiat: { currency: "USD", amount: "25.00" }, // or replace `fiat` with `sats: 25000`
    expiry_minutes: 20,
    return_url: "https://example.com/orders/ord_1042",
    metadata: { plan: "pro" },
  }),
});
if (!res.ok) throw new Error(`EBP ${res.status}: ${await res.text()}`);
const invoice = await res.json();
// Redirect the customer's browser to invoice.checkout_url
```

### Python (`urllib.request`, stdlib only)

```python
import json, os, urllib.request

body = json.dumps({
    "order_id": "ord_1042",
    "fiat": {"currency": "USD", "amount": "25.00"},  # or replace "fiat" with "sats": 25000
    "expiry_minutes": 20,
    "return_url": "https://example.com/orders/ord_1042",
    "metadata": {"plan": "pro"},
}).encode()

req = urllib.request.Request(
    f"{os.environ['EBP_URL'].rstrip('/')}/api/v1/invoices",
    data=body,
    headers={
        "Authorization": f"Bearer {os.environ['EBP_API_KEY']}",
        "Content-Type": "application/json",
    },
    method="POST",
)
with urllib.request.urlopen(req, timeout=10) as resp:
    invoice = json.loads(resp.read())
# Redirect the customer's browser to invoice["checkout_url"]
```

### Response (`201 Created`, or `200 OK` on an idempotent retry)

```json
{
  "id": "inv_0123456789abcdef0123456789abcdef",
  "status": "pending",
  "amount_sats": 25000,
  "paid_sats": 0,
  "fiat_currency": "USD",
  "fiat_amount": "25.00",
  "rate": "100000.00",
  "rate_source": "median(5)",
  "rate_locked_at": "2026-12-31T12:00:00Z",
  "checkout_url": "https://pay.example.com/i/inv_0123456789abcdef0123456789abcdef",
  "ark_address": "ark1qexampledummyaddressdonotsend",
  "lightning_invoice": "lnbc250u1pexampledummybolt11invoice",
  "lightning_fee_estimate_sat": 10,
  "expires_at": "2026-12-31T12:20:00Z",
  "created_at": "2026-12-31T12:00:00Z",
  "paid_at": null,
  "order_id": "ord_1042",
  "metadata": {
    "plan": "pro",
    "return_url": "https://example.com/orders/ord_1042",
    "lightning_fee_estimate_sat": 10
  }
}
```

Send your customer to `checkout_url`. EBP renders the hosted checkout page (Lightning default + Ark tab, live payment updates, underpayment top-up prompts, optional Branta verification, buyer receipt link at `/r/{token}`, and the **Back to the shop** link using `return_url`).

**Built-in idempotency:** if your backend retries `POST /api/v1/invoices` with the same `order_id` and same amount while an invoice is still open, EBP returns that existing invoice with `200 OK` instead of creating a duplicate.

---

## Step 2 — Verify the signed webhook & confirm before fulfilling

When an invoice transitions state, EBP `POST`s JSON to your webhook URL with these headers:

```text
Content-Type: application/json
X-EBP-Event: invoice.paid
X-EBP-Idempotency-Key: inv_0123456789abcdef0123456789abcdef:invoice.paid:25000
X-EBP-Signature: t=1798718520,v1=<hex HMAC-SHA256(secret, "<t>.<raw_body>")>
```

Example `invoice.paid` payload:

```json
{
  "event": "invoice.paid",
  "invoice_id": "inv_0123456789abcdef0123456789abcdef",
  "store_id": "str_0123456789abcdef",
  "order_id": "ord_1042",
  "source": "shop",
  "status": "paid",
  "amount_sats": 25000,
  "paid_sats": 25000,
  "paid_at": "2026-12-31T12:02:00Z"
}
```

*(A test ping from **Connect → Connect your WooCommerce shop → Send a test notification** or a custom webhook's **Test** button sends `X-EBP-Event: webhook.test` with `{"test": true, "message": "..."}`. Pay Page webhooks send `pay_link.paid` / `pay_link.overpaid` with a `pay_link` object containing slug, title, quantity, optional `items`, optional `shipping`, optional `answers`, and opt-in `contact`.)*

### Four rules for every webhook receiver

1. **Verify `X-EBP-Signature` over the raw request bytes** (never re-serialized JSON) using constant-time comparison, and reject timestamps older than **300 seconds (5 minutes)**.
2. **Deduplicate on `X-EBP-Idempotency-Key`.** Deliveries are at-least-once.
3. **Confirm with `GET /api/v1/invoices/{id}` before fulfilling.** Treat the server's answer (`status` is `"paid"` or `"overpaid"`) as the source of truth, not the webhook body alone.
4. **Return HTTP `200` with JSON or plain text** (for example `{"ok": true}` or `OK`). Do not return an HTML document (`<!doctype html>` / `<html>`), which EBP treats as a misconfigured URL.

### Verify & confirm in Node.js (zero dependencies)

```js
import crypto from "node:crypto";

export function verifyEbpSignature(secret, header, rawBodyBuf, nowSecs = Math.floor(Date.now() / 1000)) {
  if (!header) return false;
  let ts, sig;
  for (const part of header.split(",")) {
    const trimmed = part.trim();
    if (trimmed.startsWith("t=")) {
      const raw = trimmed.slice(2);
      if (/^\d+$/.test(raw)) ts = Number(raw);
    } else if (trimmed.startsWith("v1=")) {
      sig = trimmed.slice(3);
    }
  }
  if (!Number.isSafeInteger(ts) || !sig || Math.abs(nowSecs - ts) > 300) return false;

  const expected = crypto
    .createHmac("sha256", secret)
    .update(`${ts}.`)
    .update(rawBodyBuf)
    .digest("hex");

  const a = Buffer.from(expected, "utf8");
  const b = Buffer.from(sig, "utf8");
  return a.length === b.length && crypto.timingSafeEqual(a, b);
}

// Inside your POST /webhooks/ebp handler (using the raw request bytes):
// 1. Check verifyEbpSignature(process.env.EBP_WEBHOOK_SECRET, req.headers["x-ebp-signature"], rawBody)
// 2. Check req.headers["x-ebp-idempotency-key"] has not already been processed
// 3. If event === "webhook.test", return 200 {"ok": true}
// 4. For invoice.paid / invoice.overpaid, fetch GET ${EBP_URL}/api/v1/invoices/${payload.invoice_id}
//    with Authorization: Bearer ${EBP_API_KEY} and fulfill when status === "paid" || status === "overpaid"
```

### Verify & confirm in Python (stdlib only)

```python
import hashlib, hmac, time

def verify_ebp_signature(secret: str, header: str | None, raw_body: bytes, now_secs: int | None = None) -> bool:
    if not header:
        return False
    ts, sig = None, None
    for part in header.split(","):
        part = part.strip()
        if part.startswith("t="):
            try:
                ts = int(part[2:])
            except ValueError:
                return False
        elif part.startswith("v1="):
            sig = part[3:]
    now = int(time.time()) if now_secs is None else now_secs
    if ts is None or sig is None or abs(now - ts) > 300:
        return False

    mac = hmac.new(secret.encode("utf-8"), digestmod=hashlib.sha256)
    mac.update(f"{ts}.".encode("utf-8"))
    mac.update(raw_body)
    return hmac.compare_digest(mac.hexdigest(), sig)
```

---

## Step 3 — Endpoint reference & lifecycle

All `/api/v1/invoices*` routes below take `Authorization: Bearer <api key>` and are scoped to `source = "shop"` invoices for that store.

| Method | Path | Purpose |
| --- | --- | --- |
| `POST` | `/api/v1/invoices` | Create an invoice (`fiat` or `sats`). Returns `201 Created`, or `200 OK` on an idempotent retry with the same `order_id` and amount. |
| `GET` | `/api/v1/invoices/{id}` | Fetch one invoice (`200 OK`). Source of truth for status (`paid` / `overpaid`) and optional `receipt_ref` (`RCPT-…`). |
| `GET` | `/api/v1/invoices` | List shop invoices, newest first. Optional query params: `status`, `since` (Unix seconds), `limit` (default `50`), `offset` (default `0`). |
| `POST` | `/api/v1/invoices/{id}/cancel` | Cancel a `pending` shop invoice. |
| `GET` | `/api/v1/invoices.csv` | Download shop invoices as UTF-8 CSV. |
| `GET` | `/api/v1/health` | Public health check (no auth required). |

### Invoice states

```text
pending   → paid | underpaid | overpaid | expired | cancelled
underpaid → paid | overpaid | expired
```

- Treat both **`paid`** and **`overpaid`** as settled.
- An **`underpaid`** invoice accepts top-up payments for **15 minutes** after the first partial payment (never past `expires_at`).
- A full Ark or Lightning payment arriving up to **3 hours** after `expires_at` still completes the invoice and emits `invoice.paid` / `invoice.overpaid`. Anything later or extra lands in **Alerts** (unmatched payments) on your payment server for manual review.

### Errors

Every error returns JSON with a stable `code` and plain-English `message`:

```json
{
  "error": {
    "code": "rate_limited",
    "message": "Too many payment requests in a minute. Please try again shortly."
  }
}
```

| HTTP | `error.code` | Common cause |
| --- | --- | --- |
| `400` | `bad_request` | Invalid `fiat`/`sats`, `expiry_minutes`, `return_url`, `order_id`, or `metadata` |
| `401` | `unauthorized` | Missing, malformed, or revoked `Authorization: Bearer ebp_sk_…` key |
| `404` | `not_found` | Unknown invoice ID (or not a `shop` invoice) |
| `409` | `conflict` | Payments are paused on the payment server, or invoice cannot transition (e.g. already paid/expired on cancel) |
| `429` | `rate_limited` | Exceeded `EBP_INVOICE_RATE_LIMIT_PER_MIN` (default `60` creates/minute per store) |
| `503` | `unavailable` | Temporary price-source or upstream unavailability |

### Practical limits & delivery details

- **Field bounds:** `order_id` ≤ 128 bytes; `metadata` must be a JSON object ≤ 4,096 serialized bytes; `return_url` ≤ 2,048 bytes (`http://` or `https://`, no whitespace or `user@host`); `expiry_minutes` `1..=1440` (default `20`); max amount `EBP_MAX_INVOICE_SATS` (default `100,000,000` sats).
- **Webhook retries:** first try immediately, then retries after **30 s / 5 min / 30 min / 2 h / 12 h** (6 attempts total, honoring numeric `Retry-After` on `429`/`503`). You can inspect deliveries and click **Resend** anytime under **Connect → Notification log** on your payment server.
- **SSRF & local dev:** EBP never follows webhook redirects and blocks private/loopback webhook targets by default. For local development only, set `EBP_WEBHOOK_ALLOW_PRIVATE=1` on your payment server. Custom webhook endpoints always require `https://` unless `EBP_WEBHOOK_ALLOW_PRIVATE=1` is set.

For the complete admin/operator API table, checkout JSON routes (`/i/{id}/json`, `/i/{id}/status`), and all environment variables, see [docs/dev/TECHNICAL.md](dev/TECHNICAL.md#api).
