-- Performance indexes for hot watcher, checkout, dashboard, delivery, and
-- retention queries. Additive only (CREATE INDEX IF NOT EXISTS); changes no
-- table schemas, data, or query semantics.

-- invoices: watcher expiry sweep, open counts, paginated lists, reconcile,
-- checkout order_id idempotency, legacy on-chain unmatched lookup, suggestions.
CREATE INDEX IF NOT EXISTS idx_invoices_status_expires
    ON invoices(status, expires_at);
CREATE INDEX IF NOT EXISTS idx_invoices_onchain_address_nonempty
    ON invoices(onchain_address) WHERE onchain_address != '';
CREATE INDEX IF NOT EXISTS idx_invoices_store_created
    ON invoices(store_id, created_at DESC, id);
CREATE INDEX IF NOT EXISTS idx_invoices_store_status_created
    ON invoices(store_id, status, created_at DESC, id);
CREATE INDEX IF NOT EXISTS idx_invoices_store_source_created
    ON invoices(store_id, source, created_at DESC, id);
CREATE INDEX IF NOT EXISTS idx_invoices_created
    ON invoices(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_invoices_paid_at
    ON invoices(paid_at, status, paid_sats) WHERE paid_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_invoices_store_order
    ON invoices(store_id, order_id) WHERE order_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_invoices_store_customer_name
    ON invoices(store_id, customer_name, created_at DESC) WHERE customer_name IS NOT NULL;

-- payments: lookup by txid alone (0002 changed idx_payments_txid to (invoice_id, txid),
-- leaving already_recorded and record_unmatched without a txid-leading index).
CREATE INDEX IF NOT EXISTS idx_payments_txid_lookup
    ON payments(txid) WHERE txid IS NOT NULL;

-- unmatched_payments: scoped per-invoice lookup, unresolved Home/alerts counts,
-- Alerts list ordering, and late manual-invoice notification check.
CREATE INDEX IF NOT EXISTS idx_unmatched_invoice
    ON unmatched_payments(invoice_id) WHERE invoice_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_unmatched_unresolved
    ON unmatched_payments(detected_at DESC, id) WHERE resolved_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_unmatched_list_order
    ON unmatched_payments(resolved_at IS NOT NULL, detected_at DESC, id);
CREATE INDEX IF NOT EXISTS idx_unmatched_address
    ON unmatched_payments(address, detected_at);

-- webhook_deliveries: store delivery log pagination, Home pending/failed counts,
-- and retention cleanup.
CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_store_created
    ON webhook_deliveries(store_id, created_at DESC, id);
CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_store_status_created
    ON webhook_deliveries(store_id, status, created_at DESC, id);
CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_status_created
    ON webhook_deliveries(status, created_at);
CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_failed_endpoint
    ON webhook_deliveries(store_id, endpoint_id)
    WHERE status = 'failed';

-- audit_log: Home last-backup lookup, audit log pagination, and retention cleanup.
CREATE INDEX IF NOT EXISTS idx_audit_log_action_created
    ON audit_log(action, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_audit_log_created
    ON audit_log(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_audit_log_store_created_id
    ON audit_log(store_id, created_at DESC, id);

-- settlements: Home waiting-renewals count, reconcile sweeps, and unclear-send lookup.
CREATE INDEX IF NOT EXISTS idx_settlements_kind_status_created
    ON settlements(kind, status, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_settlements_unsettled
    ON settlements(created_at ASC, status)
    WHERE status IN ('unknown', 'sending');

-- branta_outbox: Home/worker monthly usage, stale sending, failed, and pending counts.
CREATE INDEX IF NOT EXISTS idx_branta_outbox_status_updated
    ON branta_outbox(status, updated_at);
CREATE INDEX IF NOT EXISTS idx_branta_outbox_status_expires
    ON branta_outbox(status, expires_at);
