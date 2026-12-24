# Plug-in Raspberry Pi box & cost-covering fundraiser kits (brainstorm, not promised)

**Status: brainstorm and written design notes only — not scheduled and not promised.**
There is no Raspberry Pi appliance recipe or fundraiser kit in this repository, and we are
not guaranteeing this will ever be built.

**Caveat on EBP's focus:** EBP's primary mission is helping **beginners** accept Bitcoin
as easily as possible from a phone, with one curated path (DigitalOcean). Buying or
maintaining physical hardware departs somewhat from that focus — for someone starting from
zero online, a small cloud VPS is still simpler on day one than buying hardware and dealing
with home power or internet hiccups. We would only consider this after `v1.0`, ARM64
(`v0.8`), and proving outbound-only WooCommerce pull mode ([UMBREL.md](UMBREL.md)) first.

## Why no custom OS respin (95% of the result for <=20% of the effort)

Building and maintaining a custom Linux OS image (`rpi-image-gen`, custom A/B updaters,
1 GB `.img.xz` releases, kernel/firmware/Wi-Fi regressions) is 80% of the ongoing burden.
We do not need one.

Instead, we can reuse EBP's existing **`cloud-init`** pattern on **stock Ubuntu Server
24.04 ARM64** (the exact same OS already tested on DigitalOcean):

1. Open **Raspberry Pi Imager 2.0** (GUI, zero CLI) and select official **Ubuntu Server
   24.04 ARM64**.
2. Optionally enter shop Wi-Fi in Imager's GUI (Ethernet needs nothing) and drop in EBP's
   `cloud-init` `user-data` block.
3. Plug the box into power and the router → wait ~10 minutes → open `http://ebp.local`
   (Avahi/mDNS) on your phone → land straight on EBP's existing `/setup` wizard.

What this avoids:
- No custom OS image pipeline or 1 GB release artifacts to host and sign.
- Canonical handles OS security updates (`unattended-upgrades`), and EBP's existing
  browser-based **Home → Update card** handles EBP updates.
- Reuses ~90% of `deploy/cloud-init.yaml`, `scripts/vps-setup.sh`,
  `scripts/update-helper.sh`, and `v0.8`'s ARM64 binary.

## Target hardware & honest cost (checked December 2026)

Memory shortages raised 2 GB+ Raspberry Pi prices in 2026, but 1 GB boards held their
original price — and native `ebp` + `barkd` (running as systemd services without a heavy
desktop or multi-app stack) use under ~150 MB RAM, leaving plenty of headroom on 1 GB:

| Component | December 2026 estimate |
| --- | --- |
| **Raspberry Pi 4 (1 GB)** or **Raspberry Pi 5 (1 GB)** | **$35** (Pi 4) or **$45** (Pi 5) |
| Official USB-C power supply (avoids brownouts/SD corruption) | ~$12 |
| High-endurance 32 GB microSD card | ~$10 |
| Simple case + short Ethernet cable | ~$10–$12 |
| **Realistic all-in kit total** | **~$65–$75 one-time** (~$6–$11/yr power) |

*(Raspberry Pi Zero 2 W at $15 has only 512 MB RAM and no Ethernet port, so it is ruled out.)*

## Hardware approach: stock certified Pi + custom case + optional mini HAT (no custom mainboard)

We deliberately rule out custom ARM/Linux SBCs and custom Raspberry Pi CM4/CM5 carrier
boards: even when a Compute Module carries a modular radio FCC ID, putting it on a custom
carrier board creates a new product requiring FCC Part 15 Subpart B ($1.5k–$5k) and EU CE
EMC/RED ($10k–$25k) testing plus $2k–$8k of board engineering — poor risk/reward for a
small cost-covering fundraiser.

Instead, if we ever build fundraiser kits, we stick to **Level 3 (zero mainboard changes)**:

- **Stock certified core:** unmodified 1 GB Raspberry Pi 4 ($35) or Pi 5 ($45) + official
  USB-C power supply + high-endurance 32 GB microSD card. Preserves Raspberry Pi's existing
  FCC/CE certifications intact.
- **Custom open-source EBP enclosure:** 3D-printed EBP-branded shell (~$3–$8/unit in small
  batches, STL/CAD files published open-source in the repo) plus a plain printed 3-step
  quick-start card in the box (*"1. Plug into router. 2. Plug in power. 3. Open `ebp.local`
  on your phone."*).
- **Optional mini GPIO "Status HAT" (open-source KiCad, low-speed I²C only):** a tiny
  add-on board (~$4–$8 assembled via JLCPCB in batches of 50; no radios, no high-speed
  buses, no switching regulators) with a small OLED display (`ebp.local`, server status,
  `"Paid!"` flashes), status LEDs, and a physical **Pause payments** switch wired to EBP's
  existing pause control.
- **Zero-inventory batch pre-orders:** take small pre-ordered batches (e.g., 25–50 kits,
  eventually dogfooding EBP's own `v1.1` stock caps + `v1.3` Pirate Ship CSV export) before
  buying parts, publishing the exact per-kit cost breakdown alongside the free DIY shopping
  list and Imager guide. Record sales/expenses cleanly for tax compliance even at $0 profit.

## Always free and open source — optional cost-covering fundraiser kits (never for profit)

- **EBP will always remain free and open source (MIT).** The exact stock Ubuntu 24.04 +
  `cloud-init` flashing instructions stay 100% free for anyone to follow themselves or use
  to flash boxes for their local Bitcoin meetup.
- **Cost-covering fundraiser only (never for profit):** we may consider offering
  pre-flashed plug-in kits purely as a transparent fundraiser to help cover real project
  expenses (domains, test servers, real-money drills, CI/hardware costs) — never as a
  profit-making hardware business.
- **Pre-flashed wallet trust model:**
  - Every EBP release stays byte-reproducible and Cosign-signed, so any buyer can verify
    what is on the SD card (or re-flash it themselves in 3 clicks).
  - EBP's `/setup` wizard already **refuses any pre-existing wallet in `barkd`'s folder** —
    guaranteeing that only the buyer generates and sees their 12 recovery words.

## Networking with zero third-party relays

Honoring EBP's no-third-party-relay stance:
- **`/admin` and `/setup` stay LAN-only** (never exposed to the public internet).
- **Works behind any router, CGNAT, or Starlink with zero port-forwarding:**
  - **Invoices tab** (share Ark/Lightning text or QR picture via Signal/Proton/email).
  - **WooCommerce via Outbound-Only Pull Mode** (same engine described in
    [UMBREL.md](UMBREL.md) — `POST /?wc-api=ebp_bitcoin_bridge`, Ed25519-signed payloads,
    zero open inbound ports).
  - **Future Counter POS** (LAN-only between the shop's phone/tablet and `ebp.local`).
- **Optional public Pay Pages / Micro-Store (no WooCommerce):**
  - Direct Home via auto UPnP/NAT-PMP + DDNS + `TLS-ALPN-01` on port 443 where the ISP
    allows it (disclosing plainly that the home/shop IP appears in DNS), or the merchant's
    own $4 zero-keys edge VPS.

## Omarchy & AI-agent companion (separate lane)

- **Not as the OS for a $35 headless till:** Omarchy 4.6 officially supports Raspberry Pi 4
  (`omarchy-4.6.1-aarch64.iso`), but it is a full Hyprland/Chromium rolling Arch desktop
  requiring 4–8 GB RAM ($100+ board), a much larger package attack surface, and keeping a
  cloud-connected AI coding agent on the same machine as `barkd` keys widens the blast
  radius.
- **Great as a desktop companion:** an optional, plain-Markdown **EBP Agent Skill** (for
  Omarchy and other AI-assisted desktops) can guide owners through setup (DigitalOcean,
  Umbrel, or Pi) and help interpret EBP's scrubbed **Doctor report** in plain English —
  while **never touching recovery words, admin passwords, API keys, or signing secrets**.

## Non-goals

- No custom Debian/Raspberry Pi OS distro to maintain.
- No custom ARM/Linux SBCs or CM4/CM5 carrier boards (avoids FCC/CE recertification cost and hardware NRE risk).
- No third-party relays or central proxy services.
- No spare Android phone app, no Start9, no RaspiBlitz.
- No weakening of EBP's reproducible-build, zero-CLI, or small-till guarantees.
