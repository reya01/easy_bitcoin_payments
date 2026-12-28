-- Pay Page kind ('simple' vs 'store') and per-order fulfillment tracking for
-- Store item Pay Pages so merchants receive an alert, see an unhandled-order
-- badge on Get Paid, and can check off each order as processed.
ALTER TABLE pay_links ADD COLUMN kind TEXT NOT NULL DEFAULT 'simple';

-- Promote any existing Pay Page already configured with store features
-- (buyer contact, stock cap, or quantity) to kind = 'store' so its UI pill
-- and Edit / Restock type match its active order-tracking behavior.
UPDATE pay_links
SET kind = 'store'
WHERE require_contact = 1 OR stock_limit IS NOT NULL OR allow_quantity = 1;

CREATE TABLE IF NOT EXISTS pay_link_fulfillments (
    invoice_id  TEXT PRIMARY KEY REFERENCES invoices(id) ON DELETE CASCADE,
    store_id    TEXT NOT NULL REFERENCES stores(id) ON DELETE CASCADE,
    pay_link_id TEXT,
    handled_at  INTEGER,
    created_at  INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_pay_link_fulfillments_store_open
    ON pay_link_fulfillments(store_id, handled_at, created_at);
