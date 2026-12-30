-- Multi-item cart line items for Pay Page / One-page store checkouts.
-- Additive only: existing single-item invoices continue reading from
-- `invoices.metadata_json`; cart invoices store one snapshot row per item
-- so editing or deleting a Pay Page later never corrupts historical orders,
-- receipts, stock settlement, or CSV exports.

CREATE TABLE invoice_line_items (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    invoice_id        TEXT    NOT NULL REFERENCES invoices(id) ON DELETE CASCADE,
    store_id          TEXT    NOT NULL REFERENCES stores(id) ON DELETE CASCADE,
    pay_link_id       TEXT,
    pay_link_slug     TEXT    NOT NULL,
    title_snapshot    TEXT    NOT NULL,
    currency          TEXT    NOT NULL,
    unit_amount_str   TEXT    NOT NULL,
    unit_amount_minor INTEGER NOT NULL,
    quantity          INTEGER NOT NULL,
    position          INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX idx_invoice_line_items_invoice
    ON invoice_line_items(invoice_id, position, id);

CREATE INDEX idx_invoice_line_items_store_link
    ON invoice_line_items(store_id, pay_link_id);
