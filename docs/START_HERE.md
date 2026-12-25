# Start here

Easy Bitcoin Payments (EBP) lets you accept Bitcoin into a wallet **you** control, with no company in the middle — either on a **WooCommerce shop** or directly through **Pay Pages and Invoices** (no shop needed). This page takes you from nothing to a first paid test payment. It uses a small DigitalOcean server, and you do not need a terminal.

> **These steps are a guide, not an exact script.** Websites and hosting services change their screens often, so what you see may differ a little from the words here.
> If something does not match what you see, or you get stuck, copy this page into an AI assistant (or give it this link: <https://github.com/reya01/easy_bitcoin_payments/blob/main/docs/START_HERE.md>), tell it which service you use, and ask it to help you work out the equivalent steps.
> **Never give an AI, or anyone, your passwords, SETUP CODE, API key, signing secret or recovery words.** Describe what you see instead, or hide those values first.

<details>
<summary>Optional: copy-paste prompt to have an AI assistant walk you through setup step by step</summary>

Replace the `[brackets]` and paste into ChatGPT, Claude, or Gemini:

```text
Please read this Easy Bitcoin Payments guide and walk me through setup ONE step at a time:
https://github.com/reya01/easy_bitcoin_payments/blob/main/docs/START_HERE.md

My setup:
- Hosting: DigitalOcean (or [other host])
- Payout wallet on my phone: [Noah (Android) / Arké (iPhone) / Sparrow or other on-chain wallet]
- How I plan to take payments: [WooCommerce shop / Pay Pages & Invoices only / both]
- Mode: [real money (mainnet, small amounts) / play money (signet) first]

Rules for helping me:
1. Give me only ONE small step at a time and wait for me to confirm before moving on.
2. Explain any unfamiliar words in plain English.
3. Never ask me to paste passwords, my SETUP CODE, my 12 recovery words, my API key, or my webhook signing secret.
```

</details>

<details>
<summary>For AI agents running on a user's desktop (automation rules &amp; human-only checkpoints)</summary>

If the user asked you to execute this guide on their desktop browser, follow these rules strictly:

- **Use canonical setup text verbatim:** Always copy [`deploy/cloud-init.yaml`](../deploy/cloud-init.yaml) (or the matching block in Step 1) verbatim. Never trim, edit, or invent packages or `runcmd` lines.
- **What you may automate:** Navigating pages, picking DigitalOcean region/image/size, checking the `**Done when:**` condition after each step, polling install progress, reading non-secret status labels, uploading `ebp-bitcoin-woocommerce.zip` to WordPress, and opening public checkout/Pay Page URLs.
- **8 hard human-only checkpoints — ALWAYS pause, hand control to the user, and do not type, read, store, or screenshot secrets:**
  1. **DigitalOcean account & billing (Step 2):** Let the user sign in, confirm billing, create/save the Droplet `root` password in their password manager, and click **Create Droplet**.
  2. **Console login & `SETUP CODE` (Step 3–4):** Let the user sign into the Console as `root`, read the `SETUP CODE`, and type it into `/setup`. Do not copy or log the `SETUP CODE`.
  3. **Choosing real money / mainnet (Step 4):** Ask the user to confirm before selecting **Mainnet: real bitcoin (experimental)** and let them tick the permanent-choice confirmation checkbox (`#mainnet-ok`) themselves.
  4. **Recovery words ceremony (Step 4):** Pause all screen capture, screenshots, and DOM/accessibility text reading **before** the user ticks the privacy box and clicks **Show my recovery words**, and keep paused through the 3-word quiz until **Name your store** appears.
  5. **Admin password & payout address (Step 4):** Let the user enter/save their 16+ character Admin password and paste the payout address copied directly from their own wallet app.
  6. **One-time API key & webhook signing secret (Steps 4 & 6):** Let the user copy the API key (Step 4) and the WooCommerce webhook signing secret (Step 6) into their password manager and shop settings.
  7. **Two-step sign-in (2FA) & passkeys (Step 4):** Let the user scan the authenticator QR, type the 6-digit code, save the 10 backup codes, and register any passkey.
  8. **Sending bitcoin (Steps 5 & 6):** Let the user confirm every real or play-money payment in their wallet app.
- **Troubleshooting safely:** Never paste raw secrets into logs or prompts. If setup stalls after 15 minutes, remove any `SETUP CODE:` line before reading `/var/log/ebp-vps-setup.log`. Once `/admin` is running, use **Settings → Backups → Get help: a report for whoever helps you → Make the report** (secret-free).

</details>

**Experimental, and defaults to real bitcoin (mainnet) in small amounts.** EBP is still pre-release and has not had an independent security audit, so keep amounts small (a few dollars / a few thousand sats — EBP automatically moves earnings to your own wallet). Step 4's **Create your wallet** screen starts on **Mainnet: real bitcoin (experimental)** with a clear warning and required confirmation checkbox, so it works out of the box with **Noah** (Android) and **Arké** (iPhone) (see [Real money (experimental)](#real-money-experimental)). If you would rather practice with worthless test coins first, switch the **Network** dropdown to **Signet: play money (for testing)** before creating the wallet (note that Noah and Arké are mainnet-only, so Signet practice uses a `tb1…` signet wallet or Bark signet CLI).

> **Browsers.** We only test with Google Chrome and Brave, with and without the Mullvad and Obscura VPNs. We do not plan to support other browsers, so please do not open issues about them.

**You need**

*Everyone:*
- A DigitalOcean account with a payment method (the server costs about $12 a month).
- A wallet **you** control where your earnings will go:
  - **For real bitcoin (mainnet, small amounts):** the free **Noah** app on Android or **Arké** app on iPhone (recommended — EBP sweeps tiny amounts automatically), or an on-chain Bitcoin wallet you already use (like Sparrow, Nunchuk, or Liana).
  - **For play money (signet) practice first:** a signet on-chain wallet (`tb1…` address) or Bark signet wallet (`tark1…`), plus free play coins from <https://signet.2nd.dev/> (needs a GitHub login; coins take 5 to 10 minutes to arrive).
- Pen and paper (for 12 recovery words) and a password manager, open and ready.
- About an hour, mostly waiting.

*Only if connecting a WooCommerce shop:*
- A WooCommerce shop with a **public** web address, where you are an admin. Make sure your host runs a current PHP version (WordPress: **Tools → Site Health → Info → Server**); see [Keep your shop patched](WOOCOMMERCE.md#keep-your-shop-patched).
- The plugin file `ebp-bitcoin-woocommerce.zip`, downloaded from the [Releases page](https://github.com/reya01/easy_bitcoin_payments/releases) (open the top release, look under **Assets**) and saved where your browser can reach it.

> **When you'll need the Console.** Setup itself needs no terminal, and on a fresh DigitalOcean install software updates and moving to your own domain also run right from your browser. A few rare tasks later use your payment server's **Console** (at your hosting company: in DigitalOcean, your Droplet, then **Console**; it is not your WooCommerce site). Each has a copy-paste guide:
>
> - You forgot your admin password: [reset it](IF_SOMETHING_LOOKS_WRONG.md#2-you-think-someone-saw-your-recovery-words-or-your-admin-password)
> - You lost your phone (two-step sign-in) and have no backup codes: [same guide](IF_SOMETHING_LOOKS_WRONG.md#2-you-think-someone-saw-your-recovery-words-or-your-admin-password)
> - You want a first real-money test limited to 5,000 sats: [Real money (experimental)](#real-money-experimental)

## 1. Copy the setup text

DigitalOcean will ask for a block of setup text. Copy it first.

Open <https://github.com/reya01/easy_bitcoin_payments/blob/main/deploy/cloud-init.yaml>
and tap the **copy icon** at the top right of the file. (Same file, without its
comments, shown here in case you prefer to copy it from this page.)

```yaml
#cloud-config
package_update: true
package_upgrade: true
packages:
  - git
  - curl
  - ca-certificates
  - docker.io
  - docker-compose-v2
  - ufw
  - fail2ban
  - unattended-upgrades
runcmd:
  - [ sh, -c, "ufw default deny incoming && ufw default allow outgoing && ufw allow OpenSSH && ufw allow 80/tcp && ufw allow 443/tcp && ufw --force enable" ]
  - [ sh, -c, "systemctl enable --now fail2ban unattended-upgrades" ]
  - [ sh, -c, "git clone --depth 1 --branch main https://github.com/reya01/easy_bitcoin_payments.git /opt/ebp" ]
  - [ sh, -c, "/opt/ebp/scripts/vps-setup.sh > /var/log/ebp-vps-setup.log 2>&1" ]
```

Paste it exactly, starting with the `#cloud-config` line.

**Done when:** The full `#cloud-config` text is copied to your clipboard.

## 2. Create the server

1. Sign in at digitalocean.com, then **Create → Droplets**.
2. **Region:** we recommend **San Francisco 3 (SFO3)**, which offers the Basic
   plan used in step 4. Another region works too, but not every region offers
   every size; if you cannot find the **Basic** plan in step 4, go back and pick
   another region.
3. **Image:** Ubuntu **24.04 (LTS) x64**.
4. **Size:** **Basic → Regular → 2 GB / 1 CPU** (about $12/month) or bigger.
5. **Authentication:** choose **Password** and save it in your password manager.
6. Scroll to **Advanced Options** (open it), tick **Add Initialization scripts
   (free)**, and **paste** the setup text into the box that appears.
7. Click **Create Droplet**.

DigitalOcean's screens change from time to time. If a label differs, look for
"user data", "startup script" or "cloud-init".

**Done when:** Your new Droplet appears in DigitalOcean and finishes its initial creation bar.

## 3. Wait, then check it is ready

Installing usually takes **2 to 5 minutes** (downloading the latest cosign-verified
server image and getting your HTTPS padlock; on non-x86 servers or when building
from source it takes 15 to 30 minutes). Until it finishes there is nothing to see:
the green "Active" dot only means the empty server is on.

1. Open your Droplet and click **Console** (top right). Click inside it and press
   **Enter**. If it asks you to log in, use `root` and your Droplet password.
2. **A box titled "Easy Bitcoin Payments" showing a web address and a SETUP CODE**
   means the install finished.
3. Just a plain `login:` prompt means it is still installing. Wait 2 minutes and
   look again.
4. A box saying "No setup code yet" or "still starting": wait 2 minutes, log in as
   `root`, type `ebp-info` and press Enter.
5. It is truly ready when the web address opens in your browser with a padlock
   and asks for the code. If it does not open, wait 2 minutes and try again.

If nothing has appeared after 15 minutes, log in and run `cloud-init status` and
`tail -n 40 /var/log/ebp-vps-setup.log`. If you share those lines, delete the one
containing the SETUP CODE. If the address never opens, check that a DigitalOcean
**Firewall** (if you made one) allows ports 80 and 443.

<details>
<summary>Stuck after 15 minutes? Copy-paste prompt to have an AI read your install log safely</summary>

**Delete any line showing `SETUP CODE:` first**, then paste into ChatGPT, Claude, or Gemini:

```text
I am installing Easy Bitcoin Payments on DigitalOcean following docs/START_HERE.md and it has been over 15 minutes.
I removed any SETUP CODE line before pasting.

cloud-init status output:
[paste cloud-init status here]

Last 40 lines of /var/log/ebp-vps-setup.log:
[paste log lines here]

Tell me in plain English:
1. Is it still installing/downloading, waiting on ports 80/443, or did a step fail?
2. What is the simplest, safest next step?
```

</details>

**Done when:** The `https://…/setup` address opens in your browser with a padlock and shows **Enter your setup code**.

## 4. Finish setup in your browser

Open the web address from the box (it ends in `/setup`) and follow the page. (The progress bar skips step 3 automatically on DigitalOcean because the wallet runs right next to EBP.)

1. **Enter your setup code.** Type the code from the Console box and click **Continue**.
2. **Create your wallet.**
   - **Network:** Starts on **Mainnet: real bitcoin (experimental)** with a clear warning — read it and tick the permanent-choice confirmation box to continue with real bitcoin in small amounts, or switch to **Signet: play money (for testing)** to practice with worthless test coins first. This choice is permanent for this server.
   - Leave **Ark server** as the page fills it in, then click **Create the wallet** (this can take up to a minute).
3. **Write down your recovery words.** Tick the privacy checkbox and click **Show my recovery words**. 12 words appear for 60 seconds at a time (you can show them again if needed). Write them on paper, **twice**, and keep the two copies in different safe places. Never photograph them or type them anywhere else — anyone with these words can take the till wallet's money. Tick the second checkbox, click **Check my backup**, type the three numbered words it asks for, and click **Check and continue**.
4. **Name your store.**
   - **Store name** and **Choose an admin password** (at least 16 characters — four random words works well; save it in your password manager). It signs you in to the admin page and locks your backups.
   - **Where should your money go?** Choose **Ark wallet (recommended)** so your money moves to your own wallet at very small amounts. In Noah or Arké, open Receive, copy your Ark address and paste it. (Already use an on-chain wallet such as Sparrow? Choose **On-chain Bitcoin wallet** instead.) Real-money addresses start with `ark1` (Ark) or `bc1` (on-chain; older wallets also `1` or `3`); play-money addresses start with `tark1` (Ark) or `tb1` (on-chain). You can change this later in Settings (a change waits 24 hours for safety).
   - Click **Create the store** (takes up to a minute).
5. **API key.** Shown once. Click **Copy API key** and save it in your password manager (you will paste it into WooCommerce in Step 6 if you connect a shop). Click **Continue** — that clears the key from the page and opens **Setup complete**.
6. **Finish.** Click **Open your admin page** (`/admin`) and sign in with your password. If the page stops answering for about a minute right after setup, the server is restarting to connect the wallet — wait a minute, then refresh. Your dashboard navigation tabs sit along the **bottom** of the screen (**Home**, **Payments**, **Alerts**, **Connect**, **Get Paid**, **Help**, **Settings**).

### Turn on two-step sign-in (recommended)

The first time you sign in, **Home** shows **Add a second lock to your account**: besides your password, you type a 6-digit code from an app on your phone (Google Authenticator, Microsoft Authenticator, Authy or 1Password all work). That way someone who learns your password still cannot sign in or change where your money goes. Tap **Turn on (recommended)**, confirm your **Admin password** (**Continue**), scan the QR with your authenticator app, type the 6-digit code, click **Turn on two-step sign-in**, and save the 10 backup codes (**I saved them** — each code works once if you lose your phone). You can skip it and use a password only (less secure) and turn it on later in **Settings → Safety → Two-step sign-in (2FA)**.

*Optional convenience later:* once two-step sign-in is on, you can add a passkey in **Settings → Safety → Two-step sign-in (2FA)** and turn on **Passkey-only** mode to sign in and approve sensitive changes with Face ID, Touch ID, or your device PIN.

**Done when:** `/admin` opens, **Home** loads your balance and health checks, and two-step sign-in is turned on (with your 10 backup codes saved) or deliberately skipped.

## 5. Make a test payment

This step is optional but recommended. Setup's last page and **Home** both offer a 1,000-sat Lightning test (**Try a test payment**), and you can skip it. On a real-money server it is a real payment: it lands on your server like any other sale and is paid out to your own wallet later. Keep a few spare sats in your wallet for the Lightning fee, and if it has not turned **Paid** in about 2 minutes, wait and check again rather than paying twice.

1. Admin page → **Payments** → **Try a payment** → **Create a test payment request** → **Open the checkout page**. It shows a QR code, normally for a Lightning payment, with the amount in sats and its dollar value.
2. In your wallet choose Send, scan the QR and confirm. The page flips to **Paid** within seconds.
3. To pay with Ark instead, choose **Ark (also fast)** **above** the QR code on the checkout page (a check mark shows which one is chosen, and you can switch back to **Lightning (fast)** any time). Your wallet must support Ark. On Lightning, click **Copy invoice**; on Ark, click **Copy address** and **Copy amount**. EBP takes no regular (on-chain) Bitcoin payments.

**Done when:** The checkout page flips to **Paid** and the payment appears under **Payments → Recent payments**.

## 6. Connect your shop

Choose the path that fits how you plan to take payments (you can use both).

### Option A: Connect a WooCommerce shop

Follow [WOOCOMMERCE.md](WOOCOMMERCE.md) (about 10 minutes). It uses two places and says which one each step is in: **your payment server** (the admin page you just set up) and **your WooCommerce site** (your shop's WordPress admin). Your payment server's **Connect** tab walks you through the steps in order. Saving your shop's webhook address or rotating your API key asks for your **Admin password** and **2FA code** (or a **Passkey-only** approval). Finish by clicking **Send a test notification** (wait for `"Your shop received the test. You're connected."`) and placing a small test order.

### Option B: No shop? Use Pay Pages or Invoices

You do not need WooCommerce to accept Bitcoin. Open the **Get Paid** tab (bottom bar) to turn on:

- **Pay Pages:** permanent shareable links (for tips, donations, services, or fixed prices) plus an optional copy-paste **Website button** you can drop into Carrd, Squarespace, Wix, WordPress, or any HTML page.
- **Invoices:** one-off payment requests you can share as a link, printable invoice, or QR code.

Note: if you never connect a WooCommerce shop, **Home** will show one expected yellow item (`"Your shop is not connected yet"`) — you can safely ignore it.

**Done when:** *(WooCommerce)* **Send a test notification** says `"Your shop received the test. You're connected."` and a small test order moves to **Processing** automatically; *(or Pay Pages / Invoices)* your first Pay Page or Invoice opens cleanly and shows **Paid** when tested.

## 7. Keep a backup

Open **Settings → Backups → Download a backup**, type your **Admin password** (and your **2FA code** if two-step sign-in is on), and click **Download encrypted backup**. Copy the `.ebpbackup` file somewhere that is not the server. It is locked with your admin password, so download a fresh one after changing the password.

Then check it: open **Settings → Backups → Check a backup**, pick the file, type the password, and click **Check this backup**. It should say `"This backup is good. It opens and holds…"` (nothing is changed and the file is not kept). Details and how to restore: [RECIPE_BACKUP.md](RECIPE_BACKUP.md).

**Done when:** You have stored the `.ebpbackup` file off the server and **Check this backup** reports `"This backup is good. It opens and holds…"`.

## You are done when

*Everyone:*
- [ ] `/admin` opens after you sign in, and **Home** says everything is OK (or only shows `"Your shop is not connected yet"` if using Pay Pages / Invoices without WooCommerce).
- [ ] Two-step sign-in is on (**Settings → Safety**), with your 10 backup codes saved, or you chose password only.
- [ ] A test payment shows **Paid** and appears under **Payments**.
- [ ] You downloaded a backup, checked that it opens, and stored it away from the server.
- [ ] Your 12 recovery words are on paper in two separate safe places.

*If you connected a WooCommerce shop:*
- [ ] On your payment server's **Connect** tab, **Send a test notification** says `"Your shop received the test. You're connected."`
- [ ] A small test order on your WooCommerce site moved to **Processing** by itself.

## Real money (experimental)

EBP is still experimental and unaudited, so treat a real-money server like a small cash register — keep amounts small (a few dollars / a few thousand sats). Starting straight on real bitcoin with small amounts is okay, and it lets you use **Noah** (Android) or **Arké** (iPhone) right away.

A server is either play money or real money, for good: its wallet is made for one network when you click **Create the wallet**. On a fresh install, **Mainnet: real bitcoin (experimental)** is selected by default:

1. Use a **new** server (an existing play-money server cannot be switched).
2. **On the setup page, at Create your wallet:** leave **Network** on **Mainnet: real bitcoin (experimental)**, read the warning, tick the confirmation box, and leave **Ark server** as the page fills it in (`https://ark.second.tech`). Your Ark payout wallet (such as Noah or Arké) must also use `ark.second.tech`.
3. Optional, for extra peace of mind on your first test: cap any single payment at 5,000 sats. **In the server's Console** (log in as `root`): `cd /opt/ebp`, then `echo "EBP_MAX_INVOICE_SATS=5000" >> .env`, then `./scripts/start.sh`.
4. Test with a small amount (for example, under a dollar). EBP automatically sweeps your till into your own wallet as soon as it passes your threshold (1,500 sats by default for Ark), so the server holds very little at any moment. The emergency withdrawal (in **Settings**; turning it on sets fee money aside) has been tested end to end on mainnet (~1 day, ~0.7% in fees), but is still new.

At the end of setup the server restarts once by itself to switch to real money; if the page stops answering for about a minute, wait, then refresh.

*(Advanced: setting `EBP_MODE=test` in `.env` before setup makes Signet the setup page's initial selection instead of Mainnet. Once the wallet exists, the network chosen on the page always wins.)*

## Later

- **Built-in Help tab & Doctor report.** Open the **Help** tab in your dashboard anytime to search plain-English guides, click **What does this mean?** links, or copy safe AI helper prompts. If you ever need help debugging, open **Settings → Backups → Get help: a report for whoever helps you → Make the report** — it creates a secret-free summary you can paste into an AI assistant or send to a helper.
- **A nicer address, later.** The free `sslip.io` address is built from the server's IP, so it changes if you rebuild the server: reserve the IP in DigitalOcean (**Networking → Reserved IPs**) to keep it. Once you are comfortable with EBP, you can move to your own domain, like `pay.myshop.com`, right from **Settings → Look and web address → Use your own address**, with the old address kept as a backup: [OWN_DOMAIN.md](OWN_DOMAIN.md) (Cloudflare is the easy path).
- **Updating.** Nothing updates itself. The admin **Home** page tells you when a new version exists and lets you update from your browser: [UPGRADING.md](UPGRADING.md).
- **Something looks wrong:** [IF_SOMETHING_LOOKS_WRONG.md](IF_SOMETHING_LOOKS_WRONG.md) (money going to the wrong place, a leaked password or key) and [KNOWN_ISSUES.md](KNOWN_ISSUES.md).
- **Start over:** before setup is finished, destroy the Droplet and make a new one.

## Other options

- **Comfortable with a terminal, on another VPS:** [START_HERE_ADVANCED.md](START_HERE_ADVANCED.md).
- **Another hosting company, Render, or your own computer:** [OTHER_HOSTS.md](OTHER_HOSTS.md).
- **Shopify:** not supported. WooCommerce comes first; Shopify is planned for a much later release. [Notes](dev/SHOPIFY.md).
- **Optional:** wallet-side payment-address verification with Branta can be turned on in Settings (off by default; a separate paid Branta account and approval are required). [Notes](dev/BRANTA.md).
- **Developers:** [dev/TECHNICAL.md](dev/TECHNICAL.md).

## Glossary

The full list is in [GLOSSARY.md](GLOSSARY.md) and in the **Help** tab of your payment server.

- **Signet:** a practice Bitcoin network with worthless coins (available on the setup page under **Network**, or pre-selected with `EBP_MODE=test`).
- **Mainnet:** real Bitcoin (the setup page's default on fresh installs, with a warning and confirmation box).
- **Till:** the small wallet on your server that receives payments. EBP moves its contents to your own wallet automatically.
- **Two-step sign-in:** a second lock on the admin page: your password plus a 6-digit code from an app on your phone (or a passkey / **Passkey-only** approval).
- **Recovery words:** 12 words that can rebuild the till wallet.
- **Ark:** the payment technology EBP uses. Leave its server at the default.
- **API key:** the password your shop uses to ask EBP for payments.
- **Webhook / signing secret:** the message EBP sends your shop when an order is paid, and the secret that proves it came from EBP.
