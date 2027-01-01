# DRAFT — AI Recipe: Build & Host a WooCommerce Store with Self-Custodial Bitcoin Payments (EBP)

> [!CAUTION]
> **UNTESTED BRAINSTORM ONLY — ADVANCED USERS ONLY.**
> This recipe is a working draft and has **not** been rehearsed end-to-end yet. Commands, Docker Compose snippets, and prompts below are starting points for technically comfortable users who know how to review shell scripts, manage Docker/Linux or WordPress hosting, and debug issues. It is intentionally kept out of the beginner guide until tested.
>
> - **Experimental money warning:** Easy Bitcoin Payments (EBP) is pre-release and unaudited. Test with **Signet (play money)** first, or keep real-money (mainnet) tests under $100.
> - **Never give any AI agent your secrets:** Never paste or expose your EBP `SETUP CODE`, 12 recovery words, EBP admin password, EBP API key, EBP webhook signing secret, or production WordPress admin password to an AI model, prompt, shell history, or Git repo.

---

## Before You Start: Do You Even Need WooCommerce?

Before letting an AI spin up WordPress, PHP, and MariaDB, check whether EBP's built-in **One-page store (Pay Pages)** already covers what you need:

- **Use EBP Pay Pages instead** if you want a lean Bitcoin-only shop with multi-item cart, up to 5 photos per item, flat-rate shipping, custom checkout questions, scheduled drops, waitlists, and order CSV exports — all on a **single 1 GB VPS** with **zero PHP attack surface**.
- **Use this WooCommerce AI Recipe** if you specifically need full e-commerce features such as complex shipping calculators/zones, tax automation, SKU inventory variants, digital memberships/subscriptions, an existing WordPress blog/SEO setup, or credit cards + self-custodial Bitcoin side-by-side.

---

## Architecture & Hard Rules

```mermaid
flowchart LR
    Buyer["Customer Browser"] -->|"1. Browse & checkout (HTTPS)"| Shop["WooCommerce Store\n(Cloud Host / Separate VPS / Home + HTTPS Tunnel)"]
    Shop -->|"2. Create invoice (API key)\n& verify status"| EBP["Easy Bitcoin Payments Server\n(Separate 1 GB VPS, HTTPS)"]
    Buyer -->|"3. Pay Lightning or Ark"| EBP
    EBP -->|"4. Signed webhook POST\n/?wc-api=ebp_bitcoin"| Shop
    EBP -->|"5. Automatic sweep"| Wallet["Merchant Self-Custodial Wallet\n(Arké / Noah / Hardware)"]
```

Every path in this recipe follows **four non-negotiable EBP safety rules**:

1. **Keep WooCommerce and EBP on separate machines/hosts.** Never install WordPress or PHP on your EBP server ([WOOCOMMERCE.md](../WOOCOMMERCE.md), [KEEPING_WORDPRESS_SAFE.md](../KEEPING_WORDPRESS_SAFE.md)). If WordPress is ever compromised, it still cannot move funds out of EBP, alter your payout address, or read recovery words.
2. **Live EBP payments require a public `https://` address for your shop.** EBP's webhook sender refuses `localhost`, `.localhost`, `.internal`, and private RFC1918/loopback IPs (SSRF protection), and the EBP WooCommerce plugin warns if your shop's `home_url()` is local-only. You can *design* locally on `http://localhost:8080`, then publish to a public `https://` address (cloud host, separate VPS, or home server behind an HTTPS tunnel) before connecting EBP.
3. **Keep the WordPress plugin list tiny.** Every extra plugin is attack surface. Stick to WordPress core, WooCommerce, `ebp-bitcoin-woocommerce.zip` (from EBP's official GitHub Releases), a lightweight block theme, and only minimal essentials (2FA for `wp-admin`, SMTP for order emails, automated backups). Never install pirated ("nulled") themes or unnecessary third-party tracking scripts.
4. **Hard AI human-only checkpoints.** Let the AI scaffold Docker files, themes, CSS, product CSVs, and WP-CLI scripts — **never** let the AI handle real credentials or run `wp option update` with your EBP API key or signing secret (which would leak them into agent transcripts and shell history).

---

## Choose Your Hosting Path

All three paths start with the **exact same local AI build workflow** (fast, free iteration in Git) and differ only in where the live store runs:

| Path | Where WooCommerce runs | Best for | Pros | Trade-offs / Gotchas |
| --- | --- | --- | --- | --- |
| **Path A (Recommended): Local AI build → Managed WordPress Host** | Managed WP host with SSH + WP-CLI (e.g., Pressable, WordPress.com Business/Commerce, Cloudways, SiteGround, Hostinger Business) | Most merchants who want AI speed without Linux/PHP sysadmin | Host handles PHP patching, TLS, MySQL, and daily backups automatically | Higher monthly cost (~$15–$45/mo); verify plan includes SSH + WP-CLI and allows custom plugin ZIP uploads |
| **Path B: Local AI build → Separate Cloud VPS (Docker + Caddy)** | Separate Ubuntu 24.04 VPS (2 GB RAM recommended; **not** your EBP VPS) | Advanced self-hosters who want low cost and full reproducibility | Same `docker-compose.yml` locally and in prod; automatic HTTPS via Caddy; ~$6–$12/mo | You own OS/Docker/PHP updates, off-box backups, firewall (`ufw`), and outbound SMTP email setup |
| **Path C: Local / Home Hardware + Public HTTPS Tunnel** | Home mini-PC, old laptop, or home server running Docker Compose | Sovereign self-hosters who want zero cloud dependency for the storefront | Zero monthly VPS bill for the shop; full hardware control | Needs a public HTTPS tunnel (**Cloudflare Tunnel** or **WireGuard + Caddy** on a relay); residential ISP outages/CGNAT; outbound SMTP port 25 is usually blocked (needs an external SMTP relay for order emails); still keep EBP on a separate machine/VM |

> [!TIP]
> **Local dev tool choice:**
> - Use **Docker Compose** (below) if you plan to deploy to **Path B (VPS)** or **Path C (Home server)** — your local stack and production stack stay nearly identical.
> - Use **WordPress Studio** (free, open-source, macOS/Windows/Linux, built-in WP-CLI and Blueprints) if you prefer a zero-Docker local setup before pushing to **Path A (Managed WordPress)**.

---

## Phase 1: Prepare Your EBP Payment Server First

Before connecting WooCommerce, have your EBP server running on its own separate VPS (1 GB RAM DigitalOcean droplet or equivalent) with a padlock (`https://`) address:

- Beginner path: [START_HERE.md](../START_HERE.md)
- Advanced VPS path: [START_HERE_ADVANCED.md](../START_HERE_ADVANCED.md)
- **Recommended for testing this recipe:** Start EBP in **Signet (play money)** mode first, or test on mainnet with a single $0.25–$1.00 test item (keeping mainnet tests under $100).
- Keep your EBP **Server address** (`https://pay.example.com` or `https://<ip>.sslip.io`) handy — that URL is safe to share with your AI agent. Keep your **API key**, **admin password**, **2FA**, and **12 recovery words** strictly in your password manager (never in AI chat or `.env` files read by the AI).

---

## Phase 2: Copy-Paste Master Prompt for Your AI Coding Agent

Open an empty Git folder (for example `my-woo-store/`) in your AI coding agent (**Claude Code, Codex, Cursor, Windsurf, Antigravity**, etc.), replace the `[brackets]`, and paste:

```text
You are helping me build a lean, security-hardened WooCommerce store that accepts self-custodial Bitcoin payments through my separate Easy Bitcoin Payments (EBP) server.

Status & Context:
- This is an experimental setup based on EBP's official WooCommerce guide:
  https://github.com/reya01/easy_bitcoin_payments/blob/main/docs/WOOCOMMERCE.md
  and WordPress hardening checklist:
  https://github.com/reya01/easy_bitcoin_payments/blob/main/docs/KEEPING_WORDPRESS_SAFE.md
- Store name & brand: [My Shop Name — 1–2 sentences on what I sell]
- Store currency (MUST be one of USD, EUR, GBP, CHF, CAD, AUD, JPY): [USD]
- Hosting target: [Path A: Managed WordPress host (name) / Path B: Separate Ubuntu 24.04 VPS with Docker+Caddy / Path C: Local home hardware + Cloudflare Tunnel or WireGuard+Caddy]
- Public shop domain (for live deploy): [shop.example.com]
- My separate EBP server URL (public, non-secret): [https://pay.example.com]
- Initial products: [describe 3–5 starter products, prices, and whether physical or digital]

HARD SAFETY RULES (never violate):
1. NEVER install WordPress, PHP, or MariaDB on my EBP payment server. WooCommerce runs strictly on its own separate host/machine.
2. NEVER ask me for, read, log, commit, or pass via CLI flags any of these secrets: EBP API key, EBP webhook signing secret, EBP admin password, EBP SETUP CODE, EBP 12 recovery words, or production WordPress admin password.
3. NEVER run `wp option update` with real EBP credentials (it leaks secrets into shell history and transcripts). Instead, install and activate the official `ebp-bitcoin-woocommerce.zip` plugin, then STOP and hand control to me to paste the 3 values into wp-admin in my browser.
4. Keep the plugin footprint minimal: WooCommerce + Easy Bitcoin Payments + a lightweight WordPress block theme (e.g. Twenty Twenty-Five or Storefront) + optional Two-Factor auth and SMTP only if requested. No page builders, no pirated/nulled themes, no unnecessary third-party tracking scripts.
5. Add `.env`, `wp-content/uploads/`, and any database dumps to `.gitignore` immediately so secrets and customer PII can never be committed.
6. Work ONE phase at a time and wait for my confirmation between phases:
   - Phase A: Ask up to 5 brief clarifying questions (branding, shipping zones, tax needs, digital vs physical, whether I want fiat + Bitcoin or Bitcoin-only).
   - Phase B: Scaffold a local Docker Compose stack (`wordpress` + `mariadb` + `wp-cli` profile) and an idempotent `scripts/bootstrap-store.sh` using WP-CLI that installs WordPress, WooCommerce, our lightweight theme, starter pages (Home, Shop, About, Contact, Privacy/Refund policy), and starter products from `products.csv`, plus downloads and activates `ebp-bitcoin-woocommerce.zip` from the latest EBP GitHub release.
   - Phase C: Let me preview `http://localhost:8080` in my browser and iterate on layout, copy, shipping, and products until I approve.
   - Phase D: Help me deploy the approved store to my chosen hosting target ([Path A / Path B / Path C]) with HTTPS, auto-updates, wp-admin 2FA, backups, and a cache/WAF bypass rule for `POST /?wc-api=ebp_bitcoin`.
   - Phase E: Pause at the Human-Only Checkpoint so I connect EBP in my browser and run a live test order (Signet or <$100 mainnet).
```

---

## Phase 3: Draft Starter Stack (For Path B / Path C / Local Docker Dev)

> [!NOTE]
> **Untested draft snippet.** Have your AI agent adapt image tags, PHP version (current patched PHP 8.2/8.3+ — see [KEEPING_WORDPRESS_SAFE.md](../KEEPING_WORDPRESS_SAFE.md) regarding the Oct 2026 PHP2Shell fixes), and memory limits for your machine before running.

### 1. Local `docker-compose.yml` (WordPress + MariaDB + WP-CLI)

```yaml
services:
  db:
    image: mariadb:11
    restart: unless-stopped
    environment:
      MARIADB_DATABASE: wordpress
      MARIADB_USER: wordpress
      MARIADB_PASSWORD: ${DB_PASSWORD:?set in .env}
      MARIADB_ROOT_PASSWORD: ${DB_ROOT_PASSWORD:?set in .env}
    volumes:
      - db_data:/var/lib/mysql
    healthcheck:
      test: ["CMD", "healthcheck.sh", "--connect", "--innodb_initialized"]
      interval: 5s
      timeout: 5s
      retries: 20

  wordpress:
    image: wordpress:php8.3-apache
    restart: unless-stopped
    depends_on:
      db:
        condition: service_healthy
    ports:
      # Local dev only. In Path B/C production, bind to 127.0.0.1:8080
      # behind Caddy or cloudflared instead of exposing raw HTTP.
      - "127.0.0.1:8080:80"
    environment:
      WORDPRESS_DB_HOST: db:3306
      WORDPRESS_DB_NAME: wordpress
      WORDPRESS_DB_USER: wordpress
      WORDPRESS_DB_PASSWORD: ${DB_PASSWORD:?set in .env}
      WORDPRESS_CONFIG_EXTRA: |
        /* Trust X-Forwarded-Proto when running behind Caddy or Cloudflare Tunnel */
        if (isset($$_SERVER['HTTP_X_FORWARDED_PROTO']) && $$_SERVER['HTTP_X_FORWARDED_PROTO'] === 'https') {
          $$_SERVER['HTTPS'] = 'on';
        }
        define('DISALLOW_FILE_EDIT', true);
    volumes:
      - wp_data:/var/www/html
      - ./theme:/var/www/html/wp-content/themes/my-shop-child

  # Run on demand: docker compose --profile cli run --rm wpcli <command>
  wpcli:
    image: wordpress:cli-php8.3
    profiles: ["cli"]
    user: "33:33"
    depends_on:
      db:
        condition: service_healthy
    environment:
      WORDPRESS_DB_HOST: db:3306
      WORDPRESS_DB_NAME: wordpress
      WORDPRESS_DB_USER: wordpress
      WORDPRESS_DB_PASSWORD: ${DB_PASSWORD:?set in .env}
    volumes:
      - wp_data:/var/www/html
      - ./theme:/var/www/html/wp-content/themes/my-shop-child
      - ./scripts:/scripts:ro

volumes:
  db_data:
  wp_data:
```

### 2. Draft WP-CLI Bootstrap Checklist (`scripts/bootstrap-store.sh`)

Commands your AI agent can wrap in an idempotent script (all local dev defaults; **never** pass production passwords or EBP keys here):

```bash
#!/usr/bin/env bash
set -euo pipefail

# Example wrapper: WP="docker compose --profile cli run --rm wpcli wp"
# 1. Core install (local dev URL; replaced with https://shop.example.com on live deploy)
wp core is-installed || wp core install \
  --url="${SHOP_URL:-http://localhost:8080}" \
  --title="${SHOP_TITLE:-My Bitcoin Shop}" \
  --admin_user="${WP_LOCAL_ADMIN:-devadmin}" \
  --admin_password="${WP_LOCAL_PASS:?generate locally}" \
  --admin_email="${WP_ADMIN_EMAIL:-admin@example.invalid}" \
  --skip-email

# 2. Clean permalinks & auto-updates
wp rewrite structure '/%postname%/' --hard
wp option update blog_public 0  # Flip to 1 only when live!

# 3. Install WooCommerce + lightweight block theme + Two-Factor plugin
wp theme install twentytwentyfive --activate
wp plugin install woocommerce two-factor --activate
wp plugin auto-updates enable --all

# 4. Configure WooCommerce currency (MUST be USD, EUR, GBP, CHF, CAD, AUD, or JPY)
wp option update woocommerce_currency "${SHOP_CURRENCY:-USD}"
wp option update woocommerce_calc_taxes "no"
wp wc tool run install_pages --user=1 || true

# 5. Install Easy Bitcoin Payments plugin from the official GitHub Release asset
#    (Pin a specific release tag like v0.4.1-rc1 and verify SHA-256!)
#    wp plugin install "https://github.com/reya01/easy_bitcoin_payments/releases/download/vVERSION/ebp-bitcoin-woocommerce.zip" --activate
#    wp plugin auto-updates disable ebp-bitcoin  # Manual verified updates matched to EBP server version

# 6. Import starter products from products.csv (or create via `wp wc product create`)
#    Note: STOP HERE. Never write EBP API key or signing secret via CLI.
```

---

## Phase 4: Publishing Live (Cloud vs. Local/Home Hosting)

### Path A: Managed WordPress Host (Easiest Production Ops)

1. Provision a managed WordPress site on your domain (`https://shop.example.com`) with current patched PHP (8.2/8.3+).
2. Confirm SSH + WP-CLI access (or push your child theme + `products.csv` export).
3. Install **WooCommerce** and upload **`ebp-bitcoin-woocommerce.zip`** from the [EBP Releases page](https://github.com/reya01/easy_bitcoin_payments/releases).
4. **Caching / WAF bypass (critical!):** Exclude `POST` requests to `/?wc-api=ebp_bitcoin` from page caching, Cloudflare Bot Fight Mode / Managed Challenges, Wordfence, WP Rocket, or LiteSpeed Cache (there is a ready-made AI prompt for this inside [WOOCOMMERCE.md](../WOOCOMMERCE.md)).

### Path B: Separate Cloud VPS (Docker Compose + Caddy Auto-HTTPS)

1. Spin up a **separate** Ubuntu 24.04 VPS (2 GB RAM recommended — WordPress + MariaDB needs more memory than EBP's 1 GB VPS). Never put this on your EBP VPS.
2. Harden the VPS (SSH keys only, `ufw` allowing 22/80/443, `unattended-upgrades`, `fail2ban`, time sync enabled — EBP webhooks reject clocks skewed by more than 5 minutes).
3. Point your shop domain's `A` record (`shop.example.com`) to the **shop** VPS IP (not the EBP VPS IP).
4. Add a `caddy` service to `docker-compose.yml` reverse-proxying `shop.example.com` → `wordpress:80` with automatic Let's Encrypt TLS, set `WP_HOME` and `WP_SITEURL` to `https://shop.example.com`, and configure an external SMTP relay (Postmark, Resend, Fastmail, Brevo, etc.) so WooCommerce order emails deliver reliably.
5. Set up automated off-box daily backups of MariaDB (`mariadb-dump`) + `wp-content/uploads`.

### Path C: Self-Hosted Locally / At Home (Home Server + Public HTTPS Tunnel)

1. Run the Docker Compose stack on a dedicated home mini-PC / VM / Raspberry Pi (keep EBP on a **separate** VPS or separate isolated VM — never sharing the same OS user/filesystem with WordPress).
2. Expose **only** port 80 of the local WordPress container over a public `https://shop.example.com` address using one of:
   - **Option C1 — Cloudflare Tunnel (`cloudflared` container):**
     - Outbound-only encrypted tunnel — no router port forwarding needed, works behind CGNAT.
     - Point `shop.example.com` in Cloudflare Zero Trust → Tunnels to `http://wordpress:80`.
     - **Required rule:** In Cloudflare Security / Cache Rules, skip WAF challenges and bypass cache for `URI Query String contains wc-api=ebp_bitcoin` (`POST` requests from your EBP server).
   - **Option C2 — WireGuard + Caddy on a tiny cloud relay VPS (no Cloudflare MITM):**
     - Keeps end-to-end TLS termination under your own control without a third-party WAF in the middle.
3. Update WordPress `siteurl` and `home` to `https://shop.example.com` (and keep `WORDPRESS_CONFIG_EXTRA`'s `HTTP_X_FORWARDED_PROTO` snippet so WordPress avoids redirect loops and `class-ebp-gateway.php` sees a valid public `https://` address).
4. Configure an external SMTP relay (residential ISPs almost universally block outbound port 25).
5. Plan for power/internet blips (UPS + automatic Docker `restart: unless-stopped`). Note: even if your home shop briefly goes offline while a customer pays on your separate cloud EBP server, EBP retries webhooks and the WooCommerce plugin's **hourly shop-side reconciliation check** catches any paid order from the last 7 days as soon as your shop comes back online.

---

## Phase 5: Human-Only Checkpoint — Connect EBP & Test End-to-End

**Pause the AI agent here.** Do these steps yourself directly in your browser (full reference: [WOOCOMMERCE.md](../WOOCOMMERCE.md)):

1. Open **two browser tabs side by side**:
   - Tab 1: Your **EBP Admin** (`https://pay.example.com/admin`) → **Connect** tab → **Connect your WooCommerce shop**.
   - Tab 2: Your **WordPress Admin** (`https://shop.example.com/wp-admin`) → **WooCommerce → Settings → Payments → Bitcoin (Easy Bitcoin Payments) → Manage**.
2. Copy **Server address** from EBP Card 1 into WooCommerce.
3. Paste your saved **API key** from your password manager into WooCommerce.
4. Copy **Your shop's notification address** (`https://shop.example.com/?wc-api=ebp_bitcoin`) from WooCommerce → paste into EBP Card 3 (**Your shop's webhook address**) → approve with password + 2FA (or passkey) → **Save address**.
5. Immediately copy the one-time **Signing secret** shown by EBP → save in your password manager → paste into WooCommerce **Signing secret**.
6. Tick **Enable** in WooCommerce and click **Save changes**. Confirm the green **"connected to your payment server"** message appears.
7. *(Optional hardening)* On EBP's **Connect** tab → **Extra protection**, restrict the API key to your shop server's outbound IP (skip if your shop's outbound IP is dynamic, e.g. some shared hosts or residential ISPs).
8. **Run the verification loop:**
   - In EBP **Connect**, click **Send a test notification** (nothing is charged).
   - Place a small test order on your WooCommerce shop (Signet play money, or a $0.25–$1.00 item on mainnet) and pay it.
   - Verify the order automatically moves from **On hold → Processing** within seconds.
   - Check **WooCommerce → Status → Logs → `ebp-bitcoin-…`** (safe to inspect; holds no secrets) to confirm `"handled: order … is now processing"`.
   - Verify sats arrive in your EBP balance and sweep to your self-custodial wallet.

---

## Validation Checklist (Before Promoting This Draft Out of "Untested Brainstorm")

Before linking this recipe from EBP's main docs as a rehearsed guide, we should test and verify:

- [ ] Rehearse the local `docker-compose.yml` + `wpcli` bootstrap script from an empty directory on Linux/macOS (confirm MariaDB healthcheck command, `wp-cli` file permissions `33:33`, and `wp wc tool run install_pages` on latest WooCommerce).
- [ ] Verify downloading and installing `ebp-bitcoin-woocommerce.zip` via `wp plugin install <release-url>` + SHA-256 verification.
- [ ] Rehearse **Path B** (separate Ubuntu 24.04 VPS + Docker Compose + Caddy) end-to-end with a real Signet EBP server and confirm instant `On hold → Processing`.
- [ ] Rehearse **Path C** (local Docker WooCommerce + Cloudflare Tunnel + exact Cloudflare WAF/Cache bypass rule) and confirm EBP accepts the tunnel webhook URL and marks a Signet order paid.
- [ ] Verify WordPress 2FA + `DISALLOW_FILE_EDIT` + minimal CSP headers do not break WooCommerce Block Checkout redirect to EBP or return-to-shop flow.
- [ ] Add a clean, tested "Update & Backup" section covering WordPress/WooCommerce updates vs. matching `ebp-bitcoin-woocommerce.zip` versions to EBP releases.
