-- Drop four early indexes completely superseded by covering/composite indexes
-- added in 0024_perf_indexes.sql:
--   idx_invoices_store_status   -> idx_invoices_store_status_created (store_id, status, created_at DESC)
--   idx_invoices_onchain_address -> idx_invoices_onchain_address_nonempty (partial WHERE onchain_address != '')
--   idx_invoices_expires_at     -> idx_invoices_status_expires (status, expires_at)
--   idx_audit_log_store         -> idx_audit_log_store_created_id (store_id, created_at DESC, id DESC)
DROP INDEX IF EXISTS idx_invoices_store_status;
DROP INDEX IF EXISTS idx_invoices_onchain_address;
DROP INDEX IF EXISTS idx_invoices_expires_at;
DROP INDEX IF EXISTS idx_audit_log_store;
