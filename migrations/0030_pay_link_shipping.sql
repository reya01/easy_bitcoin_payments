-- Optional flat-rate shipping per Pay Page (in the page's own currency, charged
-- once per order; in a multi-item cart, charged once at the highest configured
-- flat shipping among the cart's items). Nullable so existing Pay Pages stay at
-- zero shipping with zero behavior change on upgrade.
ALTER TABLE pay_links ADD COLUMN shipping_amount TEXT;
