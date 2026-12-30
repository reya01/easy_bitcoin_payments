-- Pre-release upgrade preservation & slug safety (v28 -> v29).
-- Additive / data-preserving only:
-- 1. Installs that already had Branta enabled before the 10,000-sat minimum
--    existed keep verifying all payment amounts (`branta_min_sats_enabled = '0'`).
--    Fresh installs and installs that had not enabled Branta leave the key unset
--    and default to ON at 10,000 sats. Installs that already explicitly saved
--    `branta_min_sats_enabled` keep their saved choice (`INSERT OR IGNORE`).
-- 2. Rename any pre-existing Pay Page with slug 'cart' (allowed in <= v0.4.0-rc1
--    before 'cart' was reserved for /pay/cart) so it stays reachable instead of
--    being shadowed by the storefront cart route.

INSERT OR IGNORE INTO settings (key, value, updated_at)
SELECT 'branta_min_sats_enabled', '0', CAST(strftime('%s','now') AS INTEGER)
FROM settings
WHERE key = 'branta_enabled' AND value = '1';

UPDATE pay_links
SET slug = CASE
    WHEN NOT EXISTS (SELECT 1 FROM pay_links p2 WHERE p2.slug = 'cart-item')
        THEN 'cart-item'
    ELSE 'cart-' || lower(hex(randomblob(4)))
END
WHERE slug = 'cart';
