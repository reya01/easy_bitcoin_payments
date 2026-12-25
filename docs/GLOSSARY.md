# Glossary: the words EBP uses

Plain-English meanings, in alphabetical order. The same list is in the **Help** tab of your
payment server (search "words" or "glossary").

- **Admin page:** the private web page where you run your payment server (Home, Payments, Alerts,
  Connect, Get Paid, Help, Settings). It is a different website from your WooCommerce site.
- **Alerts:** the tab that lists things that need you (for example a payment that could not be
  matched to an order) and shows your phone alerts.
- **API key:** the password your WooCommerce site uses to ask your payment server for a payment.
  Keep it private.
- **Ark:** the payment technology EBP's wallet uses. Customers can pay with an Ark wallet such as
  Arké or Noah. Leave the Ark server at its default.
- **Backup file:** an encrypted copy of your server's data (`.ebpbackup`). You download it from
  Settings. Your 12 recovery words are still the key to your money.
- **Branta (wallet checkmark):** an optional paid service that lets a customer's wallet show your
  shop name before they pay. Off by default.
- **Buyer receipt link:** a private, printable receipt page (`/r/…`) offered after checkout so a
  customer can save proof of payment without needing an account or email.
- **Connect tab:** where your payment server and your WooCommerce site are joined, where you send a
  test notification, and where you can configure custom webhooks for your own tools.
- **Custom webhooks:** optional signed paid notifications (`pay_link.paid`) sent to your own server
  or automation tool when a Pay Page payment finishes. Configured on the Connect tab.
- **Emergency withdrawal:** a last-resort way to get your money out if the Ark server stops
  working. It is in Settings and is not needed day to day.
- **Invoice:** a bill you make for one person without a web shop. They pay it by Lightning or Ark.
- **Lightning:** fast Bitcoin payments. The default way customers pay at checkout.
- **Mainnet:** real Bitcoin (the setup page's default on fresh installs, with a warning and
  confirmation box).
- **Passkey / Passkey-only:** a sign-in lock built into your phone or computer (fingerprint, face or
  PIN). With optional **Passkey-only** mode turned on in Settings, you can sign in and approve
  sensitive changes with one tap (password and authenticator code stay available as a fallback).
- **Pay Page:** a web page with your name on it where anyone can pay or tip you (a fixed price,
  preset amounts, or an amount they choose), plus an optional copy-paste Website button. No web shop
  needed.
- **Payout address:** your own wallet's address. EBP sends your money here automatically. Changes
  wait at least 24 hours on a real-money server.
- **Plugin:** the small add-on you install on your WooCommerce site. Update it when EBP asks.
- **Recovery words:** the 12 words that can rebuild your wallet. Write them down and keep them
  offline. Never share them, not even with an AI.
- **Sats:** the small unit EBP shows amounts in. 100,000,000 sats is 1 bitcoin.
- **Shop name / logo:** what customers see on checkout and Pay Pages. You set them in Settings.
- **Signet:** a practice Bitcoin network with worthless coins (selectable on the setup page under
  **Network**, or pre-selected with `EBP_MODE=test`).
- **Sweep:** EBP's automatic move of your money from the small till to your own payout address.
- **Till:** the small wallet on your server that receives payments before they are swept to you.
- **Two-step sign-in:** a second lock on the admin page: your password plus a code from an app
  or a passkey.
- **Webhook / signing secret:** the message EBP sends your shop when an order is paid, and the
  secret that proves it really came from EBP.
