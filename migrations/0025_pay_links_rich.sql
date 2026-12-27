-- Rich Pay Pages (Tier A micro-store): server-authoritative quantity, atomic
-- stock caps, close dates, storefront directory visibility/ordering, and
-- optional item photos. Every new column carries a safe default so existing
-- Pay Pages continue behaving identically on upgrade.
ALTER TABLE pay_links ADD COLUMN allow_quantity INTEGER NOT NULL DEFAULT 0;
ALTER TABLE pay_links ADD COLUMN max_quantity INTEGER NOT NULL DEFAULT 10;
ALTER TABLE pay_links ADD COLUMN stock_limit INTEGER;
ALTER TABLE pay_links ADD COLUMN sold_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE pay_links ADD COLUMN closes_at INTEGER;
ALTER TABLE pay_links ADD COLUMN show_in_directory INTEGER NOT NULL DEFAULT 1;
ALTER TABLE pay_links ADD COLUMN hide_when_sold_out INTEGER NOT NULL DEFAULT 0;
ALTER TABLE pay_links ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0;

CREATE INDEX IF NOT EXISTS idx_pay_links_directory
    ON pay_links(store_id, active, show_in_directory, sort_order, created_at);

CREATE TABLE IF NOT EXISTS pay_link_images (
    link_id TEXT PRIMARY KEY REFERENCES pay_links(id) ON DELETE CASCADE,
    mime    TEXT NOT NULL,
    bytes   BLOB NOT NULL,
    version TEXT NOT NULL
);
