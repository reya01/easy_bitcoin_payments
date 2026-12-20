-- Opt-in Branta Guardrail v2 outbox (wallet-side address verification).
-- Rows are enqueued strictly after invoice creation and processed by a
-- background worker so Branta can never slow down or break checkout.
-- When Branta is turned off (the default), zero rows are inserted and zero
-- outbound HTTP calls are made.
CREATE TABLE IF NOT EXISTS branta_outbox (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    invoice_id      TEXT    NOT NULL,
    source          TEXT    NOT NULL,
    ark_address     TEXT,
    bolt11          TEXT,
    dedup_key       TEXT    NOT NULL UNIQUE,
    ttl_secs        INTEGER NOT NULL,
    expires_at      INTEGER NOT NULL,
    status          TEXT    NOT NULL DEFAULT 'pending',
    attempts        INTEGER NOT NULL DEFAULT 0,
    next_attempt_at INTEGER NOT NULL DEFAULT 0,
    last_error      TEXT,
    registered_at   INTEGER,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_branta_outbox_due
    ON branta_outbox (status, next_attempt_at);

CREATE INDEX IF NOT EXISTS idx_branta_outbox_registered_month
    ON branta_outbox (status, registered_at);
