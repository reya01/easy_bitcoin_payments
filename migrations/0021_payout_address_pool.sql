-- Advanced opt-in pool of pre-generated on-chain Bitcoin addresses for sweeps.
-- Each on-chain sweep consumes the next unused active address so payouts do
-- not reuse a single address. New uploads go through the same safety delay
-- (pending -> active at effective_at) as changing the single payout address.
CREATE TABLE IF NOT EXISTS payout_address_pool (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_id       TEXT    NOT NULL,
    position       INTEGER NOT NULL,
    address        TEXT    NOT NULL,
    state          TEXT    NOT NULL,
    effective_at   INTEGER NOT NULL,
    used_at        INTEGER,
    settlement_id  TEXT,
    created_at     INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_payout_pool_state_pos
    ON payout_address_pool (state, used_at, position);
