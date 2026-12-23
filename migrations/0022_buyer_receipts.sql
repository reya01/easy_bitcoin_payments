-- Unguessable buyer receipt links (/r/{token}) for paid invoices.
-- Permanent capability URL designed to grow additively across 1.x:
--   v0.5  payment receipt (no buyer account or email needed)
--   v1.1  quantity purchased
--   v1.2  digital downloads & claimed license keys (with owner revocation)
--   v1.3  micro-store fulfilment status & tracking
--
-- Tokens are 256-bit OS-random (`rcpt_<64 hex>`): stored hashed for lookup
-- and encrypted at rest via SecretBox (AAD bound to `buyer_receipt:<invoice_id>`)
-- so reloading /i/{id} after payment returns the exact same receipt link.
CREATE TABLE IF NOT EXISTS buyer_receipts (
    id          TEXT PRIMARY KEY,
    invoice_id  TEXT NOT NULL UNIQUE REFERENCES invoices(id) ON DELETE CASCADE,
    token_hash  TEXT NOT NULL UNIQUE,
    token_enc   TEXT NOT NULL,
    revoked_at  INTEGER,
    created_at  INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_buyer_receipts_invoice ON buyer_receipts(invoice_id);
