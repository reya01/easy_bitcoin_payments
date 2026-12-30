-- Optional flat-rate shipping & shipping requirements note per Pay Page
-- (`shipping_amount` is in the page's own currency, charged once per order;
-- in a multi-item cart, charged once at the highest configured flat shipping
-- among the cart's items; `shipping_note` is optional short buyer-facing text
-- shown before paying, e.g. regions shipped to). Both columns are nullable so
-- existing Pay Pages stay at zero shipping with zero behavior change on upgrade.
ALTER TABLE pay_links ADD COLUMN shipping_amount TEXT;
ALTER TABLE pay_links ADD COLUMN shipping_note TEXT;
