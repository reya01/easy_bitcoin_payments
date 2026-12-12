-- Optional owner-configured return page for public Payment Links.
-- When NULL, paid invoices automatically return visitors to `/pay/{slug}`.
ALTER TABLE pay_links ADD COLUMN return_url TEXT;
