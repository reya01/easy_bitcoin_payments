-- Opt-in custom webhook endpoints for Pay Pages and custom tools (v0.5 stage 1).
-- Leaves `stores.webhook_url` / `stores.webhook_secret` untouched for
-- WooCommerce so existing shops see zero changes and can run both side by side.
-- Designed to grow additively across 1.x as new event types arrive (v1.1 rich
-- Pay Pages, v1.2 digital delivery, v1.3 micro-store orders).
CREATE TABLE IF NOT EXISTS webhook_endpoints (
    id          TEXT PRIMARY KEY,
    store_id    TEXT NOT NULL REFERENCES stores(id) ON DELETE CASCADE,
    label       TEXT NOT NULL DEFAULT '',
    url         TEXT NOT NULL,
    secret_hash TEXT NOT NULL,
    secret_enc  TEXT NOT NULL,
    events_json TEXT NOT NULL DEFAULT '["pay_link.paid","pay_link.overpaid"]',
    active      INTEGER NOT NULL DEFAULT 1,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_webhook_endpoints_store
    ON webhook_endpoints(store_id, active, created_at);

-- NULL means the legacy shop webhook (`stores.webhook_url`); non-null points
-- at a `webhook_endpoints.id` row.
ALTER TABLE webhook_deliveries ADD COLUMN endpoint_id TEXT;
CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_endpoint
    ON webhook_deliveries(endpoint_id);
