-- Opt-in buyer fulfillment contact on Pay Pages (email and/or Nostr/X handle).
-- Contact values are encrypted at rest with SecretBox (ChaCha20-Poly1305 bound
-- to store_id + invoice_id AAD) and auto-deleted after 90 days (or after unpaid
-- invoice expiry once the late-payment window closes).
ALTER TABLE pay_links ADD COLUMN require_contact INTEGER NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS invoice_contacts (
    invoice_id  TEXT PRIMARY KEY REFERENCES invoices(id) ON DELETE CASCADE,
    store_id    TEXT NOT NULL REFERENCES stores(id) ON DELETE CASCADE,
    contact_enc TEXT NOT NULL,
    created_at  INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_invoice_contacts_created_at
    ON invoice_contacts(created_at);
