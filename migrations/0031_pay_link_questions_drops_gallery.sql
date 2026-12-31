-- Custom checkout form questions, scheduled drops (opens_at), sold-out/drop
-- waitlist signups (encrypted at rest + keyed HMAC dedup), and multi-photo
-- galleries (slots 1..=4 alongside the cover photo in pay_link_images) for
-- Pay Pages. All additions are nullable/defaulted or new tables so existing
-- Pay Pages continue unchanged on upgrade.
ALTER TABLE pay_links ADD COLUMN custom_questions TEXT;
ALTER TABLE pay_links ADD COLUMN opens_at INTEGER;
ALTER TABLE pay_links ADD COLUMN allow_waitlist INTEGER NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS pay_link_gallery_images (
    link_id  TEXT    NOT NULL REFERENCES pay_links(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK (position >= 1 AND position <= 4),
    mime     TEXT    NOT NULL,
    bytes    BLOB    NOT NULL,
    version  TEXT    NOT NULL,
    PRIMARY KEY (link_id, position)
);

CREATE TABLE IF NOT EXISTS pay_link_waitlist (
    id           TEXT    PRIMARY KEY,
    store_id     TEXT    NOT NULL REFERENCES stores(id) ON DELETE CASCADE,
    link_id      TEXT    NOT NULL REFERENCES pay_links(id) ON DELETE CASCADE,
    contact_hash TEXT    NOT NULL,
    contact_enc  TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    UNIQUE(link_id, contact_hash)
);

CREATE INDEX IF NOT EXISTS idx_pay_link_waitlist_link
    ON pay_link_waitlist(link_id, created_at);

CREATE INDEX IF NOT EXISTS idx_pay_link_waitlist_created
    ON pay_link_waitlist(created_at);
