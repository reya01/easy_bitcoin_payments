# DRAFT — Start here with Sovereign Hybrid Compute (SHC), advanced

> **Status: rough draft — not tested or implemented; planned for v0.8.** This is a backup route for people who are comfortable using SSH, or who have an AI assistant such as Hermes or Maple Work that can run commands for them. It has **not** been rehearsed by the Easy Bitcoin Payments (EBP) project on SHC, and it is not linked from the beginner guide until it is tested. If you are new to terminals and do not have an AI helper, use [START_HERE.md](../START_HERE.md) with DigitalOcean instead.

This page takes you from ordering an SHC server to the EBP setup page. It follows the same EBP install as DigitalOcean, but SHC needs one extra step: because SHC's order form has no paste-in setup-script box, you (or your AI helper) run the setup over SSH. The browser steps after that are the same.

> **Never give an AI, or anyone, your passwords, private keys, API key, signing secret, recovery words or backups.** If an AI helper runs the SSH commands, give it its own SSH key added to this server only. You type the EBP admin password and write the 12 recovery words yourself.

## About SHC and what is different

SHC (Sovereign Hybrid Compute) sells KVM servers in Texas and Kansas. You can sign up with an email address or a Nostr key, pay in Bitcoin (on-chain or Lightning), and get root access and a static IPv4 address.

What you need to know before starting:

- **SHC bills in Bitcoin only.** There is no card or bank option.
- **Prices change.** At the time of writing (24 December 2026), SHC Starter is listed at about **$7.32/month** for 1 vCPU, 4 GB RAM, 8 GB SSD; **$7.78/month** for the same with 8 GB NVMe; and **$7.29/month** for HDD. The live configurator shows the exact price for your term and disk size.
- **8 GB of disk is too small for the normal EBP install.** EBP builds the server from source the first time, adds a 2 GB swap file, and keeps the wallet, orders and backups on the same disk. Choose **50 GB of storage or more** at checkout (SHC lets you raise it, up to 512 GB). DigitalOcean's tested plan includes 50 GB for comparison.
- **As of 24 December 2026, SHC has no DigitalOcean-style "paste a setup script" box at checkout.** SHC says its images are cloud-init ready, but the web order form does not ask for user-data, and the ordering API does not accept cloud-init at order time. Newer SHC API versions have a post-provision cloud-init endpoint, but this guide does not depend on it. You need SSH or an AI helper.
- **This page assumes an x86-64 Ubuntu 24.04 LTS server with no desktop.** That is the tested EBP host type. Other images are untested.

You still need the same things as the DigitalOcean guide: a WooCommerce shop with a public web address, the plugin zip from the [Releases page](https://github.com/reya01/easy_bitcoin_payments/releases), a phone wallet app (Noah on Android or Arké on iPhone), pen and paper, a password manager, and a free [signet](https://signet.2nd.dev/) login for play coins. See [START_HERE.md](../START_HERE.md) for the full list of requirements.

## 1. Order your SHC server

1. In your browser, open SHC's [deploy page](https://sovereignhybridcompute.com/deploy?preset=starter) or sign in to the [SHC client portal](https://blesta.sovereignhybridcompute.com/) and open **Order → Cloud VPS**.
2. Pick a normal Cloud VPS line: **NVMe Cloud VPS** (Katy, Texas) or **SSD Cloud VPS** (Cherryvale, Kansas). **HDD** also works but is slower for the first build. Do not pick a Dev VPS or a desktop image.
3. Choose the **Starter** size (1 vCPU, 4 GB RAM), then:
   - **Operating System:** Ubuntu **24.04 LTS**.
   - **Desktop:** **none**.
   - **Storage:** raise it to **50 GB** (or more). The default 8 GB is not enough for EBP's first build, swap, wallet and backups.
   - **Term:** a monthly term is the right choice for a server you will keep. Short terms cost more per day. You can check the live total before paying.
   - **SSH key:** paste your **public** SSH key (`~/.ssh/id_ed25519.pub`, or an ECDSA key) if you have one. Never paste your private key. If SHC offers to turn off password login when a key is added, do that only after you confirm the key works in a second SSH window; the SHC Console can recover a lockout.
4. Create the service and pay the invoice in Bitcoin. SHC says servers are usually deployed within a few minutes of the payment confirming.
5. When the service is ready, open the **SHC client portal → your service → Details/Console**. Save the server's IPv4 address and the login username shown there in your password manager. SHC keeps the same static IPv4 for the service. While in the portal, turn on two-factor sign-in for your SHC account.

> **If an AI helper orders for you:** use the SHC website yourself for the order and payment, or give the helper a scoped SHC API key and approve the exact order and price before it submits anything. Do not give it your SHC account password.

## 2. Connect to your server

You can connect from your own terminal, or let an AI helper do it.

**From your own computer**, open a terminal and run:

```bash
ssh root@YOUR.SERVER.IP
```

The username might not be `root`: SHC's client portal shows the login user under your service details. If your login is not root, run the commands in step 3 with `sudo` in front.

If you added an SSH key at checkout, use it (for example `ssh -i ~/.ssh/id_ed25519 root@YOUR.SERVER.IP`). If you did not add a key, SHC shows the initial password in the portal; change to an SSH key when you can, or use **SSH keys and access** in the portal to add one.

**If an AI helper such as Hermes or Maple Work is doing the server work:**

- Have the helper create its own SSH key pair if it does not have one.
- Add the helper's **public** key to this SHC service in the portal (or at checkout). The private key stays with the helper.
- Tell the helper to run only the Step 3 commands below, then stop.
- Do not give the helper your SHC password, EBP admin password, API key, signing secret, 12 recovery words or backup file.

## 3. Install EBP on the server (SSH or AI helper)

Run these commands **on your SHC server**, not on your own computer and not on your WooCommerce site. They assume Ubuntu 24.04.

```bash
# 1. Basic packages and firewall. Docker publishes ports 80 and 443 for Caddy.
sudo apt-get update
sudo DEBIAN_FRONTEND=noninteractive apt-get install -y \
  git curl ca-certificates docker.io docker-compose-v2 \
  ufw fail2ban unattended-upgrades
sudo systemctl enable --now docker fail2ban unattended-upgrades
sudo ufw default deny incoming
sudo ufw default allow outgoing
sudo ufw allow OpenSSH
sudo ufw allow 80/tcp
sudo ufw allow 443/tcp
sudo ufw --force enable

# 2. Download EBP's setup files into /opt/ebp.
sudo git clone --depth 1 --branch main \
  https://github.com/reya01/easy_bitcoin_payments.git /opt/ebp

# 3. Add swap, start Docker, build EBP, and wait for the setup box.
sudo /opt/ebp/scripts/vps-setup.sh
```

What this does and why:

- Installs Docker, git, swap and basic firewall/security packages.
- Opens only SSH (22) and web ports (80 and 443) in the host firewall. EBP itself listens on `127.0.0.1:8080` and is not exposed.
- Downloads the latest tested EBP code from `main` (the same branch the DigitalOcean setup uses). To install a named release instead, replace `--branch main` with that release's tag (for example `--branch v0.3.8-rc1`).
- Adds a 2 GB swap file, starts the stack, and builds the EBP program from source. **The first build takes 15 to 30 minutes** and is quiet for much of that time. Keep your SSH session open. If it disconnects, run `sudo /opt/ebp/scripts/vps-setup.sh` again; Docker reuses the build it already did.
- At the end, it prints a box containing the web address and a **SETUP CODE**. The same box is saved for you in `/root/EBP-START-HERE.txt` and shown on the SHC browser Console login screen. The file is only readable by root; the setup code is only needed until setup is finished.

> **AI helper:** stop after `/opt/ebp/scripts/vps-setup.sh` finishes. Check that `docker compose ps` in `/opt/ebp` shows the service running, but do not print the SETUP CODE, `.env`, wallet files, backups or logs containing secrets to the chat. Tell me the web address from the box and where I can read the code myself in the SHC Console or `/root/EBP-START-HERE.txt`.

If the command says `permission denied` for Docker, log out and back in; if it still says it, use `sudo`.

## 4. Get the setup code and open the setup page

You need the SHC browser Console or SSH to read the setup box once:

1. Open the **SHC client portal → your service → Console**. The login prompt should show the Easy Bitcoin Payments box with the web address and SETUP CODE.
2. If it only shows a normal login prompt, sign in with the server user from the portal, then run:
   ```bash
   sudo cat /root/EBP-START-HERE.txt
   ```
   Or, from your own terminal: `ssh root@YOUR.SERVER.IP cat /root/EBP-START-HERE.txt`. If you miss the box, running `sudo ebp-info` on the server shows it again.
3. Copy the web address (it ends in `/setup`) into your browser's address bar.

**Do not continue if the address only works over plain `http://` from the internet.** EBP refuses public setup over plain HTTP because your recovery words and admin password would cross the network unprotected. SHC's free `<your-ip>.sslip.io` address gets a real HTTPS padlock if ports 80 and 443 are open.

## 5. Finish setup in your browser

From here, follow the same browser steps as the DigitalOcean guide:

- [Step 4 — Finish setup in your browser](../START_HERE.md#4-finish-setup-in-your-browser)
- [Step 5 — Make a test payment](../START_HERE.md#5-make-a-test-payment)
- [Step 6 — Connect your shop](../START_HERE.md#6-connect-your-shop)

The important points:

- Type the **SETUP CODE** from step 4, create the wallet, write the 12 recovery words on paper twice, set a long admin password, and enter your payout address.
- Save the API key and signing secret in your password manager; they are shown once.
- Turn on two-step sign-in under **Settings** on your payment server, and save the backup codes.
- Make a small test payment and complete the WooCommerce connection before taking real orders.

> **Real bitcoin is experimental.** The server creates either a play-money (signet) wallet or a real-money (mainnet) wallet during setup, for good. Read [Real money (experimental)](../START_HERE.md#real-money-experimental) before choosing mainnet. Never test with money you cannot afford to lose.

## 6. Backups on SHC (do both)

SHC gives every server snapshots and off-VM backups, but **automatic backups are off until you set a schedule**. On a Starter server, 1 off-VM backup is included; higher plans include more.

1. **In the SHC client portal**, open your service → **Backups**, set a backup schedule, and check that a backup completes. Snapshots are useful before upgrades, but they are not a replacement for a backup in another place.
2. **In EBP**, open your payment server's admin page → **Settings → Download a backup**, save the file away from the server, and press **Check a backup** to prove it opens. This is the backup tested in [RECIPE_BACKUP.md](../RECIPE_BACKUP.md); SHC's own backup does not replace it. You still need your 12 recovery words.

SHC's data is encrypted at rest, and SHC says you can register zero-knowledge keys if you want backups only you can open. That is optional; the steps above are the minimum.

## If something goes wrong

- **Cannot open the SHC Console or SSH:** In the SHC portal, open your service → **Console** (browser keyboard access works without SSH), check the IP and username under Details, or add a new SSH public key in the portal. If you still cannot get in, open an SHC support ticket. Do not reinstall the OS until you have a backup — a reinstall wipes the disk.
- **The build stops, the server freezes, or Docker says no space:** Check `free -m` and `df -h` over SSH. The first SHC build needs the 50 GB disk and the 2 GB swap file. If storage is full, increase the plan's storage in the SHC portal (disk cannot be shrunk later), pay the prorated invoice, then run `sudo /opt/ebp/scripts/vps-setup.sh` again. If memory is low, run the swap command from the same script again: it only adds the swap file once.
- **The setup address does not open:** Check that the server is running with `cd /opt/ebp && sudo docker compose ps`, check that ports 80 and 443 are open in ufw and in SHC's firewall, and wait 2 minutes. If you used an own domain, confirm its A record points at the SHC IPv4 and that any proxy is turned off (DNS only). See [OWN_DOMAIN.md](../OWN_DOMAIN.md).
- **SHC suspended the server for non-payment:** SHC says a service is suspended 7 days after the due date and data is kept while it is suspended; pay the invoice in the portal and it starts again. Do not let a live payment server stay suspended: customers cannot pay, and payout/settlement stops.
- **A payment or payout looks wrong:** Stop and read [IF_SOMETHING_LOOKS_WRONG.md](../IF_SOMETHING_LOOKS_WRONG.md). Do not try random fixes on a server holding money.

## Everyday commands

Run these from your own terminal (or ask your AI helper):

```bash
ssh root@YOUR.SERVER.IP
cd /opt/ebp
sudo docker compose ps                         # is it running?
sudo docker compose logs --no-color --tail 100 ebp     # payment server log
sudo docker compose logs --no-color --tail 100 caddy   # padlock/web server log
sudo docker compose logs --no-color ebp | grep "SETUP CODE"  # only until setup is done
sudo ./scripts/start.sh                        # start/restart; keeps your https setting
```

Settings live in `/opt/ebp/.env` (web address, selected image). Your wallet and orders live in the Docker volume `ebp-data`. **Never delete that volume and never run `docker compose down -v`.** Do not share `.env` or backups with an AI helper or support person.

For software updates, use **Home** on your payment server's admin page after setup (the update helper is installed by the setup script), or follow [UPGRADING.md](../UPGRADING.md). To update from the admin page, run `sudo /opt/ebp/scripts/install-update-helper.sh` once if it is not already installed. Updates never run by themselves.

## For your AI helper: copy this

```text
You are helping me install Easy Bitcoin Payments (EBP) on a fresh
Sovereign Hybrid Compute (SHC) Cloud VPS running Ubuntu 24.04 LTS.
Read docs/dev/SHC_START_HERE_DRAFT.md first, and docs/START_HERE.md for the
browser steps after the install.

Rules:
- Connect over SSH with the key I gave you. Never ask for, read aloud, or
  send in chat my SHC password, EBP admin password, API key, signing
  secret, 12 recovery words, wallet files, .env file or backups.
- Run only the Step 3 install commands in docs/dev/SHC_START_HERE_DRAFT.md on
  the server. Do not modify EBP's scripts or weaken TLS, firewall rules,
  two-step sign-in, payout rules or update checks.
- Do not create a wallet, set an admin password, or handle recovery words
  for me. Stop after the install script finishes.
- Do not print the SETUP CODE or any secret from the command output.
  Tell me the web address from the install box and where I can read the
  code myself (SHC Console login screen or /root/EBP-START-HERE.txt).
- Verify the container is running with docker compose ps in /opt/ebp,
  then stop and tell me to finish the setup page in my browser.
- Ask me before spending money, ordering, upgrading, cancelling or
  changing anything in SHC.
```

## Not tested yet

- SHC Cloud VPS on NVMe, SSD or HDD, with any SHC region or term. The project has only tested DigitalOcean's path end to end; CI rehearses Ubuntu 24.04 with the same scripts on a clean machine.
- SHC's API cloud-init route. Do not rely on it for EBP; this guide uses SSH after the server is created.
- SHC snapshots/restores as a replacement for EBP's own backup. Use both.

For general host trust and alternatives, see [OTHER_HOSTS.md](../OTHER_HOSTS.md). For current limits, see [KNOWN_ISSUES.md](../KNOWN_ISSUES.md) and [GLOSSARY.md](../GLOSSARY.md).
