-- Opt-in public Payment Links (/pay and /pay/{slug}).
-- Off by default until the owner turns it on in Settings. Each visitor click
-- creates a fresh single-use invoice in `invoices` with `source = 'pay_link'`
-- (no address reuse, short 15-minute expiry, strict per-IP/global/open-invoice caps).
CREATE TABLE pay_links (
    id              TEXT PRIMARY KEY,
    store_id        TEXT NOT NULL REFERENCES stores(id) ON DELETE CASCADE,
    slug            TEXT NOT NULL UNIQUE,
    title           TEXT NOT NULL,
    description     TEXT NOT NULL DEFAULT '',
    currency        TEXT NOT NULL DEFAULT 'SATS',
    fixed_amount    TEXT,
    presets_json    TEXT NOT NULL DEFAULT '[]',
    allow_custom    INTEGER NOT NULL DEFAULT 1,
    min_sats        INTEGER NOT NULL DEFAULT 1000,
    max_sats        INTEGER,
    allow_note      INTEGER NOT NULL DEFAULT 0,
    active          INTEGER NOT NULL DEFAULT 1,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
CREATE INDEX idx_pay_links_store ON pay_links(store_id, active, created_at);
CREATE INDEX idx_invoices_pay_link_open ON invoices(source, status, expires_at);
