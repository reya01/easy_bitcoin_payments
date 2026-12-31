//! Built-in Help tab: a deterministic, versioned answer book and the mapping
//! from every existing warning to its plain-English explanation.
//!
//! Everything here is static curated content derived from EBP's own user docs
//! and real warning wording. There is no model, no network call, no database
//! read and no telemetry. JavaScript only renders/search-displays what this
//! module returns; search and warning lookup happen here in Rust.
//!
//! The answer book never invents a remediation button. Where EBP already has a
//! safe control, a topic names that existing control and where it lives; where
//! no safe action exists, the topic says so.

use serde::Serialize;

const SERVER: &str = "On your payment server";
const SHOP: &str = "On your WooCommerce site";
const PHONE: &str = "On your phone";
const HOST: &str = "At your hosting company's website";
const COMPUTER: &str = "On your computer";
const DNS: &str = "At your domain company's website";
const BROWSER: &str = "In your browser";
const WALLET: &str = "In your Bitcoin wallet app on your phone";
const WEBSITE: &str = "On your website";

#[cfg(test)]
const PLACES: &[&str] = &[
    SERVER, SHOP, PHONE, HOST, COMPUTER, DNS, BROWSER, WALLET, WEBSITE,
];

/// One numbered step. `place` always says where the step happens, so a beginner
/// never has to guess which website or device is meant.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Step {
    pub place: &'static str,
    pub text: &'static str,
}

const fn step(place: &'static str, text: &'static str) -> Step {
    Step { place, text }
}

/// One answer book article.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Topic {
    pub id: &'static str,
    pub title: &'static str,
    /// Other ways a beginner might ask the same question.
    pub questions: &'static [&'static str],
    /// Search words and phrases.
    pub keywords: &'static [&'static str],
    /// Plain-English cause or short answer shown under "What this means".
    pub cause: &'static str,
    pub steps: &'static [Step],
    /// Where an existing EBP control already does the safe next step, named by
    /// its location. Never a new action button or an endpoint.
    pub existing_action: Option<&'static str>,
    /// Technical wording behind "More details" (optional).
    pub details: &'static str,
    pub related: &'static [&'static str],
    /// Plain reference to the bundled/user guide this answer was condensed from.
    pub source: &'static str,
}

/// Deterministic mapping from a warning class to its answer book topic.
/// `kind` is `home_check`, `phone_alert` or `phone_notice`.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct WarningHelp {
    pub id: &'static str,
    pub kind: &'static str,
    pub topic: &'static str,
    /// Existing control/location when one already does the safe next step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing_action: Option<&'static str>,
}

const fn map_warning(
    id: &'static str,
    kind: &'static str,
    topic: &'static str,
    existing_action: Option<&'static str>,
) -> WarningHelp {
    WarningHelp {
        id,
        kind,
        topic,
        existing_action,
    }
}

/// Index entry so the page can label related topics without copying title text
/// into JavaScript.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct IndexEntry {
    pub id: &'static str,
    pub title: &'static str,
}

/// One optional copy-paste prompt a beginner can hand to an external AI
/// assistant (ChatGPT, Claude, Gemini, etc.). Prompts never ask for secrets,
/// passwords, recovery words, or unsafe terminal commands.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct AiPrompt {
    pub label: &'static str,
    pub prompt: &'static str,
}

const fn ai_prompt(label: &'static str, prompt: &'static str) -> AiPrompt {
    AiPrompt { label, prompt }
}

pub const TOPICS: &[Topic] = &[
    Topic {
        id: "update",
        title: "An update is available. How do I update safely?",
        questions: &[
            "How do I update my server?",
            "An update says X, what do I do?",
            "The update card says the signature check failed",
            "The update helper did not answer",
            "Should I update now or wait?",
        ],
        keywords: &[
            "update", "upgrade", "new version", "start update", "update now",
            "signature check failed", "release", "security update", "older",
            "same version", "helper did not answer",
        ],
        cause: "EBP never updates itself. The Home tab offers a new version when one is published, and you decide twice: first to check it, then to install it. Nothing changes until you confirm on the second screen.",
        steps: &[
            step(SERVER, "Open Home. The Update card shows the new version and what changed. Read the release notes first, and update one release at a time."),
            step(SERVER, "If the card asks you to prepare, open Settings → Download a backup, type your admin password and press Download encrypted backup. Keep the file off this server."),
            step(SERVER, "Make sure you still have your 12 recovery words on paper. The server can never show them again."),
            step(SERVER, "On Home, press Start update. It only checks the new version; nothing changes yet."),
            step(SERVER, "When the card shows Now and New side by side, tick both boxes (fresh backup and recovery words), type your admin password and your authenticator code if two-step sign-in is on, then press Update now."),
            step(SERVER, "Wait about a minute, then refresh the admin page. Check that Home says the wallet is connected before you take payments again."),
        ],
        existing_action: Some("On your payment server: Home → Update card → Start update, then Update now; backup is at Settings → Download a backup → Download encrypted backup."),
        details: "Updates are signed images built by EBP's release workflow. Start update checks the signature and shows the exact image digest before Update now is enabled; the helper refuses to go backwards. If the page update is not available or fails, the backup way from your hosting company's Console is under the Update card's 'Did the automatic update fail?' fold and in the update guide. Signature failed, commit mismatch or an older/same version means nothing was changed.",
        related: &["backup", "restore", "wallet-update-needed"],
        source: "EBP guide: docs/UPGRADING.md",
    },
    Topic {
        id: "backup",
        title: "Is my backup current? How do I save and check one?",
        questions: &[
            "Is my backup current?",
            "How do I download a backup?",
            "How do I check that my backup opens?",
            "My last backup is old",
            "What is in the backup file?",
        ],
        keywords: &[
            "backup", "backups", "current", "download backup", "encrypted backup",
            "check backup", "check this backup", "last backup", "old backup",
            "ebpbackup", "restore file",
        ],
        cause: "Your downloaded backup file is a snapshot from the moment you saved it. Home asks for a fresh one on a real-money server when none has been downloaded for more than 14 days, or when you have never downloaded one. Your 12 recovery words are separate and restore the money.",
        steps: &[
            step(SERVER, "Open Settings → Download a backup, type your admin password and your authenticator code if two-step sign-in is on, then press Download encrypted backup."),
            step(COMPUTER, "Save the file that ends in .ebpbackup somewhere that is not this server: your phone's files, your computer or cloud storage."),
            step(SERVER, "To test it, open Settings → Check a backup, choose the file, type the password you had when you downloaded it and press Check this backup. Nothing is changed and the file is not kept."),
            step(COMPUTER, "After you change your admin password, download a fresh backup: older files still open with the password you had when they were made."),
        ],
        existing_action: Some("On your payment server: Settings → Download a backup → Download encrypted backup. To test a file: Settings → Check a backup → Check this backup."),
        details: "The file contains your order history, settings and encryption key, and the wallet files when this server runs the wallet itself. It does not contain two-step sign-in (it comes back off after a restore). Anyone with the file can guess its password offline, so use a long admin password. Pre-upgrade copies on the server share its disk and are not off-server backups.",
        related: &["restore", "update"],
        source: "EBP guide: docs/RECIPE_BACKUP.md",
    },
    Topic {
        id: "restore",
        title: "How do I restore my shop on a new server?",
        questions: &[
            "How do I restore on a new server?",
            "How do I move EBP to a new server?",
            "My old server is lost. How do I bring my shop back?",
            "What do the 12 recovery words bring back?",
        ],
        keywords: &[
            "restore", "new server", "move server", "recovery words", "12 words",
            "lost server", "bring back", "replace server", "wizard restore",
        ],
        cause: "Two things bring a lost server back: your 12 recovery words bring back the money in the wallet, and your newest .ebpbackup file (with the password it had when downloaded) brings back orders, settings, payout address and shop connection. Never run the old and new servers at the same time.",
        steps: &[
            step(HOST, "If the old server still exists, turn it off (power off, do not delete it). Make a fresh server the same way as the first time, in the same mode (play money or real money), and stop when it shows the setup page and setup code."),
            step(BROWSER, "Open the new server's setup address, type the setup code, and on the Create your wallet step choose Restore the wallet I already have, from my 12 words."),
            step(BROWSER, "Type your 12 words in order, tick that your paper copy exists, and press Restore my wallet. Only the setup page ever sees them."),
            step(BROWSER, "On Bring back your orders and settings, choose your newest .ebpbackup file, type its password and press Restore from this backup. The new server restarts by itself; this takes about a minute."),
            step(BROWSER, "Open your new server's address followed by /admin and sign in with the admin password you had when you downloaded the backup."),
            step(SERVER, "Open Settings → Two-step sign-in (2FA) and turn two-step sign-in back on. Then open Home and check the balance, orders and payout address; coins can take a few minutes on play money or up to about an hour on real money to appear."),
            step(SHOP, "If the new server has a different web address, open WooCommerce → Settings → Payments → Bitcoin and change Server address to the new address. The API key and signing secret come back with the backup."),
            step(SERVER, "Place a small test order to prove the shop connection, then open Settings → Download a backup and save a fresh file off the server."),
        ],
        existing_action: Some("On the new server's setup page: Restore the wallet I already have, from my 12 words, then Bring back your orders and settings → Restore from this backup."),
        details: "The wallet folder inside the backup file is never used because it may be out of date; the 12 words restore the wallet. Orders paid after your last backup are missing from the server's list but WooCommerce still has them. An emergency withdrawal already in progress is carried by the backup file, not the words. A restore refuses to overwrite a server that already has orders or finished setup.",
        related: &["backup", "forgot-password-lost-phone", "recovery-words-seen"],
        source: "EBP guides: docs/RECIPE_BACKUP.md and docs/RESTORE_DRILL.md",
    },
    Topic {
        id: "forgot-password-lost-phone",
        title: "I forgot my admin password or lost my phone",
        questions: &[
            "I forgot my admin password",
            "How do I reset the admin password?",
            "I lost my phone and cannot get the authenticator code",
            "I lost my passkey device",
            "I lost my backup codes",
        ],
        keywords: &[
            "forgot password", "reset password", "lost phone", "lost authenticator",
            "authenticator", "6-digit code", "backup codes", "lost passkey",
            "locked out", "cannot sign in", "2fa",
        ],
        cause: "There is no email reset on purpose. If you still have your password, a backup code or another passkey, you can usually get in and fix it yourself in Settings. If you truly cannot sign in, the reset happens from your hosting company's server Console by following EBP's printed guide.",
        steps: &[
            step(SERVER, "If you forgot only the 2FA code: on the sign-in page, type one of your 10 backup codes in the code box instead. Each backup code works once."),
            step(SERVER, "If you lost the device holding a passkey: sign in with your password and the 6-digit authenticator code (or a backup code), then open Settings → Two-step sign-in (2FA) and remove the old passkey and add a new one."),
            step(SERVER, "If you forgot the admin password: on the sign-in page, open the step-by-step guide next to Forgot your password? It walks you through resetting it from your hosting company's Console."),
            step(SERVER, "If you lost your phone and have no backup codes: the same guide shows how to turn two-step sign-in off from your hosting company's Console. This also removes passkeys; add them again afterwards."),
            step(SERVER, "After you sign in again, open Settings → Download a backup and download a fresh backup. Older backup files still need the password they were made with."),
        ],
        existing_action: None,
        details: "Two-step sign-in is an authenticator app code (TOTP) and optionally passkeys; both use the same 10 single-use backup codes. Password reset, 2FA reset and passkey removal without signing in are Console-only recovery paths, documented in the guides; EBP has no email reset and no command is shown here as a fix. Five backup codes cover a lost phone; with none left, use the Console guide.",
        related: &["two-step-sign-in", "recovery-words-seen", "backup"],
        source: "EBP guide: docs/IF_SOMETHING_LOOKS_WRONG.md, section 2",
    },
    Topic {
        id: "recovery-words-seen",
        title: "Someone saw my 12 recovery words",
        questions: &[
            "Someone saw my 12 recovery words. What do I do?",
            "Are my recovery words safe?",
            "Someone saw my admin password",
            "Is my money at risk if my recovery words leaked?",
        ],
        keywords: &[
            "recovery words", "12 words", "seed words", "mnemonic", "leaked words",
            "someone saw", "wallet leaked", "admin password leaked", "saw password",
        ],
        cause: "The 12 recovery words can rebuild the small wallet on that payment server, so treat that wallet as no longer private. Your payout address belongs to your own wallet and is not affected by these words. An admin password alone can be changed before a payout change's 24-hour safety delay ends.",
        steps: &[
            step(SERVER, "If an admin password may be known: sign in and open Settings → Change admin password, type the current and new passwords (16+ characters) and press Change password. Turn on Settings → Two-step sign-in (2FA) if it is not already on."),
            step(HOST, "If the 12 recovery words may have been seen: stop using that server and turn it off from your hosting company's website (do not delete it yet)."),
            step(HOST, "Make a new server with a NEW wallet (new 12 words shown only on the new server's setup page) and set it up again. The small wallet on the server is kept small on purpose."),
            step(SHOP, "On your WooCommerce site, open WooCommerce → Settings → Payments → Bitcoin and change Server address to the new server's address."),
            step(SERVER, "On the new payment server, open Connect → Make a new API key and New signing secret, then paste both into the plugin on your WooCommerce site and press Save changes."),
            step(SERVER, "On the new payment server, open Settings → Download a backup and save the new backup off the server. Keep the old server's backup away from the new one."),
        ],
        existing_action: Some("On your payment server: Settings → Change admin password → Change password (for an admin password only). For exposed recovery words, use a new server with a new wallet."),
        details: "Anyone with the 12 words can rebuild the server's small wallet. The payout address you set in Settings is your own wallet and its keys are separate. Recovery words are shown for 60 seconds at setup and are never stored by the server; a screenshot or cloud-synced note can leak them. The old wallet's Ark coins can still expire if nobody renews them, which is another reason not to leave the old server running.",
        related: &["forgot-password-lost-phone", "stolen-payments", "backup"],
        source: "EBP guide: docs/IF_SOMETHING_LOOKS_WRONG.md, section 2",
    },
    Topic {
        id: "stolen-payments",
        title: "I think payments are being stolen or redirected",
        questions: &[
            "I think payments are being stolen or redirected",
            "My own wallet got less than my shop says was paid",
            "Customers paid an address that is not mine",
            "Something looks wrong on my dashboard",
            "What do I do if my payment server is compromised?",
        ],
        keywords: &[
            "stolen", "stole", "redirected", "redirect", "attacker", "hacked server",
            "wrong address", "missing money", "not my change", "security", "compromised",
            "payout changed", "recovery words",
        ],
        cause: "Treat this as urgent, but do not panic: the first steps stop new payments and check the one place the server cannot rewrite, your own wallet. Do them in order.",
        steps: &[
            step(SERVER, "Open Settings → Pause new payments and press Pause new payments. Then open Alerts → Payments that need you or the Home warning list to see what changed; do not change any other setting."),
            step(SHOP, "On your WooCommerce site, open WooCommerce → Settings → Payments and switch the Bitcoin payment method off so customers cannot start a new Bitcoin order. They can still pay another way."),
            step(HOST, "Turn the payment server off from your hosting company's website using its power-off option. Do not delete it yet; its disk copy is still there for later."),
            step(WALLET, "Open your own payout wallet and compare what arrived there with your paid orders. That wallet is the one place the server cannot rewrite."),
            step(HOST, "Change the password of your hosting account and turn on two-factor sign-in there. On your WooCommerce site, change the WordPress admin password too."),
            step(COMPUTER, "Write down what you saw (times, amounts, screenshots without passwords or keys) and keep it. Report suspected software faults privately using the project's security guide."),
            step(HOST, "Only after that, if you decide to rebuild, make a new server and restore your encrypted backup, then make a new API key and signing secret on your payment server's Connect tab and paste them into the plugin on your WooCommerce site. Do not reuse the old server."),
        ],
        existing_action: Some("On your payment server: Settings → Pause new payments → Pause new payments. To cancel a pending payout change: Settings → Where your money goes → Cancel the pending change."),
        details: "A changed payout address waits 24 hours on a real-money server, so a stolen login cannot redirect money instantly. If a pending change is waiting and you did not make it, cancel it in Settings → Where your money goes before changing your admin password. The WooCommerce shop holds the API key and signing secret but cannot move money out of the payment server; a hacked shop could show customers a wrong address. Your 12 recovery words are never needed to fix a suspected redirect.",
        related: &["pause-payments", "payout-address", "api-key-leaked", "shop-hacked"],
        source: "EBP guide: docs/IF_SOMETHING_LOOKS_WRONG.md, section 1",
    },
    Topic {
        id: "pause-payments",
        title: "How do I pause new payments?",
        questions: &[
            "How do I pause new payments?",
            "How do I stop customers starting new Bitcoin payments?",
            "How do I turn payments back on?",
        ],
        keywords: &[
            "pause", "paused", "stop payments", "turn off payments", "resume payments",
            "pause new payments", "emergency stop",
        ],
        cause: "Pausing stops customers from starting new Bitcoin payments while payments already started can still finish. Pausing needs no code on purpose, so it stays a one-tap emergency button.",
        steps: &[
            step(SERVER, "Open Settings → Pause new payments and press Pause new payments."),
            step(SHOP, "If you want to stop Bitcoin orders in your shop too, open WooCommerce → Settings → Payments and switch Bitcoin off there. Customers can still pay another way."),
            step(SERVER, "When it is safe to take payments again, open Settings → Pause new payments, type your authenticator code if two-step sign-in is on, and press Resume payments."),
        ],
        existing_action: Some("On your payment server: Settings → Pause new payments → Pause new payments (and Resume payments when ready)."),
        details: "Pausing does not destroy orders, invoices or wallet coins. On a real-money server resuming (like changing the shop-address lock or phone-alert settings) asks for your authenticator code when two-step sign-in is on; pausing never does.",
        related: &["stolen-payments", "shop-hacked", "two-step-sign-in"],
        source: "EBP guide: docs/IF_SOMETHING_LOOKS_WRONG.md",
    },
    Topic {
        id: "api-key-leaked",
        title: "My API key or signing secret may have leaked",
        questions: &[
            "My API key or signing secret may have leaked",
            "How do I change the shop connection keys?",
            "It says the signature does not match",
            "How do I make a new API key?",
        ],
        keywords: &[
            "api key", "signing secret", "webhook secret", "leaked", "rotate",
            "make a new api key", "new signing secret", "signature does not match",
            "shop connection", "connect tab",
        ],
        cause: "The API key lets your shop create payment requests and the signing secret proves payment notices came from your server. If either may have leaked, replace both and paste the new values into your shop plugin right away.",
        steps: &[
            step(SERVER, "Open Connect → Connect your WooCommerce shop → 2. API key and press Make a new API key. Confirm the dialog; the old key stops working immediately and the new key is shown once."),
            step(COMPUTER, "Copy the new API key into your password manager straight away, then paste it into the Server plugin settings on your WooCommerce site."),
            step(SERVER, "Under Connect → Connect your WooCommerce shop → 3. Payment notifications, press New signing secret and confirm. Copy the new secret shown once."),
            step(SHOP, "Open WooCommerce → Settings → Payments → Bitcoin, paste the new API key and signing secret, and press Save changes."),
            step(SERVER, "Under Connect → Connect your WooCommerce shop → 4. Test it, press Send a test notification. Then on your WooCommerce site place a small test order to prove the connection."),
        ],
        existing_action: Some("On your payment server: Connect → Connect your WooCommerce shop → Make a new API key and New signing secret; test with Send a test notification."),
        details: "The new key or secret is shown only once; if you lose it, press the button again. The old key/secret stops working immediately. The Connect tab also has an optional shop-address lock under card 2; only turn it on if your shop has a fixed outgoing IP address. A replaced key can also be recovered from the server's Console using the command in the shop guide if the response is lost.",
        related: &["shop-not-connected", "shop-hacked", "test-order-on-hold"],
        source: "EBP guides: docs/IF_SOMETHING_LOOKS_WRONG.md section 3 and docs/WOOCOMMERCE.md",
    },
    Topic {
        id: "shop-hacked",
        title: "My WooCommerce site was hacked or may have been exposed",
        questions: &[
            "My WooCommerce site was hacked",
            "My WordPress site may be exposed",
            "PHP security warning on my shop",
            "What if my shop is compromised?",
        ],
        keywords: &[
            "woocommerce hacked", "wordpress hacked", "shop hacked", "php", "site compromised",
            "exposed", "odd admin users", "unknown files", "shop malware", "php2shell",
        ],
        cause: "Bugs in WordPress or PHP can let a stranger take over the shop without any mistake by you. Your payment server is a separate server and the shop cannot move money out of it, but the shop holds your API key and signing secret and could show customers a wrong payment address.",
        steps: &[
            step(SERVER, "Open Settings → Pause new payments and press Pause new payments. Then on your WooCommerce site open WooCommerce → Settings → Payments and switch the Bitcoin payment method off."),
            step(WALLET, "Open your own payout wallet and compare it with paid orders since the problem may have started. This is the check that cannot be faked."),
            step(SERVER, "Open Connect → Make a new API key and New signing secret. Keep the new values out of the shop until it is clean."),
            step(SHOP, "Clean the shop: ask your host to restore a backup from before the problem and update PHP, WordPress and plugins, or rebuild it fresh. Change WordPress, hosting-account and database passwords and remove unknown admin users."),
            step(SERVER, "Open Settings and check the payout address and Security activity. Nothing there changes because of the shop, but it is a quick check that nothing else did."),
            step(SHOP, "Reconnect with the new key and secret following the WooCommerce guide, save the plugin settings, then on your payment server press Connect → Send a test notification."),
            step(SERVER, "Open Settings → Pause new payments and press Resume payments, then place a small test order on your WooCommerce site."),
        ],
        existing_action: Some("On your payment server: Settings → Pause new payments → Pause new payments; Connect → Make a new API key / New signing secret / Send a test notification."),
        details: "Your payment server is a different machine from the shop. The shop's key can only create/read/cancel payment requests and read status within limits; it cannot change the payout address, read secrets or move money out. Treat the shop as serious if it ran unpatched PHP while open to the internet or shows odd files, new admin users, unexplained orders or errors. If you cannot tell whether it was exposed, replace the key and secret and reconnect anyway.",
        related: &["stolen-payments", "api-key-leaked", "pause-payments"],
        source: "EBP guide: docs/IF_SOMETHING_LOOKS_WRONG.md, section 6",
    },
    Topic {
        id: "own-domain",
        title: "My own domain is not working",
        questions: &[
            "My domain isn't working",
            "My own address had a problem",
            "Where do I add the A record in Cloudflare?",
            "The check says not there yet or goes through Cloudflare's proxy",
            "My backup sslip.io address is being given up",
            "How do I go back to my backup address?",
        ],
        keywords: &[
            "domain", "own address", "own domain", "dns", "cloudflare", "a record",
            "aaaa", "sslip.io", "backup address", "padlock", "certificate",
            "not there yet", "proxy", "points somewhere else", "dns only",
            "pay.myshop.com", "use your own address", "go back",
        ],
        cause: "Your server started on a free sslip.io address. Using your own domain only works when the domain's DNS points at this server and the padlock certificate can be fetched. Until a check passes nothing changes, and the old address stays as a backup you can go back to with one tap.",
        steps: &[
            step(SERVER, "Open Settings → Use your own address and turn it on if it is off. Type the name you want (easiest: pay. in front of your shop's domain, for example pay.myshop.com)."),
            step(DNS, "Add one A record: Type A, Name is the first part of your name (pay, or @ for a bare domain), IPv4 address is the exact server address shown on the payment server page, Proxy status DNS only (orange cloud off), TTL Auto. Delete any AAAA (IPv6) record on that name that points somewhere else."),
            step(SERVER, "Back on the payment server page, press Check. Wait a few minutes and check again if it says Not there yet; a brand-new domain can take up to 24 hours."),
            step(SERVER, "When it says Ready, press Serve <your name> next to my current address and wait for the padlock certificate (usually under a minute). Then open the new https:// address followed by /admin in a new tab to check it."),
            step(SERVER, "Press Make <your name> my main address. If you use passkeys, first make sure you have your authenticator app or backup codes, because old passkeys only work on the old address."),
            step(SHOP, "Open WooCommerce → Settings → Payments → Bitcoin and change Server address to the new https:// address. Then on your payment server open Connect → Send a test notification to confirm the connection."),
            step(SERVER, "If a check later reports a problem, open Settings → Use your own address and press Go back to the backup address. The backup keeps working and you can try your own domain again later."),
        ],
        existing_action: Some("On your payment server: Settings → Use your own address → Check, Serve, Make it my main address; and Go back to the backup address, or Keep the backup a little longer when warned."),
        details: "Common check answers: 'Not there yet' means DNS is still spreading; 'Goes through Cloudflare's proxy' means turn the orange cloud off to DNS only; 'Points somewhere else' means fix the A record IPv4 address; an IPv6 (AAAA) record pointing elsewhere must be deleted; padlock failures often mean a CAA record must allow letsencrypt.org or ports 80 and 443 are blocked. After the new address works for 14 days it is watched; after 30 days a free sslip.io address is given up unless the shop still uses the old one, and you are warned 3 days before. Passkeys are tied to the address where they were created.",
        related: &["ports", "https-address", "api-key-leaked"],
        source: "EBP guide: docs/OWN_DOMAIN.md",
    },
    Topic {
        id: "https-address",
        title: "My address is not secure or only works on this computer",
        questions: &[
            "My address only works on this computer",
            "My address is not secure (no HTTPS)",
            "Home says my address is not secure",
            "Why do I need https?",
        ],
        keywords: &[
            "https", "not secure", "local only", "localhost", "only works on this computer",
            "encrypted connection", "padlock", "public address", "ssl",
        ],
        cause: "Customers and you must reach the shop over an encrypted https:// connection. An address like localhost or 127.0.0.1 only works on the server itself, and plain http:// can be read by others on the network.",
        steps: &[
            step(SERVER, "Open Home → Is everything OK? and read the yellow or red line about your address."),
            step(SERVER, "If you used the DigitalOcean setup, wait for the install to finish and open the https:// address shown in the console box. If you are still on localhost, this server is only for testing on your own computer and is not ready for real payments."),
            step(SERVER, "If your own domain is turned on, open Settings → Use your own address and run Check; fix the A record or turn off Cloudflare's orange proxy cloud."),
            step(SHOP, "On your WooCommerce site, open WooCommerce → Settings → Payments → Bitcoin and make sure Server address uses the same https:// address."),
        ],
        existing_action: Some("On your payment server: Settings → Use your own address → Check."),
        details: "The DigitalOcean install puts Caddy in front of EBP and fetches a Let's Encrypt certificate for the server's address. The app listens only on the server itself behind the proxy. If you use another host or reverse proxy, ports 80 and 443 must reach the proxy and it must pass the visitor's address through correctly. Never expose port 8080 directly around a proxy.",
        related: &["own-domain", "ports"],
        source: "EBP guides: docs/START_HERE.md and docs/OWN_DOMAIN.md",
    },
    Topic {
        id: "ports",
        title: "The page will not open. Is it a port or firewall problem?",
        questions: &[
            "The server is down or the page will not open",
            "Do I need to open ports 80 and 443?",
            "Is a firewall blocking my payment server?",
            "My domain check fails because of ports",
            "Why does my server not answer?",
        ],
        keywords: &[
            "ports", "port 80", "port 443", "firewall", "will not open", "server down",
            "page will not open", "timeout", "digitalocean firewall", "cannot reach",
            "restart", "console", "ebp-info",
        ],
        cause: "A server that does not open is usually still starting, restarting after setup or an update, or cut off by a firewall or DNS problem. A restart takes about a minute.",
        steps: &[
            step(BROWSER, "Wait two minutes and refresh the page. Setup and updates restart the payment server and can take about a minute."),
            step(HOST, "Open your server's Console on your hosting company's website and check that the server is powered on and finished starting."),
            step(HOST, "If you created a firewall for the server, allow incoming web traffic on ports 80 and 443 (http and https). Do not expose the app's internal port 8080 to the internet."),
            step(SERVER, "Once the admin page opens, look at Home → Is everything OK? for the exact problem in plain words. Then check your domain's A record if you use your own domain."),
            step(HOST, "If it still does not answer, restart the server from your hosting company's dashboard and check again after a minute."),
        ],
        existing_action: None,
        details: "Caddy needs ports 80 and 443 for the padlock certificate and to serve the admin page and checkout. A domain with Cloudflare's proxy on, or an AAAA record pointing at another machine, can fail even when the server is healthy. If the server's Console shows install still running after 30 minutes, the setup log explains why; ask for help with a doctor report once the page opens.",
        related: &["own-domain", "https-address", "forgot-password-lost-phone"],
        source: "EBP guides: docs/IF_SOMETHING_LOOKS_WRONG.md section 5, docs/START_HERE.md and docs/OWN_DOMAIN.md",
    },
    Topic {
        id: "payout-address",
        title: "Where does my money go? How do I change the payout address?",
        questions: &[
            "Change my payout address",
            "A payout address change is waiting",
            "How do I cancel a pending payout change?",
            "My payout address is not valid",
            "No payout address yet",
            "My payout address changed recently",
            "Payout address changes always wait 24 hours here",
        ],
        keywords: &[
            "payout", "payout address", "where your money goes", "withdrawal address",
            "change address", "pending payout", "cancel pending change", "safety delay",
            "24 hours", "invalid address", "wrong network", "payout changed",
            "did not change", "payout requested", "payout dropped",
        ],
        cause: "Payments collect in a small till wallet on your payment server and are sent automatically to the payout address you set. A change waits a safety delay (at least 24 hours on a real-money server, 24 hours by default) and needs your password so a stolen login cannot redirect money quickly.",
        steps: &[
            step(SERVER, "To set or change it: open Settings → Where your money goes, pick the kind of wallet (Ark wallet recommended: Noah on Android or Arké on iPhone), paste the address in a wallet you control, type your admin password and authenticator code if two-step is on, and press Save payout address."),
            step(SERVER, "To cancel a change you did not make or no longer want: open Settings → Where your money goes → Cancel the pending change. If you did not make the change, also open Settings → Change admin password and change your password right away."),
            step(SERVER, "After a change takes effect, check the yellow line on Home by opening Settings → Where your money goes and confirming the address is your own wallet."),
            step(SERVER, "If the address is refused as not valid, paste it again from your wallet's Receive screen for the matching network (Ark or regular Bitcoin); a typo or the wrong network stops transfers until fixed."),
        ],
        existing_action: Some("On your payment server: Settings → Where your money goes → Cancel the pending change (the existing button that cancels a waiting address change), or Save payout address."),
        details: "Payout address changes are protected by a server-side delay (EBP_PAYOUT_CHANGE_DELAY_SECS, default 24 hours). On a real-money server the delay is never shorter than 24 hours; a shorter server setting is ignored and Home shows a plain warning. On a test (play money) server the delay can be set to 0 for drills. An Ark address must belong to Second's Ark server on real money; a wrong-server address is refused. A valid address check cannot prove you control it. After a payout change takes effect, Home warns for 72 hours so you can check it.",
        related: &["large-balance", "withdrawal-failed", "stolen-payments"],
        source: "EBP guides: docs/IF_SOMETHING_LOOKS_WRONG.md, docs/START_HERE.md and docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "withdrawal-failed",
        title: "The last automatic withdrawal did not complete",
        questions: &[
            "The last automatic withdrawal did not complete",
            "An automatic withdrawal failed",
            "Why did my transfer to my wallet fail?",
            "My money did not arrive in my payout wallet",
        ],
        keywords: &[
            "withdrawal failed", "transfer failed", "automatic withdrawal", "sweep failed",
            "payout failed", "did not complete", "money not arrived", "transfer to wallet",
        ],
        cause: "The server tried to send your money to your payout address and the wallet could not complete it. Your funds are still in the wallet and the server tries again on the next cycle.",
        steps: &[
            step(SERVER, "Open Home → Is everything OK? and read the line again; it often clears by itself on the next transfer attempt."),
            step(SERVER, "Open Settings → Where your money goes and check that the payout address is valid and matches the wallet kind (Ark or regular Bitcoin)."),
            step(SERVER, "If the address is right and the warning stays, open Settings → Send my money now and press Move my money to my payout address now to try a transfer by hand."),
            step(SERVER, "Open Home → Recent transfers to your own wallet to see the latest status and any reason. Check your own payout wallet before trying again."),
        ],
        existing_action: Some("On your payment server: Settings → Send my money now → Move my money to my payout address now."),
        details: "Automatic transfers send the whole balance once it reaches the minimum. On-chain sends also wait until network fees are at or under the configured limit, and coins in an Ark renewal round are held back until the round finishes. A refused transfer says why and nothing is lost. A payout address that keeps failing stops adding a new failed line every five minutes, so the list stays short while Home keeps warning.",
        related: &["payout-address", "large-balance", "transfer-unknown"],
        source: "EBP guide: docs/KNOWN_ISSUES.md and Health wording",
    },
    Topic {
        id: "large-balance",
        title: "A large balance is sitting in the shop wallet",
        questions: &[
            "A large balance is sitting in the shop wallet",
            "Why is money not being sent to my wallet?",
            "How much should stay on the server?",
            "How do I send my money now?",
            "How do I change when my money is sent?",
        ],
        keywords: &[
            "large balance", "balance", "sitting", "too much money", "minimum",
            "when to send", "send my money now", "move my money", "hold", "limit",
            "100,000 sats", "keep a lot of money",
        ],
        cause: "The server keeps only a small till and normally sends the whole balance to your payout address automatically once it reaches the minimum. A large balance can mean the minimum is set high, the payout address is missing, or a transfer is waiting or failing. A big pile is costly to rescue if the Ark server ever stops working because emergency withdrawal fees are paid per coin.",
        steps: &[
            step(SERVER, "Open Settings → Where your money goes and make sure a payout address is set and valid."),
            step(SERVER, "Open Home → Recent transfers to your own wallet to see whether a transfer is waiting, renewing or failed."),
            step(SERVER, "To move the balance now, open Settings → Send my money now and press Move my money to my payout address now; confirm the dialog with Move it."),
            step(SERVER, "To send more often, open Settings → When to send my money, set a lower amount in sats (the floor is shown on that screen), type your admin password and press Save amount."),
            step(WALLET, "Use an Ark wallet app such as Noah on Android or Arké on iPhone with its Ark address as the payout address so money moves at small amounts; if you turned on emergency withdrawal, keep less on the server."),
        ],
        existing_action: Some("On your payment server: Settings → Send my money now → Move my money to my payout address now, or Settings → When to send my money → Save amount."),
        details: "The server sends the whole balance at once once the balance reaches the minimum (the hard floor is 1,500 sats for an Ark payout address and 50,000 sats for an on-chain address; you can raise it in Settings). An automatic on-chain send waits until fees are at or under 50 sats per vbyte. If you turned on the emergency withdrawal, at least 5,000 sats of regular Bitcoin is kept for its network fees and never swept. The warning above 100,000 sats is hidden while an automatic sweep is healthy and about to move the balance out.",
        related: &["payout-address", "emergency-fee-money", "withdrawal-failed"],
        source: "EBP guides: docs/KNOWN_ISSUES.md and Home check wording",
    },
    Topic {
        id: "wallet-not-answering",
        title: "Home says the wallet is not answering or cannot reach the payment network",
        questions: &[
            "My wallet is not answering",
            "Wallet cannot reach the payment network",
            "Wallet connection is unclear",
            "Home says my wallet is down",
            "Why can customers not pay right now?",
        ],
        keywords: &[
            "wallet", "not answering", "wallet down", "wallet unreachable",
            "payment network", "asp", "connected", "connection", "cannot receive",
            "receive payments", "offline", "restart",
        ],
        cause: "The payment server could not talk to its wallet service (barkd) or the wallet could not reach its Ark server (ASP). While it is down, new payments cannot be received or seen. This is often temporary, such as a restart or a short network outage.",
        steps: &[
            step(SERVER, "Open Home → Is everything OK? and refresh the page after a minute. Do not take new payments until the wallet line is green."),
            step(HOST, "If it stays red, restart the server from your hosting company's dashboard and wait about a minute, then check Home again."),
            step(SERVER, "If the wallet answers but says the payment network is unreachable, wait a few minutes and check again; the Ark server may be having a short outage."),
            step(SERVER, "If it is still red after a longer wait, open Settings → Backups → Get help: a report for whoever helps you, press Make the report, and send it to your helper without sharing any passwords, keys or recovery words."),
        ],
        existing_action: None,
        details: "barkd is the wallet daemon that runs next to the payment server on the same machine. The payment watcher reads the wallet's history every few seconds; if barkd is not answering, the server cannot see new Lightning or Ark payments and cannot send payouts. This check is about reachability, not funds: money already received stays in the wallet. Phone alerts also send a wallet_down message after about five minutes.",
        related: &["wrong-network-mode", "coins-renewal", "transfer-unknown"],
        source: "EBP guides: docs/IF_SOMETHING_LOOKS_WRONG.md and docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "wrong-network-mode",
        title: "This server is set to real money, but its wallet is play money (or the other way round)",
        questions: &[
            "This server is set to real money but its wallet is play money",
            "This server is set to play money but its wallet holds REAL bitcoin",
            "EBP_MODE does not match the wallet",
            "Why does Home say the money mode is wrong?",
        ],
        keywords: &[
            "real money", "play money", "mainnet", "signet", "network", "mode",
            "ebp_mode", "wrong network", "wallet is play money", "wallet holds real bitcoin",
        ],
        cause: "A wallet belongs to one Bitcoin network for good. This server's mode setting (real money or play money) does not match the network the wallet was created on, so real payments cannot work safely here. A wallet cannot be moved to the other network.",
        steps: &[
            step(SERVER, "Do not take payments while this line is red. Open Settings → Pause new payments and press Pause new payments."),
            step(SERVER, "If you are still setting up and have no money or orders on this server, start again with a fresh server in the right mode rather than changing settings on a live one."),
            step(SERVER, "If this server already holds real money or you are unsure, leave it paused and ask a helper before changing anything; never switch a real-money server to play money to make the line go away."),
        ],
        existing_action: Some("On your payment server: Settings → Pause new payments → Pause new payments."),
        details: "The server mode comes from EBP_MODE (live = real Bitcoin mainnet, test = play money on signet), fixed when the server is created. The wallet's network is reported by barkd. A live server with a signet wallet cannot receive real payments; a test server with a mainnet wallet would show play-money wording around real coins, so both directions are blocked with a red Home line until corrected. Wallets created for one network cannot be converted.",
        related: &["wallet-not-answering", "stolen-payments"],
        source: "EBP guide: docs/KNOWN_ISSUES.md and Home check wording",
    },
    Topic {
        id: "local-testing-switch",
        title: "Local-testing switch is on",
        questions: &[
            "Local-testing switch is on",
            "What does EBP_WEBHOOK_ALLOW_PRIVATE mean?",
            "Home says shop addresses may point at my own network",
        ],
        keywords: &[
            "local testing", "local-testing", "private targets", "ebp_webhook_allow_private",
            "allow private", "own network", "localhost webhook", "testing switch",
        ],
        cause: "A server setting (EBP_WEBHOOK_ALLOW_PRIVATE) lets your shop's notification address and phone-alert address point at your own private network. That is only for testing on your own computer; on a real shop it could let this server be aimed at its own network.",
        steps: &[
            step(HOST, "On a real shop, remove the local-testing switch (EBP_WEBHOOK_ALLOW_PRIVATE) from this server's configuration and restart the server."),
            step(SERVER, "If you did not set it and cannot change the server configuration yourself, ask your hosting provider or helper to remove it and restart the server."),
            step(SERVER, "After the restart, sign in to the admin page and check Home → Is everything OK?; the yellow line should be gone."),
        ],
        existing_action: None,
        details: "With the switch off, saving a webhook address refuses plainly local addresses, and when connecting, a website name must resolve to a public address. Only set it when running the shop and payment server together on a private test network. This warning is explanation-only because there is no safe one-click toggle: turning private targets off remotely while a test setup still needs them could break the only connection.",
        related: &["shop-not-connected", "ports"],
        source: "EBP guide: docs/KNOWN_ISSUES.md and Home check wording",
    },
    Topic {
        id: "bitcoin-price",
        title: "Home says the Bitcoin price is missing or out of date",
        questions: &[
            "Bitcoin price not available yet",
            "Bitcoin price is out of date",
            "Bitcoin price is more than a day old",
            "Why are dollar amounts hidden?",
        ],
        keywords: &[
            "bitcoin price", "price", "dollars", "fiat", "out of date", "not available",
            "old price", "exchange rate", "priced in dollars", "order priced in currency",
        ],
        cause: "The server looks up the Bitcoin price from five public websites every ten minutes and keeps the last good answer. It uses that price to show dollar amounts next to sats and to turn a shop order priced in a currency into sats. Payments priced in sats keep working without it.",
        steps: &[
            step(SERVER, "If it says not available yet, wait a minute after the server starts or refresh; it is normal for the first minute."),
            step(SERVER, "If it stays out of date for over an hour, the last price is still used and it clears on its own when a lookup works again. If it reaches more than a day old or stays missing, check that your server can reach the internet."),
            step(HOST, "Check your hosting company's status page for an outage, then restart the server from your hosting company's dashboard and wait about a minute."),
            step(SERVER, "Open Home again and check whether the price line is gone. Orders priced in sats are not affected while you wait."),
        ],
        existing_action: Some("On your payment server: Home → Is everything OK? (refresh after a minute)."),
        details: "Sources are mempool.space, blockchain.info, Kraken, Coinbase and Bull Bitcoin. A price is only set from nothing when at least two sources agree within 5%; all of them failing keeps the last price for up to a day, after which dollar amounts are hidden and newly created orders priced in a currency are refused. Orders can be priced in USD, EUR, GBP, CHF, CAD, AUD or JPY only.",
        related: &["ports", "wallet-not-answering"],
        source: "EBP guides: docs/IF_SOMETHING_LOOKS_WRONG.md section 8 and docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "coins-renewal",
        title: "Some coins are due for renewal, or renewing is not working",
        questions: &[
            "Some coins are due for renewal",
            "Renewing your coins is not working",
            "Some coins are close to expiring",
            "What are Ark coin renewals?",
        ],
        keywords: &[
            "coins", "renew", "renewal", "renewing", "expiry", "expire", "expiring",
            "ark coins", "coins due", "refresh", "round",
        ],
        cause: "Ark coins have a limited lifetime and must be renewed (refreshed) before they expire. The wallet renews them automatically, usually in the next Ark round. If renewals keep failing, your money is safe for now, but coins that are never renewed eventually expire.",
        steps: &[
            step(SERVER, "Open Home → Is everything OK? and check whether the top wallet line is green. If the wallet is not connected, fix that first."),
            step(SERVER, "If the wallet is connected, wait about ten minutes and refresh Home. Rounds can be slow and the line clears by itself after a successful renewal."),
            step(HOST, "If it is still there after a longer wait, restart the server from your hosting company's dashboard and check again after a minute."),
            step(SERVER, "If the line turns red because coins are due and renewals are still failing, open Settings → Send my money now and move your money to your own payout address now rather than waiting."),
        ],
        existing_action: Some("On your payment server: Settings → Send my money now → Move my money to my payout address now (if coins are due and the warning is red)."),
        details: "With barkd 0.9.1+ the wallet schedules delegated refreshes for coins and renews them in hourly Ark rounds on mainnet; a renewal can show as requested for up to about an hour. Very small remainders below 330 sats cannot be renewed quietly. Phone alerts warn under 12 hours when no active or scheduled round covers a coin, or under 4 hours unless a round is actively locking. You can always reach the money with your 12 recovery words even if the Ark server disappears; see emergency withdrawal.",
        related: &["wallet-not-answering", "emergency-withdrawal", "large-balance"],
        source: "EBP guides: docs/IF_SOMETHING_LOOKS_WRONG.md section 7 and docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "emergency-withdrawal",
        title: "Emergency withdrawal: taking money out without the Ark server",
        questions: &[
            "My emergency withdrawal is ready to claim",
            "Emergency withdrawal in progress",
            "How do I start an emergency withdrawal?",
            "The Ark server is gone or refuses to help",
            "How do I stop an emergency withdrawal?",
        ],
        keywords: &[
            "emergency", "withdrawal", "exit", "claim", "send to my address",
            "ark server gone", "without ark", "last resort", "in progress",
            "claimable", "stop", "start emergency withdrawal",
        ],
        cause: "You always hold the keys, so you can take money on the server out without the Ark server. It is a slow last resort: it takes several regular Bitcoin transactions, network fees, and at least a day. If the Ark server is working, use Move my money to my payout address now instead because it is cheaper and faster.",
        steps: &[
            step(SERVER, "Open Settings → Emergency: withdraw without the Ark server. If it is turned off, turn it on first: it asks for your password and authenticator code, and keeps at least 5,000 sats of regular Bitcoin aside for network fees. Two-step sign-in must be on."),
            step(SERVER, "Open Start an emergency withdrawal, type a regular Bitcoin (on-chain) address from a wallet outside this server, type your admin password and authenticator code, tick the understanding box and press Start the emergency withdrawal."),
            step(SERVER, "Leave the server on. When it says the withdrawal is ready to claim, press Send to my address; nothing moves until you do."),
            step(SERVER, "If you did not start a withdrawal, press Stop right away and change your admin password."),
            step(SERVER, "While it is in progress, open Settings → Download a backup and save a fresh file: the backup carries the in-progress withdrawal, the 12 words do not."),
        ],
        existing_action: Some("On your payment server: Settings → Emergency: withdraw without the Ark server → Start an emergency withdrawal, Send to my address (to claim), or Stop."),
        details: "Starting refuses unless there are at least 50,000 sats on the server, fees are worth it (at least twice the fees), a fee deposit is confirmed, and password plus code are given. While it is on, the server keeps a floor of 5,000 sats of regular Bitcoin for fees and never sweeps it; Ark money still sweeps normally, so usually little remains to withdraw. It waits about a day before the claim. A running withdrawal pauses normal transfers and renewals. Skipping the old server's wallet database and spending exited coins from the 12 words alone is still untested on real money.",
        related: &["emergency-fee-money", "recovery-words-seen", "coins-renewal"],
        source: "EBP guides: docs/IF_SOMETHING_LOOKS_WRONG.md section 9 and docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "emergency-fee-money",
        title: "Emergency fee money is below what this server keeps",
        questions: &[
            "Emergency fee money is below what this server keeps",
            "How do I add fee money for emergency withdrawal?",
            "How do I take back extra fee money?",
            "Why is regular Bitcoin kept on the server?",
        ],
        keywords: &[
            "emergency fee money", "fee money", "reserve", "regular bitcoin", "5,000 sats",
            "below floor", "get the address", "take back extra fee", "leftover",
            "emergency withdrawal off",
        ],
        cause: "You turned on the emergency withdrawal. It pays its network fees from regular Bitcoin held on the server, and the server keeps at least 5,000 sats there (5,000 to 10,000 is recommended in case fees rise) and never sweeps it. This warning means less than that floor is confirmed on the server.",
        steps: &[
            step(SERVER, "Open Settings → Emergency: withdraw without the Ark server. It shows how much fee money is on the server and how much is still to send."),
            step(WALLET, "If it shows an address and asks you to send fee money, send at least the shortfall in regular Bitcoin from any Bitcoin wallet or exchange to that address, then wait for 1 confirmation."),
            step(SERVER, "If you no longer want the emergency withdrawal, open Settings → Emergency → Turn the emergency withdrawal off. That stops keeping the floor and lets you take the fee money back; it cannot be turned off while a withdrawal is running."),
            step(SERVER, "To return fee money while it is on, open the 'Take back extra fee money' fold under Emergency and press Send back what is above 5,000 sats to the address you type."),
        ],
        existing_action: Some("On your payment server: Settings → Emergency: withdraw without the Ark server → Turn on / where things stand / Take back extra fee money / Turn the emergency withdrawal off."),
        details: "This check appears only when emergency withdrawal is available and turned on. The floor is 5,000 sats of regular Bitcoin and is never swept while the feature is on; automatic withdrawals never touch it. When a withdrawal runs, it takes out everything on the server including fee money above what the transactions need, and the final claim fee comes out of the withdrawn money. Turning it off sends everything on to your payout address as usual.",
        related: &["emergency-withdrawal", "large-balance"],
        source: "EBP guides: docs/IF_SOMETHING_LOOKS_WRONG.md section 9 and Health check wording",
    },
    Topic {
        id: "payments-needing-you",
        title: "A payment needs your attention (Alerts)",
        questions: &[
            "A payment needs your attention",
            "Payments that need you",
            "Money arrived that did not match an order",
            "A closed invoice received money",
            "An invoice was paid late",
            "How do I mark a payment as handled?",
        ],
        keywords: &[
            "alerts", "payment needs you", "unmatched", "late payment", "did not match",
            "mark as handled", "money from elsewhere", "paid late", "overpaid",
            "part payment", "after it expired", "invoice paid late", "closed invoice",
            "past handled payments",
        ],
        cause: "Money reached your wallet but could not be matched to an open order or invoice automatically, for example it arrived after the order expired, a customer paid twice, or someone sent money directly to the server's address. The money is in your wallet and is listed under Alerts so nothing is lost.",
        steps: &[
            step(SERVER, "Open the Alerts tab and read each card's reason and amount in sats."),
            step(SERVER, "Compare it with your WooCommerce orders or Invoices. Decide whether to fulfill the order by hand or refund the customer; EBP has no automatic refunds."),
            step(SERVER, "Once you have sorted it out, press Mark as handled on that card. Handled items tuck neatly into the collapsed Past handled payments section so Alerts stays tidy while keeping your records."),
            step(WALLET, "If the shop and server disagree, trust your own wallet: if the money arrived there, handle the order by hand."),
        ],
        existing_action: Some("On your payment server: Alerts → Mark as handled."),
        details: "A full late payment that arrives within 3 hours of an expired invoice still completes it automatically; later or partial payments are listed for you. Money arrived by regular Bitcoin cannot be counted toward an order and appears under Alerts so you can refund or handle it. Fee money for the emergency withdrawal is named as such and needs nothing from you. An invoice paid after its 24 hours is shown on the invoice too, with the money in your wallet.",
        related: &["test-order-on-hold", "invoices", "checkout-banner"],
        source: "EBP guides: docs/IF_SOMETHING_LOOKS_WRONG.md section 4 and docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "shop-not-connected",
        title: "Your shop is not connected or payment notices are failing",
        questions: &[
            "Your shop is not connected yet",
            "Shop notification failed",
            "How do I connect my WooCommerce shop?",
            "How do I send a test notification?",
            "How do I resend a failed shop notification?",
        ],
        keywords: &[
            "shop not connected", "webhook", "notification failed", "connect tab",
            "send test notification", "resend", "webhook address", "shop connection",
            "notifications failing", "failed notice", "payment notifications",
        ],
        cause: "The payment server tells your WooCommerce site about payments by calling your shop's notification (webhook) address. Until that address and signing secret are saved correctly, orders are not marked paid automatically. Failed notices stay in a queue and can be resent by hand.",
        steps: &[
            step(SHOP, "Open WooCommerce → Settings → Payments → Bitcoin and copy the address shown under Your shop's notification address. It ends in ?wc-api=ebp_bitcoin."),
            step(SERVER, "Open Connect → Connect your WooCommerce shop → 3. Payment notifications to your shop, paste that exact address into Your shop's webhook address and press Save address. Copy the signing secret shown once."),
            step(SHOP, "Paste the signing secret into the Signing secret box in the plugin settings, tick Enable and press Save changes. Then on your payment server open Connect → Connect your WooCommerce shop → 4. Test it and press Send a test notification."),
            step(SERVER, "If a notice failed, open Notification log on the Connect tab and press Resend next to the failed notice, then place a small test order on your WooCommerce site."),
        ],
        existing_action: Some("On your payment server: Connect → Save address, New signing secret, Send a test notification, and Resend in the Notification log."),
        details: "Notices go out from a durable queue; one that still fails after 6 attempts stays in the log with a Resend button. The notification address must be the plugin's exact address; a shop home page gets an OK web page back and marks nothing paid. When saving a webhook address the server checks that it is public, and when connecting a website name must resolve to a public address. The API key and signing secret are separate from the webhook address; rotate both from the Connect tab if they may have leaked.",
        related: &["test-order-on-hold", "custom-webhooks", "api-key-leaked", "woocommerce-plugin"],
        source: "EBP guides: docs/WOOCOMMERCE.md, docs/IF_SOMETHING_LOOKS_WRONG.md section 4 and docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "custom-webhooks",
        title: "Custom payment notifications are failing",
        questions: &[
            "Custom notification failed",
            "How do I connect Zapier, Make, or my own tool?",
            "How do I test or pause a custom notification?",
            "Why did my custom notification fail?",
        ],
        keywords: &[
            "custom notification", "custom notifications", "zapier", "make", "n8n",
            "paid notifications for your own tools", "pay_link.paid", "pause", "resume",
            "notification log", "resend", "own tools",
        ],
        cause: "When a customer pays a Pay Page or invoice, EBP can send a signed HTTPS payment notice to your own automation tools (such as Zapier, Make, or your own server). A failure means that receiving address rejected the notice, answered with an ordinary web page instead of a receiver, or could not be reached.",
        steps: &[
            step(SERVER, "Open Connect → Paid notifications for your own tools and check the saved HTTPS address for that tool."),
            step(SERVER, "Open Notification log on the Connect tab to read the exact failure reason (such as HTTP 404, timeout, or an HTML page answer)."),
            step(SERVER, "If your receiver's address or secret changed, update the secret in your tool (or press New secret on the Connect tab) and press Test next to that entry."),
            step(SERVER, "Once the test succeeds, press Resend next to any failed notice in the Notification log, or press Pause if you want notices held while your tool is down."),
        ],
        existing_action: Some("On your payment server: Connect → Paid notifications for your own tools and Resend on the Notification log."),
        details: "Custom notifications require an https:// address, are signed with HMAC-SHA256 using that entry's own secret, and never send your passwords or keys. Permanent 4xx rejections (other than 401, 403, 408 and 429) stop right away instead of retrying for hours. Deleting a broken entry clears its pending queue and clears the Home warning.",
        related: &["rich-pay-pages", "shop-not-connected", "connections-privacy", "api-key-leaked"],
        source: "EBP guides: docs/dev/TECHNICAL.md and docs/dev/THREAT_MODEL.md",
    },
    Topic {
        id: "test-order-on-hold",
        title: "A customer paid, but the WooCommerce order is still On hold",
        questions: &[
            "A customer paid but the order did not update",
            "My test order stays On hold",
            "WooCommerce order still on hold after payment",
            "The notification did not reach my shop",
            "Where do I see what happened to a payment notice?",
        ],
        keywords: &[
            "order on hold", "stays on hold", "did not update", "order not paid",
            "customer paid", "test order", "woocommerce order", "ebp-bitcoin log",
            "woocommerce status logs", "notification did not reach", "order notes",
        ],
        cause: "If your payment server shows Paid but your WooCommerce order stays On hold with no note, the payment notice probably did not reach the plugin. The payment is not lost: the money is on your payment server and the order only needs the payment-received notice to reach your shop. The usual cause is a notification address or signing secret copied wrongly.",
        steps: &[
            step(SERVER, "Open Connect → Connect your WooCommerce shop → 3. Payment notifications to your shop. Your shop's webhook address must exactly match the address shown in the plugin on your WooCommerce site under Your shop's notification address, ending in ?wc-api=ebp_bitcoin. Copy it again from the plugin, paste it into the payment server, and press Save address."),
            step(SHOP, "Open WooCommerce → Settings → Payments → Bitcoin. If you made a new signing secret, paste the new one here and press Save changes."),
            step(SHOP, "Open WooCommerce → Status → Logs and open the ebp-bitcoin log for that day to see what happened to each notice."),
            step(SERVER, "Open Connect → Connect your WooCommerce shop → 4. Test it and press Send a test notification, then open Notification log on the Connect tab and press Resend next to any failed notice."),
            step(WALLET, "If the shop and payment server still disagree, trust your own wallet: if the money arrived there, mark the order paid by hand in WooCommerce."),
        ],
        existing_action: Some("On your payment server: Connect → Save address, Send a test notification, and Resend on the Notification log. On your WooCommerce site: WooCommerce → Status → Logs."),
        details: "Check the order's notes in WooCommerce too: notes say when a payment arrived late or for a different amount, in which case the order is left for you to decide. A payment that arrived after the invoice expired also shows on your payment server under Alerts with its amount. The plugin logs are named ebp-bitcoin; remove any secrets before sharing logs.",
        related: &["shop-not-connected", "api-key-leaked", "payments-needing-you"],
        source: "EBP guides: docs/IF_SOMETHING_LOOKS_WRONG.md section 4 and docs/WOOCOMMERCE.md",
    },
    Topic {
        id: "woocommerce-plugin",
        title: "Your WooCommerce plugin is older than your payment server",
        questions: &[
            "Your WooCommerce plugin is older than your payment server",
            "How do I update the WooCommerce plugin?",
            "Where do I download ebp-bitcoin-woocommerce.zip?",
        ],
        keywords: &[
            "plugin", "woocommerce plugin", "older plugin", "update plugin",
            "ebp-bitcoin-woocommerce.zip", "upload plugin", "replace current",
            "plugin version", "versions",
        ],
        cause: "Your shop is using an older version of the EBP WooCommerce plugin than this payment server. Payments keep working, but this server's newer fixes and features need the matching plugin. Updating takes about two minutes and keeps your settings.",
        steps: &[
            step(SERVER, "Open Home and read the plugin line. On your payment server, download ebp-bitcoin-woocommerce.zip from the project's GitHub Releases page: open the top release and look under Assets."),
            step(SHOP, "Open Plugins → Add New Plugin → Upload Plugin, choose that zip file and press Install Now."),
            step(SHOP, "When WordPress says the plugin is already installed, choose Replace current with uploaded. Your settings are kept."),
            step(SHOP, "Open WooCommerce → Settings → Payments → Bitcoin and press Save changes; look for the green connected message."),
            step(SERVER, "The warning clears on Home the next time your shop talks to this server; placing a small test order does it."),
        ],
        existing_action: Some("On your WooCommerce site: Plugins → Add New Plugin → Upload Plugin → Replace current with uploaded."),
        details: "The server learns the plugin version from the last shop request. An older plugin from before version reporting appears as older; if this server has never seen a plugin request, no line is shown. Install the plugin zip attached to the same release as your payment server so the two match. After updating, keep your API key and signing secret; they are unchanged.",
        related: &["shop-not-connected", "update"],
        source: "EBP check wording and docs/WOOCOMMERCE.md",
    },
    Topic {
        id: "transfer-unknown",
        title: "A transfer may or may not have gone out",
        questions: &[
            "A transfer may or may not have gone out",
            "Did my transfer arrive?",
            "Home asks It arrived or It did not arrive",
            "A payout transfer was interrupted",
        ],
        keywords: &[
            "transfer unknown", "may or may not", "interrupted", "unclear transfer",
            "it arrived", "it did not arrive", "payout wallet", "did not hear back",
            "send again", "duplicate payout",
        ],
        cause: "A transfer to your payout address was interrupted before the server heard back (for example a timeout, dropped connection or restart in the middle), so it cannot tell whether the money left. No more transfers are made until this is cleared; your money is safe either way.",
        steps: &[
            step(WALLET, "Open your own payout wallet and check whether that transfer arrived. Compare the amount with the latest transfer line under Recent transfers on Home."),
            step(SERVER, "On Home, find the red line and press It arrived if the money is in your payout wallet, or It did not arrive if it is not."),
            step(SERVER, "Confirm the dialog. If you choose It did not arrive, the server sends it again with the next transfer, so be sure: if it had arrived, it would be sent twice."),
        ],
        existing_action: Some("On your payment server: Home → It arrived / It did not arrive (the existing confirm-first buttons on the red line)."),
        details: "Before every transfer the server writes it down. When the answer never comes back, it first tries to settle the outcome from the wallet's history; if that is not clear it shows the red line and sends one phone alert. The buttons resolve that recorded transfer; they do not send a new payout immediately. 'Send my money now' is also refused until this is cleared so a transfer is never repeated by mistake.",
        related: &["withdrawal-failed", "wallet-not-answering", "payment-not-saved"],
        source: "EBP guides: docs/KNOWN_ISSUES.md and Home check wording",
    },
    Topic {
        id: "payment-not-saved",
        title: "A payment could not be saved yet",
        questions: &[
            "A payment could not be saved yet",
            "The wallet shows a payment but the server could not write it down",
            "Why is my order not marked paid even though the wallet shows money?",
        ],
        keywords: &[
            "payment not saved", "could not be saved", "payment could not", "wallet shows payment",
            "write down", "database", "not saved yet", "order not marked paid",
        ],
        cause: "The wallet shows a payment that your payment server has not been able to write down yet. The money is safe in your wallet and the server tries again every few seconds, so this usually clears by itself. The order is not marked paid until the payment is saved.",
        steps: &[
            step(SERVER, "Open Home → Is everything OK? and wait a minute, then refresh. It usually clears by itself."),
            step(HOST, "If it stays for more than a few minutes, restart the server from your hosting company's dashboard and wait about a minute."),
            step(SERVER, "Open Home again. If the line is still there, open Settings → Backups → Get help: a report for whoever helps you, make the report and send it to your helper."),
            step(SERVER, "Do not ask the customer to pay again; the money is already in the wallet and the server keeps trying to save it."),
        ],
        existing_action: None,
        details: "If a payment can never be counted toward its order, it appears under Alerts as could not be recorded so the owner can handle it by hand. The server retries writing the wallet payment on a timer; a database lock or temporary disk problem can delay it, while the wallet history remains the only source that credits payments. Phone alerts send one notice after about five minutes if it stays stuck.",
        related: &["wallet-not-answering", "transfer-unknown", "payments-needing-you"],
        source: "EBP guides: docs/KNOWN_ISSUES.md and Home check wording",
    },
    Topic {
        id: "wallet-update-needed",
        title: "Your wallet software needs an update",
        questions: &[
            "Your wallet software needs an update",
            "The Ark server will not take sends from this old wallet",
            "Automatic transfers are paused because the wallet is old",
            "How do I install the wallet update?",
        ],
        keywords: &[
            "wallet update", "wallet software", "old wallet", "update needed",
            "ark server", "sends paused", "transfers paused", "update now",
        ],
        cause: "The Ark server will not take sends from this old wallet software, so automatic transfers to your payout address are paused. Your money is safe and you can still receive payments. Installing the available update usually fixes it; if no update is offered yet, one is on its way and transfers resume by themselves after the update.",
        steps: &[
            step(SERVER, "Open Home and look at the Update card. Press Start update and follow the two confirmations (fresh backup, recovery words, password and code) to install the offered update."),
            step(SERVER, "If no update is offered yet, wait: the update is on its way and transfers resume by themselves after it is installed. Nothing else needs doing."),
            step(SERVER, "After updating, refresh Home and check that the wallet line is green and the wallet-update warning is gone."),
        ],
        existing_action: Some("On your payment server: Home → Update card → Start update, then Update now."),
        details: "This warning comes from the wallet daemon reporting that the Ark server refused a send because the wallet software is too old. New payments can still be received and coins are safe in the wallet while automatic sweeps are paused. The update card updates the whole server, including the managed wallet daemon; the signed image is for x86-64 servers.",
        related: &["update", "withdrawal-failed"],
        source: "EBP check wording and docs/UPGRADING.md",
    },
    Topic {
        id: "phone-alerts",
        title: "How do I set up phone alerts?",
        questions: &[
            "How do I turn on phone alerts?",
            "How do I connect my phone to alerts?",
            "My phone is not getting alerts",
            "What does the weekly summary include?",
            "How do I stop phone alerts?",
        ],
        keywords: &[
            "phone alerts", "alerts", "ntfy", "topic name", "send test alert",
            "show topic name", "weekly summary", "milestone", "notifications",
            "turn phone alerts off", "alert settings",
        ],
        cause: "Phone alerts send a short message to your phone when something needs you (for example the wallet is unreachable, a payment cannot be matched, or a withdrawal fails). Messages never contain amounts or addresses. They are free and use the ntfy app on your phone.",
        steps: &[
            step(SERVER, "Open Alerts → Phone alerts. If it is off, press Turn phone alerts on. Then open Connect your phone and test it."),
            step(PHONE, "Install the free ntfy app from the App Store or Google Play, open it and tap +."),
            step(SERVER, "On the Connect your phone and test it fold, press Show topic name and Copy, then paste or type that topic name into the ntfy app on your phone. Keep it private: anyone who knows it could read your alerts."),
            step(SERVER, "Press Send a test alert and wait a few seconds for it to arrive on your phone. Choose whether you hear about payments once a day (recommended), every payment, or not at all."),
            step(SERVER, "To stop them, press Turn phone alerts off on the Alerts tab; when two-step sign-in is on it asks for your authenticator code."),
        ],
        existing_action: Some("On your payment server: Alerts → Phone alerts → Turn phone alerts on / Connect your phone and test it → Show topic name / Send a test alert / Turn phone alerts off."),
        details: "Alerts are sent through ntfy (a free app; default server ntfy.sh) using a long random topic name shown only to the signed-in admin. The weekly summary is on by default and arrives Monday afternoon UTC with counts only. A milestone alert celebrates a new total of received payments and sends no amounts. Alerts depend on the payment server, so they cannot warn you if the server itself is replaced; that is what your own wallet check and the shop-side warning are for. Phone-alert addresses that point at your own network require the local-testing switch.",
        related: &["rich-pay-pages", "test-order-on-hold", "two-step-sign-in", "local-testing-switch"],
        source: "EBP guides: docs/KNOWN_ISSUES.md and dashboard alert wording",
    },
    Topic {
        id: "two-step-sign-in",
        title: "How do I turn on two-step sign-in and passkeys?",
        questions: &[
            "How do I turn on two-step sign-in?",
            "What is two-step sign-in or 2FA?",
            "How do I add a passkey?",
            "Where are my backup codes?",
        ],
        keywords: &[
            "two-step", "2fa", "two-step sign-in", "authenticator", "passkey", "passkeys",
            "backup codes", "recovery codes", "6-digit code", "second lock", "security",
        ],
        cause: "Two-step sign-in adds a second lock besides your admin password: a 6-digit code from an authenticator app on your phone, or a passkey you approve with a tap or fingerprint. Someone who learns your password still cannot sign in or change where your money goes.",
        steps: &[
            step(SERVER, "Open Settings → Two-step sign-in (2FA) and press Turn on two-step sign-in."),
            step(PHONE, "Scan the QR picture with an authenticator app (Google Authenticator, Microsoft Authenticator, Authy or 1Password), or type the shown key, then type the 6-digit code into the payment server page and confirm."),
            step(COMPUTER, "Save the 10 backup codes shown somewhere safe and off this server. Each works once if you lose your phone."),
            step(SERVER, "To add a passkey, in Settings → Two-step sign-in (2FA) press Add a passkey and approve it with your password manager, phone or security key. By default passkeys work together with your password; once you have a passkey you can also turn on Passkey-only sign-in & approvals right below it to sign in and approve actions with just your passkey (fingerprint, face or PIN) while keeping your password and app code as a fallback."),
            step(SERVER, "Protected actions such as changing the payout address, changing the password or downloading a backup then ask for a code or passkey approval too (downloading an encrypted backup still asks for your password to lock the file), and a code can be used for only one action."),
        ],
        existing_action: Some("On your payment server: Settings → Two-step sign-in (2FA) → Turn on two-step sign-in / add a passkey."),
        details: "Two-step sign-in is TOTP (time-based one-time codes) plus optional passkeys (WebAuthn); backup codes cover both. Optional Passkey-only mode lets a user-verified passkey (UV required) sign in and approve protected actions without re-typing the password, while password + app code remain available as a fallback and encrypted backup downloads still need the password to lock the file. After restoring a backup file, two-step sign-in comes back off on purpose and should be turned on again in Settings. Passkeys are tied to the web address where they were created, so after moving to your own domain sign in with your password and app code there, then add a new passkey. Three wrong codes pause tries for 10 minutes, then an hour, then 6 hours; a quiet day resets that.",
        related: &["forgot-password-lost-phone", "own-domain", "backup"],
        source: "EBP guides: docs/START_HERE.md, docs/RECIPE_BACKUP.md and docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "checkout-banner",
        title: "The checkout shows a warning banner (TEST MODE or REAL MONEY)",
        questions: &[
            "The checkout shows a red banner",
            "What does TEST MODE: play money mean?",
            "What does REAL MONEY. Experimental mean?",
            "My customer sees a banner on the payment page",
        ],
        keywords: &[
            "checkout", "red banner", "banner", "test mode", "play money", "signet",
            "real money", "experimental", "payment page", "warning banner",
            "nothing here is real", "keep amounts small",
        ],
        cause: "Every checkout page shows which kind of money this server uses so nobody is confused. 'TEST MODE: play money (signet). Nothing here is real.' means the server was set up with play coins. 'REAL MONEY. Experimental: keep amounts small.' means the server is on Bitcoin mainnet, which is still experimental. The banner is expected and protects customers from thinking play money is real.",
        steps: &[
            step(SERVER, "Open Home and look at the banner at the top: TEST MODE means play money, REAL MONEY means live Bitcoin. The checkout uses the same mode as the server."),
            step(SERVER, "If customers should be using real money, make sure Mainnet: real bitcoin (experimental) was chosen during setup (the default on fresh installs); a play-money wallet cannot be turned into a real-money wallet later."),
            step(SERVER, "If you want a different look on the payment page, open Settings → Your checkout's look to add a logo and colour; the money-mode banner stays because it is a safety notice."),
            step(SHOP, "If a customer paid but the page stayed waiting, check the payment on your payment server's Payments tab and the order notes on your WooCommerce site before asking them to pay again."),
        ],
        existing_action: None,
        details: "Fresh installs default to mainnet (real bitcoin, experimental — keep amounts small) with a permanent-choice warning and confirmation box during setup, and you can switch to signet (play money) on that screen to practise for free. Test mode runs the same code as live mode with worthless signet coins. The checkout page accepts Lightning (BOLT 11) by default and Ark when chosen; it takes no regular on-chain Bitcoin payments.",
        related: &["wrong-network-mode", "test-order-on-hold", "payments-needing-you"],
        source: "EBP guides: docs/START_HERE.md and docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "invoices",
        title: "Invoices and Pay Pages",
        questions: &[
            "How do I make an invoice?",
            "An invoice was paid",
            "How do I turn on Invoices or Pay Pages?",
            "Where are my invoices?",
            "How long does an invoice stay payable?",
        ],
        keywords: &[
            "invoice", "invoices", "pay page", "pay pages", "invoice paid", "invoice paid late",
            "make an invoice", "pay links", "tip page", "donation page", "24 hours",
        ],
        cause: "Invoices and Pay Pages are optional features that let you take Bitcoin payments outside your WooCommerce shop and share them by link, website button, email or chat. Both switches live on the Get Paid tab at the bottom of your payment server.",
        steps: &[
            step(SERVER, "Open the Get Paid tab at the bottom of the admin page and turn on Invoices or Pay Pages."),
            step(SERVER, "Under Invoices, enter the amount and what it is for (optional), and press Make the invoice. You can copy the text or save the picture to send to your customer."),
            step(SERVER, "For a shareable page, turn on Pay Pages, press + New pay page, choose a template, fill in the details and save it."),
            step(SERVER, "To put a Pay Page link or button on your website (Carrd, WordPress, Squarespace, Ghost, Substack, Wix, or plain HTML), press Copy link or Website button on any active Pay Page. Open the related guide below for step-by-step instructions for each website builder."),
            step(SERVER, "After a customer finishes paying on the checkout page, a View / save receipt button gives them a private, printable receipt link (no buyer account or email needed)."),
            step(SERVER, "To notify your own tool (Zapier, n8n, Make, or a custom script) whenever a Pay Page is paid, open Connect → Paid notifications for your own tools and add a webhook address."),
            step(SERVER, "An invoice can be paid for 24 hours, with Lightning or Ark. If a customer pays late, the money still reaches your wallet and shows under Alerts and on the invoice; open Alerts to mark it handled."),
            step(WALLET, "Be careful how you send an invoice: email and chat can be read or changed on the way. The page recommends an encrypted service such as Signal or Proton Mail."),
        ],
        existing_action: Some("On your payment server: Get Paid → Invoices / Pay Pages; Alerts → Mark as handled for a late payment."),
        details: "Invoices are payable for 24 hours by Lightning or Ark; a full payment that covers the whole amount within 3 hours after the deadline still counts and shows Paid. Later or partial payments after the deadline are not counted automatically and are listed under Alerts. A payment to a cancelled or already-paid invoice is listed too. EBP cannot protect the message you send the invoice in. Invoices and Pay Pages are off until switched on in Get Paid.",
        related: &["rich-pay-pages", "website-button", "custom-webhooks", "payments-needing-you", "phone-alerts"],
        source: "EBP guide: docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "website-button",
        title: "How do I add a Pay Page link or Bitcoin button to my website?",
        questions: &[
            "How do I put a Pay with Bitcoin button on my website?",
            "How do I add a Bitcoin button to Carrd?",
            "How do I embed an HTML button on WordPress, Squarespace, Ghost, Wix, or Substack?",
            "Do I need a paid website plan or JavaScript for a Pay Page button?",
            "Does a regular button link still trigger custom webhooks?",
        ],
        keywords: &[
            "website button", "html button", "embed", "embed.js", "panel embed", "carrd",
            "wordpress", "squarespace", "ghost", "substack", "wix", "linktree",
            "pay page link", "copy link", "copy html button", "copy markdown",
            "put a button", "add button", "button on my website",
        ],
        cause: "You have two easy ways to put a Pay Page on any website. The simplest way (works on every website, including free plans, with zero code) is to press Copy link and paste that address into your website builder's normal Button or link. If you want EBP's styled brand button — or the optional confirmation panel — press Website button and paste the HTML snippet. Both ways open the same Pay Page, give buyers a printable receipt, and still fire your custom webhooks (pay_link.paid) from your payment server.",
        steps: &[
            step(SERVER, "Open Get Paid, make sure Pay Pages is turned on, and find your active Pay Page under Your pay pages. Press Copy link if you want to use your website's own button, or press Website button → Copy HTML button (or open Optional: checkout panel script (embed.js) → Copy panel embed). You can change Button text before copying."),
            step(WEBSITE, "Carrd (Free or any plan — easiest): in the Carrd editor click Add Element (+) → Buttons, click the button to edit it, set Label (for example Pay with Bitcoin), paste your Pay Page address from Copy link into URL, click Done, and Publish. This works on Carrd Free and still triggers your custom webhooks."),
            step(WEBSITE, "Carrd (Pro Standard or higher — HTML button or panel): click Add Element (+) → Embed, set Type to Code and Style to Inline, paste Copy HTML button (or Copy panel embed) into Code, click Done, and Publish your site. Carrd does not display custom embeds inside the editor, so open your published site to see and test the button."),
            step(WEBSITE, "WordPress (WordPress.org and WordPress.com): edit your page or post, click + and add a Buttons block (paste Copy link into the link box), or click + (or type /html) and add a Custom HTML block to paste Copy HTML button, then Save or Publish. The optional embed.js panel works on self-hosted WordPress and on WordPress.com paid plans with hosting features activated (WordPress.com free plans remove <script> tags)."),
            step(WEBSITE, "Squarespace: edit your page, click + Add Block → Button to link your Pay Page URL on any plan, or click + Add Block → Code, click the pencil icon, leave Mode set to HTML (with Display Source turned off), paste Copy HTML button, and Save. Plain HTML buttons work in Code blocks on every Squarespace plan; the optional embed.js panel requires Core, Plus, Advanced, or a legacy Business/Commerce plan."),
            step(WEBSITE, "Ghost: in your post or page editor, click + → Button to paste Copy link, or click + → HTML to paste Copy HTML button (or Copy panel embed), then Publish."),
            step(WEBSITE, "Substack: Substack posts do not allow custom HTML or JavaScript embeds, so use a built-in button. In the post editor click + (or Buttons) → Custom button, type your button text, paste your Pay Page address from Copy link, click OK, and Publish. You can also add your Pay Page link to your publication's navigation bar."),
            step(WEBSITE, "Wix: the cleanest choice is a normal Wix button — click + (Add Elements) → Button, pick a style, click Link → Web Address, paste Copy link, and Publish. If you want the EBP HTML button instead, click + → Embed Code → Embed HTML (HTML iframe) → Enter Code → Code, paste Copy HTML button, click Update, resize the box so the button fits, and Publish. Skip the embed.js panel on Wix, because Wix puts HTML embeds inside a small sandboxed frame."),
            step(WEBSITE, "Linktree, social bios, emails, or plain HTML sites: paste Copy link anywhere you can add a web address (Linktree, X or Instagram bio, email signature), use Copy Markdown for newsletters or GitHub, or paste Copy HTML button (or Copy panel embed) directly into any HTML page."),
            step(BROWSER, "Click your new button on the live published page to check that it opens your Pay Page cleanly. If you set a Return URL on the Pay Page (for example your website's thank-you page), buyers are sent back there after paying."),
        ],
        existing_action: Some("On your payment server: Get Paid → Your pay pages → Copy link or Website button."),
        details: "Every Pay Page button — whether a plain link, a zero-JavaScript HTML button, or the optional embed.js panel — sends visitors to your own server's https://…/pay/<slug> address. No third-party scripts or plugins are loaded: even embed.js is served straight from your own server with no external dependencies, and falls back to a normal link if a visitor blocks JavaScript. Custom webhooks (Connect → Paid notifications for your own tools) fire from your payment server whenever the Pay Page is paid, so they work identically even with a plain link on a free website plan. To test an HTML button or embed.js panel on your own computer for free before publishing, save the pasted snippet inside a local test-button.html file and open it in your browser. Note that embed.js's confirmation panel only activates when your payment server uses https:// (or localhost for local testing); on a plain http:// local address it still works as a normal link.",
        related: &["rich-pay-pages", "invoices", "custom-webhooks", "shop-brand", "own-domain"],
        source: "EBP guides: docs/dev/COMMERCE.md and docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "wallet-apps",
        title: "Which Bitcoin wallet app should I use for my money?",
        questions: &[
            "Which wallet app should I use?",
            "How do I receive my payout on my phone?",
            "What is an Ark address?",
            "Noah or Arké?",
            "How do I set my payout address?",
        ],
        keywords: &[
            "wallet app", "noah", "arké", "arke", "ark wallet", "andrew", "android",
            "iphone", "sats", "sat", "receive", "payout wallet", "own wallet",
        ],
        cause: "Your money should go to a wallet you control on your own phone or device. EBP recommends an Ark wallet app: Noah on Android or Arké on iPhone. Ark lets the payment server send your money on at very small amounts, and the payout address is the Ark address from your app's Receive screen.",
        steps: &[
            step(PHONE, "Install Noah (Android) or Arké (iPhone) from your app store. Open it and create a wallet; keep its recovery words on paper, away from this payment server's words."),
            step(PHONE, "Tap Receive in the wallet app and copy the Ark address (it starts with tark1 on play money or ark1 on real money with Second's Ark server)."),
            step(SERVER, "On your payment server open Settings → Where your money goes, choose Ark wallet, paste the address you copied, type your admin password and press Save payout address."),
            step(SERVER, "On a real-money server, set the Ark wallet app to Second's Ark server (ark.second.tech) and keep only small amounts on the payment server while EBP is experimental."),
            step(PHONE, "Check that your wallet app renews Ark coins by itself (its settings or help will say). Ark coins expire if nobody renews them; regular Bitcoin on-chain payouts never expire."),
        ],
        existing_action: Some("On your payment server: Settings → Where your money goes → pick Ark wallet and Save payout address."),
        details: "Noah is for Android and Arké for iPhone; both support Ark. A sat is one hundred-millionth of a bitcoin; 100,000,000 sats = 1 bitcoin. Ark payouts are private (fresh addresses) and cheap to sweep at small amounts, but Ark coins have a 28-day lifetime on the test server (the real server sets its own value) and the receiving wallet must renew them. On-chain payouts never expire but reuse one address and wait for fees at or under 50 sats per vbyte; if you want money to sit untouched for months, an on-chain address is safer. Silent Payments (sp1...) payout addresses are not supported yet.",
        related: &["payout-address", "emergency-withdrawal"],
        source: "EBP guides: docs/START_HERE.md and docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "shop-brand",
        title: "How do I change my shop name, logo, or checkout colour?",
        questions: &[
            "How do I change my shop name or logo?",
            "How do I upload my logo?",
            "How do I change the checkout colour?",
            "Where does my shop name appear?",
        ],
        keywords: &[
            "shop name", "store name", "brand", "logo", "colour", "color",
            "checkout look", "picture", "upload logo", "framed logo",
        ],
        cause: "Your shop name and logo are shown on your dashboard header, customer checkout pages, Pay Pages, and printable receipts, and your accent colour is applied to your dashboard, customer checkout pages, printable receipts, and Pay Page embed buttons. You can change them anytime without touching your WooCommerce plugin or restarting the server.",
        steps: &[
            step(SERVER, "Open Settings → Your checkout's look."),
            step(SERVER, "Type your store's name under Shop name and press Save shop name to update your dashboard, checkout, Pay Pages, and receipts right away."),
            step(SERVER, "Under Logo, pick a PNG, JPEG, or WebP picture (larger files are shrunk automatically in your browser) and press Use this picture."),
            step(SERVER, "Pick an accent colour and check the live checkout preview right below before pressing Save this colour."),
        ],
        existing_action: Some("On your payment server: Settings → Your checkout's look → Save shop name / Use this picture / Save this colour."),
        details: "Uploaded logos are decoded and re-encoded server-side with metadata (EXIF) stripped, capped at 500 KB, and served same-origin at /brand/logo. Square emblems and wide logos both sit cleanly inside the framed badge on the dashboard, checkout, and Pay Pages.",
        related: &["invoices", "own-domain"],
        source: "EBP guide: docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "branta-checkmark",
        title: "What is Wallet checkmark (Branta) and do I need it?",
        questions: &[
            "What is Branta?",
            "How do I turn on Wallet checkmark?",
            "Does Branta cost money?",
            "Why are Pay Pages off by default for Branta?",
            "How can I save on Branta fees?",
            "Why did Branta pause for this hour after an unusual spike?",
        ],
        keywords: &[
            "branta", "guardrail", "wallet checkmark", "checkmark", "verify address",
            "verified", "monthly cap", "hourly cap", "unusual spike", "paused for this hour",
            "pay page sub-cap", "minimum sats", "api key",
        ],
        cause: "Branta is an optional third-party service (separate from Easy Bitcoin Payments) that lets compatible customer Bitcoin wallets show a verified checkmark before paying. It is completely off by default — you do not need it to accept Bitcoin.",
        steps: &[
            step(SERVER, "To leave it off, do nothing. When off, EBP sends nothing to Branta."),
            step(SERVER, "To turn it on, create a Branta account (staging.guardrail.branta.pro on a play-money server; branta.pro on a real-money server), get your store approved, and copy your Guardrail API key."),
            step(SERVER, "Open Settings → Safety → Wallet checkmark (Branta), paste your API key, review the minimum payment amount (on by default at 10,000 sats — edit it or uncheck to verify every payment) and monthly safety cap (default 500), and press Save and turn on."),
            step(SERVER, "Leave 'Also check Pay Page payments' unchecked unless you want public Pay Pages to count toward your monthly Branta cap (public Pay Pages are also capped at 20% of your monthly cap and at most 20 codes per hour so strangers cannot drain your shop budget)."),
            step(SERVER, "If you get a 'Branta paused for this hour' phone alert, normal Bitcoin payments keep working and Branta resumes automatically as the rolling hour clears. Open Settings → Safety → Wallet checkmark (Branta) to see hourly and monthly usage, or Settings → Safety → Pause new payments if you think you are seeing bot traffic."),
        ],
        existing_action: Some("On your payment server: Settings → Safety → Wallet checkmark (Branta)."),
        details: "Branta is a paid third-party service (around $0.02 per payment code registered on their Trial tier) and runs strictly in the background after an invoice is created, so it can never slow down or break checkout. To avoid paying twice per web order, shop checkouts and opt-in Pay Pages register only the Lightning code up front (or Ark if Lightning is off) and register Ark lazily only if the customer actually switches to Ark on checkout (which takes about 1–2 seconds in the background before a wallet scan sees the checkmark). Manual Invoices from the Get Paid tab register both Lightning and Ark up front (2 codes) because they can be shared directly as text, PNG, or PDF without opening checkout. Payments below your minimum sats threshold (default 10,000 sats, toggleable) skip Branta automatically. On top of your monthly cap, an automatic rolling hourly safety cap (60 codes/hour at the default 500/month cap, scaling to 10% of higher monthly caps up to 500/hour) pauses Branta during unusual spikes and resumes automatically once older codes age past an hour; opt-in Pay Pages are further limited to 20% of your monthly cap and at most 20 codes/hour. Play-money servers use Branta's staging sandbox. Only zero-knowledge encrypted Ark/Lightning destinations and a numeric expiry time are sent — never customer names, order IDs, amounts, or notes. Your checkout page stays unchanged.",
        related: &["shop-brand", "invoices"],
        source: "EBP guide: docs/dev/BRANTA.md",
    },
    Topic {
        id: "onchain-address-list",
        title: "Can I use a fresh on-chain Bitcoin address for every payout (CSV)?",
        questions: &[
            "How do I avoid reusing one on-chain payout address?",
            "How do I upload a CSV of Bitcoin addresses?",
            "What happens when my CSV address list runs out?",
            "Can I export addresses from Sparrow or Electrum?",
        ],
        keywords: &[
            "csv", "address list", "fresh address", "privacy", "reuse",
            "on-chain", "onchain", "sparrow", "electrum", "payout pool",
        ],
        cause: "If you sweep to an on-chain Bitcoin wallet instead of Ark, reusing one address lets outsiders link your payouts together. Advanced users can upload a CSV of pre-generated addresses from their own wallet so each on-chain payout uses a fresh address once.",
        steps: &[
            step(SERVER, "Open Settings → Where your money goes and select On-chain Bitcoin (or have an on-chain payout address saved)."),
            step(SERVER, "Open 'Advanced: use a fresh address for each on-chain payout (CSV)' at the bottom of the card."),
            step(SERVER, "Choose your .csv or .txt file (comma-separated, one address per line, or a Sparrow/Electrum address export), enter your admin password (and 2FA/passkey if on), and press Upload address list."),
            step(SERVER, "On a real-money server, the new list takes effect after the same safety delay as changing a payout address (you can cancel it until then)."),
        ],
        existing_action: Some("On your payment server: Settings → Where your money goes → Advanced: use a fresh address for each on-chain payout (CSV)."),
        details: "Every address is checked for network (bc1 on live, tb1 on test) and checksum before upload, duplicates are skipped, and Ark addresses are refused. When 5 or fewer unused addresses remain, Settings warns you to upload a fresh batch. If the list hits 0, payouts automatically fall back to your single saved on-chain payout address so funds never get stuck in the till.",
        related: &["payout-address"],
        source: "EBP guide: docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "glossary",
        title: "What do these words mean? (glossary)",
        questions: &[
            "What does till mean?",
            "What is a sweep?",
            "What is signet?",
            "What does sats mean?",
        ],
        keywords: &[
            "glossary", "meaning", "till", "sweep", "signet", "mainnet", "sats",
        ],
        cause: "Short plain-English meanings. Till: the small wallet on your server that receives payments. Sweep: EBP's automatic move of your money from the till to your own payout address. Sats: the small unit amounts are shown in (100,000,000 sats = 1 bitcoin). Signet: a practice network with worthless coins; mainnet is real Bitcoin. The full list, with more words, is in the details below.",
        steps: &[
            step(SERVER, "Open the Help tab and type the word you are unsure about in the search box."),
            step(SERVER, "If a word is not listed, search for what you are trying to do, for example 'get paid' or 'backup'."),
        ],
        existing_action: None,
        details: "The full alphabetical list is docs/GLOSSARY.md in the EBP repository.",
        related: &["invoices", "payout-address", "two-step-sign-in"],
        source: "EBP guide: docs/GLOSSARY.md",
    },
    Topic {
        id: "connections-privacy",
        title: "What outside services does my payment server contact?",
        questions: &[
            "What does my payment server connect to?",
            "Does EBP track me?",
            "What data leaves this server?",
            "Where can I see what outside services are on?",
        ],
        keywords: &[
            "privacy", "connections", "outside services", "tracking", "telemetry",
            "outbound", "what does it connect to", "data leaves",
        ],
        cause: "EBP has no telemetry or analytics and loads no outside scripts, fonts or images. The only outside services it may contact are the Bitcoin price sources you choose, the update check (if on), your phone-alert service (if on), Branta (if on), your shop's notification address, and any custom webhook addresses you add for Pay Pages or invoices. It never sends your passwords, API keys or recovery words. Custom webhook addresses you add receive the signed payment event details you subscribed to (amounts, Pay Page title, slug, quantity, cart items, flat shipping, custom checkout answers, oversold status, any optional note, and any buyer contact collected on that Pay Page unless cleared).",
        steps: &[
            step(SERVER, "Open Settings → Get help and press Make the report."),
            step(SERVER, "Look at the Connections and privacy section: it lists the price sources, update check, phone alerts, Branta, shop notices, and custom payment notifications (on/off with the count of active endpoints), and says when each is off."),
        ],
        existing_action: Some("On your payment server: Settings → Get help → Make the report → Connections and privacy."),
        details: "The doctor report is read-only and nothing is sent anywhere. Bitcoin price lookups are needed for fiat prices; if none answers, sats payments still work. Branta receives only encrypted payment destinations and a numeric expiry time. Phone alerts use ntfy (the default service or a server you set) and never carry amounts or addresses. The update check makes one cached anonymous request to the public releases page and never updates anything.",
        related: &["branta-checkmark", "phone-alerts", "bitcoin-price", "shop-not-connected", "custom-webhooks", "rich-pay-pages"],
        source: "EBP guides: docs/dev/THREAT_MODEL.md and docs/dev/TECHNICAL.md",
    },
    Topic {
        id: "bookkeeping",
        title: "How do I export payments for QuickBooks, Xero, or my accountant?",
        questions: &[
            "How do I export my payments for QuickBooks or Xero?",
            "Where are my bookkeeping CSVs?",
            "How do I download a monthly statement?",
            "Why are there five different CSV files?",
        ],
        keywords: &[
            "bookkeeping", "accounting", "quickbooks", "xero", "monthly statement",
            "csv", "spreadsheet", "tax", "taxes", "accountant", "export", "exports",
        ],
        cause: "EBP generates five ready-to-download CSV files on the Payments tab (Payments, Transfers, Monthly Statement, QuickBooks, and Xero) so you or your accountant can record Bitcoin sales without manual copy-paste.",
        steps: &[
            step(SERVER, "Open the Payments tab and expand Files for your bookkeeping."),
            step(SERVER, "Pick your date range and currency, then download the file you need: QuickBooks CSV or Xero CSV to import into accounting software, Monthly Statement for a one-line-per-month summary, Payments CSV for every invoice, and Transfers CSV for every automatic move to your own wallet."),
            step(COMPUTER, "Treat Bitcoin payments as sales income and transfers to your own wallet as internal wallet moves (not a second sale or an expense), so your books do not double-count."),
            step(COMPUTER, "Check any row marked estimated value (for example a sats-only invoice or a payment made in another currency) before filing taxes."),
        ],
        existing_action: Some("On your payment server: Payments → Files for your bookkeeping."),
        details: "Bookkeeping exports exclude test invoices in live mode, defuse spreadsheet formula characters, and include an X-Ebp-Truncated header if a very large date range hits the single-download row cap (narrow the date range to export cleanly). Fiat values on older or sats-only payments are clearly labelled as estimates so you or your bookkeeper can verify them.",
        related: &["invoices", "backup", "glossary"],
        source: "EBP guide: docs/KNOWN_ISSUES.md",
    },
    Topic {
        id: "rich-pay-pages",
        title: "Simple Pay Pages vs. One-page store, buyer contact, and orders to fulfill",
        questions: &[
            "A Pay Page sold more than its stock limit",
            "New Pay Page order to fulfill",
            "How do I choose between a simple Pay Page and a One-page store?",
            "How do I restock or add up to 5 photos to a Pay Page?",
            "How do I ask custom checkout questions like T-shirt size or engraving text?",
            "How do I schedule a product drop or collect a sold-out waitlist?",
            "How do I ask buyers for their email, Nostr npub, or X handle?",
            "How do I mark a Pay Page order as processed?",
            "How do I set a stock limit or close date on a Pay Page?",
            "How does the /pay storefront catalog work?",
            "Can a buyer purchase multiple items in one Bitcoin payment?",
            "How does flat-rate shipping work on One-page store and cart orders?",
        ],
        keywords: &[
            "oversold", "restock", "stock limit", "sold out", "quantity",
            "close date", "open date", "scheduled drop", "drop", "waitlist",
            "item photo", "gallery", "multiple photos", "custom questions", "size",
            "engraving", "storefront", "catalog", "micro store",
            "hide when sold out", "unlisted", "edit restock", "pay_link_oversold",
            "buyer contact", "email", "nostr", "npub", "white noise", "x handle",
            "clear contact", "one-page store", "store item", "orders to fulfill",
            "mark as processed", "pay_link_order_paid", "cart", "multi item",
            "shopping cart", "multiple items", "shipping", "flat shipping", "flat rate",
        ],
        cause: "When creating a Pay Page you can pick between a Simple pay page (best for tips, donations, and quick payments with no buyer details or order checklist) and a One-page store (early testing — sell a product, service, or ticket on one simple page). One-page store pages turn on quantity selection, buyer contact (email, Nostr npub1… for White Noise chat, or X @handle), and an optional short note by default, and support up to 5 item photos (each up to 250 KB, EXIF-stripped, with a clickable gallery), up to 5 custom checkout questions (short text or dropdown choices like T-shirt size, engraving text, or pickup day), optional flat-rate shipping (charged once per order, never multiplied by quantity; in a multi-item cart only the highest flat shipping fee applies) plus an optional short shipping requirements note shown to buyers before they pay, stock limits, scheduled drops (open date with live countdown) and close dates, and an encrypted waitlist when a drop has not opened yet or an item sells out. Paid store orders send a phone alert, show an unhandled-order badge on the Get Paid tab, and list each order (with answers and buyer contact) under Orders to fulfill until you mark it processed. When you have 2 or more active fixed-price items shown on your /pay storefront, buyers automatically get a simple multi-item cart (same currency per checkout) so they can combine items into one Bitcoin payment.",
        steps: &[
            step(SERVER, "Open Get Paid → Pay Pages → + New pay page. It starts as a Simple pay page (best for tips & donations), or pick One-page store (Early testing) right at the top to sell a product, service, or ticket with buyer contact, custom checkout questions, scheduled drops & waitlist, optional flat shipping, and order tracking."),
            step(SERVER, "Under One-page store options (or Edit / Restock), add up to 5 PNG, JPEG, or WebP photos (each is auto-shrunk under 250 KB and EXIF-stripped; click Make cover to change which photo leads on /pay), or turn on Ask custom checkout questions, Schedule a timed drop, or Allow waitlist signup (all optional and off by default)."),
            step(SERVER, "To let buyers combine multiple products into one payment, create 2 or more active fixed-price items in the same currency with Show on /pay storefront enabled, then share your /pay storefront link. Buyers can add items from /pay or individual item pages, answer each item's checkout questions and review quantities and any flat shipping on /pay/cart, and pay one combined Bitcoin invoice."),
            step(SERVER, "When a customer pays a One-page store or cart order, EBP sends a phone alert (if Phone alerts are on) and shows a badge on the Get Paid tab. Open Get Paid → Pay Pages → Orders to fulfill to see every item, quantity, custom answers, flat shipping, and buyer contact (or download Orders CSV)."),
            step(SERVER, "After fulfilling the order, press Mark as processed to move it into Processed orders and clear the badge. Press Clear contact whenever you want to erase the buyer's email or handle immediately (otherwise it auto-deletes after 90 days)."),
            step(SERVER, "To check who signed up for a drop or restock waitlist, press Waitlist (N) on the Pay Page card to copy contacts, download Waitlist CSV, or clear the waitlist after notifying buyers."),
            step(SERVER, "To update an item's price, flat shipping, shipping note, custom questions, schedule, or inventory (or fix an Oversold badge), press Edit / Restock and Save changes. Price and shipping changes apply to new checkouts only; sold counts come from settled payments and are never erased."),
        ],
        existing_action: Some("On your payment server: Get Paid → Pay Pages → Orders to fulfill and Edit / Restock."),
        details: "All cart totals, quantity multiplication, custom question validation, scheduled-drop timing, flat-rate shipping (once per order; highest flat fee when combining items in one cart), contact validation, stock checks, and order tracking happen on the server in Rust (the cart uses browser sessionStorage with zero cookies or buyer accounts, and checks out into one standard Lightning/Ark invoice). Both buyer contacts and waitlist contacts are encrypted at rest (never exposed in plaintext on public receipts, Doctor reports, phone alerts, or bookkeeping CSVs; custom checkout answers also stay off public /r/ receipts and appear only to the signed-in owner in Orders to fulfill, Payments, Orders CSV, and custom webhooks), and auto-delete after 90 days. Custom webhook subscribers for pay_link.paid and pay_link.overpaid receive live pay_link.quantity, pay_link.oversold, pay_link.items (for cart checkouts), pay_link.shipping (when flat shipping applies), pay_link.answers (when custom questions were answered), and pay_link.contact (hydrated at delivery time and omitted on resend once cleared).",
        related: &["invoices", "website-button", "phone-alerts", "custom-webhooks", "payments-needing-you", "business-snapshot"],
        source: "EBP guide: docs/dev/COMMERCE.md",
    },
    Topic {
        id: "business-snapshot",
        title: "How does the Business snapshot on Home work?",
        questions: &[
            "What is the Business snapshot card on Home?",
            "How is Checkout rate calculated?",
            "Does Business snapshot send analytics data anywhere?",
            "Why does Business snapshot show Top item or Channels?",
        ],
        keywords: &[
            "business snapshot", "analytics", "sales", "paid orders", "checkout rate",
            "conversion", "trend", "top item", "channels", "7d", "30d", "sparkline", "stats",
        ],
        cause: "Business snapshot gives you a quick, local summary of your sales right below your balance on Home once your server has payment activity. Everything is computed directly from your server's own local database with zero outside trackers or scripts.",
        steps: &[
            step(SERVER, "Open Home and switch between 7d, 30d, and All on the Business snapshot card to compare recent sales, paid order counts, average order size, and daily activity over the last 7 days."),
            step(SERVER, "Check the trend badge next to Sales (on 7d and 30d) to see how sales compare with the previous 7 or 30 days."),
            step(SERVER, "Look at Checkout rate to see how many finished checkouts were paid (open checkouts still waiting for payment are excluded so they never drag the percentage down)."),
            step(SERVER, "Press View payments to jump straight to your Recent payments list and bookkeeping CSV downloads on the Payments tab."),
        ],
        existing_action: Some("On your payment server: Home → Business snapshot."),
        details: "Sales totals include paid and overpaid invoices across WooCommerce/API shop orders, Pay Pages, and Manual Invoices. When Pay Page items have sold in the selected window, the fourth tile highlights your Top item (combining multi-item cart line items and single-item Pay Pages without double-counting); otherwise it shows a breakdown by Channels (Shop, Pay Pages, Invoices). Abandoned unpaid expired Pay Page checkouts that are pruned after 7 days still count accurately in your historical Checkout rate.",
        related: &["bookkeeping", "rich-pay-pages", "connections-privacy"],
        source: "EBP guide: docs/dev/TECHNICAL.md",
    },
];

/// Ready-to-copy prompts a beginner can hand to an external AI assistant
/// (ChatGPT, Claude, Gemini, etc.) for step-by-step help with their specific
/// website builder, registrar, automation tool, or accounting app.
pub const AI_PROMPTS: &[(&str, &[AiPrompt])] = &[
    (
        "website-button",
        &[
            ai_prompt(
                "Add my Pay Page button to Carrd, WordPress, Squarespace, Ghost, Wix, or Substack",
                "I use Easy Bitcoin Payments (self-hosted) and want to add a Bitcoin payment button to my [Carrd / WordPress / Squarespace / Ghost / Wix / Substack] website (my plan is [Free / Pro / Basic / Core]).\n\nHere is what I copied from my EBP Get Paid tab (no secrets):\n[paste your Pay Page link OR HTML button snippet OR panel embed snippet here]\n\nPlease walk me through:\n1. Exactly where to click in my website editor to add it.\n2. Whether my plan supports the HTML button or optional embed.js panel, or if I should use my website's built-in Button with the plain Pay Page link instead.\n3. How to center/align the button and verify it works on my live published site.",
            ),
            ai_prompt(
                "Customize the HTML button or embed.js panel on my own HTML page",
                "I have an HTML website and want to add an Easy Bitcoin Payments button (served from my own EBP server, zero third-party scripts). Here is the snippet from EBP (no secrets):\n[paste Copy HTML button or Copy panel embed snippet here]\n\nPlease help me:\n1. Place it cleanly inside my page layout and match my site's spacing/alignment without breaking mobile tap size (keep at least 44px height).\n2. Keep target=\"_blank\" rel=\"noopener noreferrer\" and the data-ebp-pay attribute intact.\n3. Remind me how to test it locally by saving a test-button.html file before publishing.",
            ),
        ],
    ),
    (
        "custom-webhooks",
        &[
            ai_prompt(
                "Connect pay_link.paid to Zapier, Make, or n8n (no code)",
                "I want to connect Easy Bitcoin Payments' custom webhook to [Zapier / Make / n8n / Pipedream] so that whenever someone pays my Pay Page, it automatically [emails a download link / adds a row to Google Sheets / sends a message to Discord or Slack].\n\nEBP sends an HTTPS POST with:\n- Header X-EBP-Signature: t=<unix_seconds>, v1=<hex HMAC-SHA256(secret, \"<t>.<raw_body>\")>\n- JSON body: { \"event\": \"pay_link.paid\", \"invoice_id\", \"store_id\", \"status\", \"amount_sats\", \"paid_sats\", \"fiat_currency\", \"fiat_amount\", \"paid_at\", \"pay_link\": { \"id\", \"slug\", \"title\", \"quantity\", \"oversold\", \"items\": [{ \"slug\", \"title\", \"quantity\", \"unit_amount\", \"currency\" }], \"shipping\": { \"amount\", \"currency\" }, \"answers\": [{ \"question\", \"answer\", \"item_title\" }], \"contact\": { \"email\", \"handle\" } }, \"note\" }\n\nWalk me click-by-click through:\n1. Creating the HTTPS webhook trigger URL to paste into EBP (Connect → Paid notifications for your own tools).\n2. Testing it with EBP's Test button (event \"webhook.test\") and then a real payment.\n3. Storing my EBP webhook signing secret safely in my tool's environment/credentials (do not ask me to paste my real secret here) and deduplicating by invoice_id.",
            ),
            ai_prompt(
                "Write a verified X-EBP-Signature webhook receiver (Node.js, Python, or worker)",
                "Write a minimal, production-safe webhook receiver in [Node.js / Python / Cloudflare Worker / Go] for Easy Bitcoin Payments' custom webhook.\n\nRequirements:\n1. Read the raw request body bytes before JSON parsing.\n2. Verify header X-EBP-Signature formatted as `t=<unix_seconds>, v1=<hex>` using constant-time HMAC-SHA256 over `\"<t>.<raw_body>\"` with `process.env.EBP_WEBHOOK_SECRET` (or `os.environ[\"EBP_WEBHOOK_SECRET\"]`), rejecting timestamps older than 300 seconds.\n3. Deduplicate on `invoice_id` so retries are idempotent, accept `webhook.test` with HTTP 200, and handle `pay_link.paid` / `pay_link.overpaid`.\n4. Never log the signing secret. When verified, [describe what action you want here].",
            ),
        ],
    ),
    (
        "own-domain",
        &[ai_prompt(
            "Walk me click-by-click through adding my DNS A record",
            "My domain registrar is [Cloudflare / Namecheap / Porkbun / GoDaddy / Squarespace Domains]. I want to point [pay.mydomain.com] to my Easy Bitcoin Payments server IPv4 address [paste your server's public IPv4 address] without changing my main website or email records.\n\nPlease give me exact click-by-click instructions to:\n1. Add a single A record for host/name `pay` (or `@` if using a root domain).\n2. Make sure any proxy / orange-cloud setting is turned OFF (DNS only) so HTTPS certificates work.\n3. Check when DNS has propagated so I can press Check in EBP (Settings → Use your own address).",
        )],
    ),
    (
        "test-order-on-hold",
        &[ai_prompt(
            "Exclude /?wc-api=ebp_bitcoin from WordPress caching or firewall rules",
            "My WooCommerce site uses [Cloudflare / Wordfence / WP Rocket / LiteSpeed Cache / SiteGround Optimizer / Sucuri]. Bitcoin payments succeed on my Easy Bitcoin Payments server, but WooCommerce orders stay On hold because payment webhooks to `https://[myshop.com]/?wc-api=ebp_bitcoin` are being cached, rate-limited, or blocked by a WAF/bot rule.\n\nGive me step-by-step instructions to:\n1. Bypass page cache and bot/WAF challenges specifically for POST requests to `/?wc-api=ebp_bitcoin`.\n2. Keep all other security protections on the rest of my WordPress site intact.\n3. Verify it works using EBP's Connect → Send a test notification button.",
        )],
    ),
    (
        "shop-not-connected",
        &[ai_prompt(
            "Read my EBP Doctor report and troubleshoot shop notifications",
            "My Easy Bitcoin Payments server says my WooCommerce shop is not receiving payment notices. Here is my EBP Doctor report (EBP already removes passwords, keys, recovery words, addresses, and host names):\n\n[paste your Doctor report here]\n\nAnd here is the last error message shown in EBP's Connect → Notification log (with any secrets removed):\n[paste the short error text here]\n\nExplain in plain English what is most likely blocking notifications and the safest step-by-step fix using my WordPress/hosting dashboard and EBP's Connect tab.",
        )],
    ),
    (
        "wallet-not-answering",
        &[ai_prompt(
            "Read my EBP Doctor report safely (no secrets)",
            "My Easy Bitcoin Payments dashboard says the wallet is not answering. Here is my EBP Doctor report (EBP already strips passwords, keys, recovery words, addresses, and host names):\n\n[paste your Doctor report here]\n\nExplain in plain English what each non-OK line means, whether my money is safe, and what I should check first before touching anything on my server.",
        )],
    ),
    (
        "phone-alerts",
        &[ai_prompt(
            "Set up ntfy phone alerts on iPhone or Android without battery silencing",
            "I use Easy Bitcoin Payments with ntfy phone alerts on my [iPhone / Android phone (model)]. Walk me step-by-step through:\n1. Installing the official ntfy app and subscribing to my private topic (I will type my own topic name myself — do not ask me for it).\n2. Adjusting iOS or Android notification and battery-optimization settings so payment alerts arrive right away even when my screen is locked.\n3. Testing delivery using EBP's Alerts → Send test alert button.",
        )],
    ),
    (
        "ports",
        &[ai_prompt(
            "Check firewall rules for ports 80 and 443 on my VPS",
            "I host Easy Bitcoin Payments on [DigitalOcean / Hetzner / Vultr / Linode / other VPS] running Ubuntu 24.04, and my browser cannot open the HTTPS address. Explain in plain English:\n1. Why both TCP port 80 (HTTP, used for automatic HTTPS certificates) and TCP port 443 (HTTPS) must be open in my hosting company's cloud firewall.\n2. Where to check and open ports 80 and 443 in my hosting provider's web dashboard without exposing any internal ports.",
        )],
    ),
    (
        "onchain-address-list",
        &[ai_prompt(
            "Export a CSV of unused public Bitcoin receiving addresses from my wallet",
            "I want to upload a CSV list of fresh, unused public Bitcoin receiving addresses (`bc1...`) to Easy Bitcoin Payments (Settings → Where your money goes → Advanced CSV address list) from my [Sparrow / Electrum / Coldcard / Trezor / Ledger / BitBox] wallet.\n\nImportant: I will ONLY export public receiving addresses — never my seed phrase, xprv, or private keys.\n\nWalk me step-by-step through exporting 20 to 50 unused mainnet receiving addresses (`bc1...`) into a plain CSV with one address per line, and verifying the first few addresses on my hardware wallet screen before uploading.",
        )],
    ),
    (
        "bookkeeping",
        &[ai_prompt(
            "Import EBP's QuickBooks, Xero, or Monthly Statement CSV without double-counting",
            "I accept Bitcoin with Easy Bitcoin Payments and exported its CSV files (QuickBooks CSV, Xero CSV, Monthly Statement CSV, Payments CSV, and Transfers CSV) for [month or year] in [USD / EUR / GBP / CAD / AUD / CHF / JPY].\n\nWalk me step-by-step through importing these into [QuickBooks Online / Xero / Wave / Excel / Google Sheets]:\n1. Which CSV file to import for sales income.\n2. How to record transfers from my EBP server to my own Bitcoin wallet as internal transfers (not a second sale or expense) so nothing is double-counted.\n3. What to double-check on rows marked \"estimated value\" before giving the files to my accountant.",
        )],
    ),
    (
        "rich-pay-pages",
        &[ai_prompt(
            "Plan a one-page Bitcoin store and fulfillment workflow",
            "I want to sell [describe your product, digital download, service, or event ticket] directly on my Easy Bitcoin Payments server using a One-page store (`Get Paid → Pay Pages → + New pay page → One-page store`).\n\nEBP collects the buyer's email or Nostr `npub1…` (White Noise chat) / X `@handle`, sends me a phone alert when paid, tracks open orders under `Orders to fulfill`, and can optionally fire a signed `pay_link.paid` webhook with `pay_link.quantity`, `pay_link.oversold`, and `pay_link.contact`.\n\nHelp me design a simple, beginner-friendly fulfillment checklist:\n1. Clear item title, short description, price, stock limit, and optional note prompt.\n2. A short thank-you / fulfillment message I can send buyers over email, White Noise chat, or X once they pay.\n3. A simple plan for handling an oversold or overpaid order cleanly (do not ask me for any passwords, keys, or real buyer details).",
        )],
    ),
];

pub const WARNINGS: &[WarningHelp] = &[
    // Home checklist checks (`health_checks::build`).
    map_warning("wallet", "home_check", "wallet-not-answering", None),
    map_warning("network", "home_check", "wrong-network-mode", Some("On your payment server: Settings → Pause new payments → Pause new payments.")),
    map_warning("exit", "home_check", "emergency-withdrawal", Some("On your payment server: Settings → Emergency: withdraw without the Ark server → Send to my address (to claim) or Stop.")),
    map_warning("private_hooks", "home_check", "local-testing-switch", None),
    map_warning("https", "home_check", "https-address", None),
    map_warning("payout", "home_check", "payout-address", Some("On your payment server: Settings → Where your money goes → Cancel the pending change (if waiting) or Save payout address.")),
    map_warning("payout_delay", "home_check", "payout-address", Some("On your payment server: Settings → Where your money goes.")),
    map_warning("payout_changed_recently", "home_check", "payout-address", Some("On your payment server: Settings → Where your money goes.")),
    map_warning("price", "home_check", "bitcoin-price", None),
    map_warning("reserve", "home_check", "emergency-fee-money", Some("On your payment server: Settings → Emergency: withdraw without the Ark server → Turn on / Turn the emergency withdrawal off / Take back extra fee money.")),
    map_warning("late", "home_check", "payments-needing-you", Some("On your payment server: Alerts → Mark as handled.")),
    map_warning("expiry", "home_check", "coins-renewal", Some("On your payment server: Settings → Send my money now → Move my money to my payout address now (if the warning is red).")),
    map_warning("renewals", "home_check", "coins-renewal", Some("On your payment server: Settings → Send my money now → Move my money to my payout address now (if coins are due).")),
    map_warning("webhooks", "home_check", "shop-not-connected", Some("On your payment server: Connect → Send a test notification and Resend on the Notification log.")),
    map_warning("custom_webhooks", "home_check", "custom-webhooks", Some("On your payment server: Connect → Paid notifications for your own tools and Resend on the Notification log.")),
    map_warning("transfer_unknown", "home_check", "transfer-unknown", Some("On your payment server: Home → It arrived / It did not arrive.")),
    map_warning("payment_not_saved", "home_check", "payment-not-saved", None),
    map_warning("wallet_update", "home_check", "wallet-update-needed", Some("On your payment server: Home → Update card → Start update, then Update now.")),
    map_warning("withdrawals", "home_check", "withdrawal-failed", Some("On your payment server: Settings → Send my money now → Move my money to my payout address now.")),
    map_warning("balance", "home_check", "large-balance", Some("On your payment server: Settings → Send my money now → Move my money to my payout address now, or Settings → When to send my money.")),
    map_warning("backup", "home_check", "backup", Some("On your payment server: Settings → Download a backup → Download encrypted backup.")),
    map_warning("plugin", "home_check", "woocommerce-plugin", Some("On your WooCommerce site: Plugins → Add New Plugin → Upload Plugin.")),
    map_warning("branta", "home_check", "branta-checkmark", Some("On your payment server: Settings → Safety → Wallet checkmark (Branta).")),
    // Alert engine rules (`alerts::rules`).
    map_warning("wallet_down", "phone_alert", "wallet-not-answering", None),
    map_warning("coins_expiring", "phone_alert", "coins-renewal", Some("On your payment server: Settings → Send my money now → Move my money to my payout address now.")),
    map_warning("sweep_failed", "phone_alert", "withdrawal-failed", Some("On your payment server: Settings → Send my money now → Move my money to my payout address now.")),
    map_warning("exit_claimable", "phone_alert", "emergency-withdrawal", Some("On your payment server: Settings → Emergency: withdraw without the Ark server → Send to my address.")),
    map_warning("unmatched", "phone_alert", "payments-needing-you", Some("On your payment server: Alerts → Mark as handled.")),
    // One-off phone notices (`alerts::notice_text`).
    map_warning("payout_requested", "phone_notice", "payout-address", Some("On your payment server: Settings → Where your money goes → Cancel the pending change.")),
    map_warning("payout_dropped", "phone_notice", "payout-address", Some("On your payment server: Settings → Where your money goes.")),
    map_warning("payout_changed", "phone_notice", "payout-address", Some("On your payment server: Settings → Where your money goes.")),
    map_warning("wallet_update_needed", "phone_notice", "wallet-update-needed", Some("On your payment server: Home → Update card → Start update, then Update now.")),
    map_warning("transfer_unknown", "phone_notice", "transfer-unknown", Some("On your payment server: Home → It arrived / It did not arrive.")),
    map_warning("payment_not_saved", "phone_notice", "payment-not-saved", None),
    map_warning("invoice_paid", "phone_notice", "invoices", None),
    map_warning("invoice_paid_late", "phone_notice", "payments-needing-you", Some("On your payment server: Alerts.")),
    map_warning("part_paid_expired", "phone_notice", "payments-needing-you", Some("On your payment server: Payments.")),
    map_warning("own_address_problem", "phone_notice", "own-domain", Some("On your payment server: Settings → Use your own address → Go back to the backup address.")),
    map_warning("own_address_backup_soon", "phone_notice", "own-domain", Some("On your payment server: Settings → Use your own address → Keep the backup a little longer.")),
    map_warning("own_address_backup_retired", "phone_notice", "own-domain", None),
    map_warning("milestone", "phone_notice", "phone-alerts", None),
    map_warning("exit_started", "phone_notice", "emergency-withdrawal", Some("On your payment server: Settings → Emergency: withdraw without the Ark server → Stop.")),
    map_warning("exit_claimed", "phone_notice", "emergency-withdrawal", None),
    map_warning("exit_claimed_new_address", "phone_notice", "emergency-withdrawal", None),
    map_warning("exit_leftover_sent", "phone_notice", "emergency-withdrawal", None),
    map_warning("pay_link_oversold", "phone_notice", "rich-pay-pages", Some("On your payment server: Get Paid → Pay Pages → Edit / Restock.")),
    map_warning("pay_link_order_paid", "phone_notice", "rich-pay-pages", Some("On your payment server: Get Paid → Pay Pages → Orders to fulfill.")),
    map_warning("branta_hourly_cap", "phone_notice", "branta-checkmark", Some("On your payment server: Settings → Safety → Wallet checkmark (Branta).")),
];

/// Every answer book article, in curated order.
pub fn all() -> &'static [Topic] {
    TOPICS
}

/// Optional copy-paste AI helper prompts for one topic (empty when none apply).
pub fn ai_prompts_for(topic_id: &str) -> &'static [AiPrompt] {
    AI_PROMPTS
        .iter()
        .find(|(id, _)| *id == topic_id)
        .map(|(_, prompts)| *prompts)
        .unwrap_or(&[])
}

/// Lightweight index for labelling related answers.
pub fn index() -> Vec<IndexEntry> {
    TOPICS
        .iter()
        .map(|t| IndexEntry {
            id: t.id,
            title: t.title,
        })
        .collect()
}

/// Look up one topic by its stable id.
pub fn topic_by_id(id: &str) -> Option<&'static Topic> {
    TOPICS.iter().find(|t| t.id == id)
}

/// All warning mappings.
pub fn warnings() -> &'static [WarningHelp] {
    WARNINGS
}

/// Find the warning explanation entry for an emitted warning id.
pub fn warning(id: &str) -> Option<&'static WarningHelp> {
    WARNINGS.iter().find(|w| w.id == id)
}

/// Find one warning mapping by emitted kind and id (home_check, phone_alert or
/// phone_notice). Some ids are used by more than one kind; they share a topic.
pub fn warning_for(kind: &str, id: &str) -> Option<&'static WarningHelp> {
    WARNINGS.iter().find(|w| w.kind == kind && w.id == id)
}

/// The answer book topic id for an emitted warning id.
pub fn topic_for_warning(id: &str) -> Option<&'static str> {
    warning(id).map(|w| w.topic)
}

const STOP_WORDS: &[&str] = &[
    "a",
    "an",
    "and",
    "or",
    "to",
    "of",
    "in",
    "on",
    "for",
    "is",
    "it",
    "my",
    "i",
    "me",
    "do",
    "does",
    "how",
    "can",
    "what",
    "why",
    "when",
    "with",
    "at",
    "this",
    "that",
    "there",
    "be",
    "are",
    "was",
    "were",
    "has",
    "have",
    "had",
    "if",
    "not",
    "but",
    "from",
    "as",
    "by",
    "about",
    "please",
    "need",
    "needs",
    "want",
    "after",
    "before",
    "while",
    "am",
    "so",
    "then",
    "than",
    "into",
    "your",
    "you",
    "we",
    "our",
    "say",
    "says",
    "said",
    "mean",
    "means",
    "something",
    "just",
    "really",
    "get",
    "got",
    "the",
    "will",
    "would",
    "could",
    "should",
    "there's",
    "im",
    "its",
];

fn contractions(s: &str) -> String {
    let mut out = s.to_ascii_lowercase();
    for (from, to) in [
        ("isn't", "is not"),
        ("isn\u{2019}t", "is not"),
        ("don't", "do not"),
        ("don\u{2019}t", "do not"),
        ("doesn't", "does not"),
        ("doesn\u{2019}t", "does not"),
        ("didn't", "did not"),
        ("didn\u{2019}t", "did not"),
        ("won't", "will not"),
        ("won\u{2019}t", "will not"),
        ("can't", "cannot"),
        ("can\u{2019}t", "cannot"),
        ("i'm", "i am"),
        ("i\u{2019}m", "i am"),
        ("it's", "it is"),
        ("it\u{2019}s", "it is"),
        ("that's", "that is"),
        ("that\u{2019}s", "that is"),
        ("hasn't", "has not"),
        ("hasn\u{2019}t", "has not"),
        ("haven't", "have not"),
        ("haven\u{2019}t", "have not"),
        ("wasn't", "was not"),
        ("wasn\u{2019}t", "was not"),
        ("weren't", "were not"),
        ("weren\u{2019}t", "were not"),
        ("couldn't", "could not"),
        ("couldn\u{2019}t", "could not"),
        ("shouldn't", "should not"),
        ("shouldn\u{2019}t", "should not"),
        ("wouldn't", "would not"),
        ("wouldn\u{2019}t", "would not"),
        ("aren't", "are not"),
        ("aren\u{2019}t", "are not"),
    ] {
        out = out.replace(from, to);
    }
    out
}

fn normalize(s: &str) -> String {
    let lower = contractions(s);
    let mut out = String::with_capacity(lower.len());
    let mut gap = false;
    for c in lower.chars() {
        if c.is_ascii_alphanumeric() {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out
}

fn words(normalized: &str) -> Vec<&str> {
    normalized.split_whitespace().collect()
}

fn content_tokens(query: &str) -> Vec<String> {
    let norm = normalize(query);
    let mut toks: Vec<String> = words(&norm)
        .into_iter()
        .filter(|w| !STOP_WORDS.contains(w))
        .map(str::to_string)
        .collect();
    toks.sort();
    toks.dedup();
    toks
}

fn word_hit(tok: &str, text: &str) -> i64 {
    if text.is_empty() {
        return 0;
    }
    let mut best = 0;
    for w in words(text) {
        let near = w.len() >= 3
            && tok.len() >= 3
            && w.len().abs_diff(tok.len()) <= 4
            && (w.starts_with(tok) || tok.starts_with(w));
        let s = if w == tok {
            30
        } else if near {
            22
        } else {
            0
        };
        if s > best {
            best = s;
        }
    }
    best
}

fn phrase_hit(phrase: &str, text: &str) -> bool {
    phrase.len() >= 4 && text.contains(phrase)
}

struct Hay {
    title: String,
    questions: Vec<String>,
    keywords: Vec<String>,
    cause: String,
    details: String,
    steps: String,
}

static SEARCH_HAYS: std::sync::LazyLock<Vec<Hay>> = std::sync::LazyLock::new(|| {
    TOPICS
        .iter()
        .map(|t| Hay {
            title: normalize(t.title),
            questions: t.questions.iter().map(|q| normalize(q)).collect(),
            keywords: t.keywords.iter().map(|k| normalize(k)).collect(),
            cause: normalize(t.cause),
            details: normalize(t.details),
            steps: normalize(
                &t.steps
                    .iter()
                    .map(|s| format!("{} {}", s.place, s.text))
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
        })
        .collect()
});

/// Deterministic plain-language search over the answer book.
///
/// All words that exist in the answer book must match somewhere (so a topic
/// matching more of the query ranks first); unknown words are ignored. A full
/// phrase match in a title, question or keyword gets a strong bonus. Empty or
/// stop-word-only queries return every topic in curated order.
pub fn search(query: &str) -> Vec<&'static Topic> {
    let tokens = content_tokens(query);
    if tokens.is_empty() {
        return TOPICS.iter().collect();
    }
    let phrase = normalize(query);
    let phrase = phrase.trim();

    let hays = &*SEARCH_HAYS;

    let score_token = |hay: &Hay, tok: &str| -> i64 {
        let mut score = 0i64;
        // Title is the strongest signal.
        score += word_hit(tok, &hay.title) * 2;
        // Focused questions and explicit keywords next.
        let q = hay
            .questions
            .iter()
            .map(|x| word_hit(tok, x))
            .max()
            .unwrap_or(0);
        score += q * 2;
        let k = hay
            .keywords
            .iter()
            .map(|x| word_hit(tok, x))
            .max()
            .unwrap_or(0);
        score += k * 2;
        // Cause, steps and technical details only break ties.
        if word_hit(tok, &hay.cause) > 0 {
            score += 20;
        }
        if word_hit(tok, &hay.steps) > 0 {
            score += 4;
        }
        if word_hit(tok, &hay.details) > 0 {
            score += 2;
        }
        score
    };

    // Which query tokens exist anywhere in the answer book?
    let token_max: Vec<i64> = tokens
        .iter()
        .map(|tok| hays.iter().map(|h| score_token(h, tok)).max().unwrap_or(0))
        .collect();
    let active: Vec<(&String, i64)> = tokens
        .iter()
        .zip(token_max.iter())
        .filter(|(_, m)| **m > 0)
        .map(|(t, _)| (t, 0))
        .collect();
    if active.is_empty() {
        return Vec::new();
    }

    let mut ranked: Vec<(i64, usize, &'static Topic)> = Vec::new();
    for (i, (t, hay)) in TOPICS.iter().zip(hays.iter()).enumerate() {
        let mut total = 0i64;
        let mut all = true;
        for (tok, _) in &active {
            let s = score_token(hay, tok);
            if s == 0 {
                all = false;
                break;
            }
            total += s;
        }
        if !all {
            continue;
        }
        // Phrase bonus: the exact wording in a title, question or keyword wins.
        if phrase_hit(phrase, &hay.title) {
            total += 260;
        }
        if hay.questions.iter().any(|x| phrase_hit(phrase, x)) {
            total += 220;
        }
        if hay.keywords.iter().any(|x| phrase_hit(phrase, x)) {
            total += 220;
        }
        if phrase_hit(phrase, &hay.cause) {
            total += 60;
        }
        ranked.push((total, i, t));
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked.into_iter().map(|(_, _, t)| t).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn topic_ids() -> HashSet<&'static str> {
        TOPICS.iter().map(|t| t.id).collect()
    }

    #[test]
    fn every_topic_is_complete_plain_language_and_says_where_every_step_happens() {
        let mut seen = HashSet::new();
        for t in TOPICS {
            assert!(seen.insert(t.id), "duplicate topic id: {}", t.id);
            assert!(!t.title.trim().is_empty(), "{}: title", t.id);
            assert!(!t.cause.trim().is_empty(), "{}: cause", t.id);
            assert!(!t.steps.is_empty(), "{}: steps", t.id);
            assert!(!t.source.trim().is_empty(), "{}: source", t.id);
            assert!(!t.questions.is_empty(), "{}: questions", t.id);
            for s in t.steps {
                assert!(
                    PLACES.contains(&s.place),
                    "{}: step has an unlisted place: {}",
                    t.id,
                    s.place
                );
                assert!(!s.text.trim().is_empty(), "{}: empty step", t.id);
            }
            if let Some(a) = t.existing_action {
                assert!(
                    a.starts_with("On your ")
                        || a.starts_with("On the ")
                        || a.starts_with("At your "),
                    "{}: existing_action should say where it happens: {a}",
                    t.id
                );
            }
            for term in [
                "cd /opt",
                "docker compose",
                "sudo ",
                "ebp admin",
                "./scripts/",
            ] {
                let all = format!(
                    "{} {} {} {}",
                    t.title,
                    t.cause,
                    t.details,
                    t.steps.iter().map(|s| s.text).collect::<Vec<_>>().join(" ")
                );
                assert!(
                    !all.contains(term),
                    "{}: answer book must not show terminal commands ({term})",
                    t.id
                );
            }
        }
        for t in TOPICS {
            for r in t.related {
                assert!(
                    seen.contains(r),
                    "{}: related topic does not exist: {r}",
                    t.id
                );
                assert_ne!(*r, t.id, "{}: related to itself", t.id);
            }
        }
    }

    #[test]
    fn every_warning_maps_to_a_real_topic_and_existing_actions_name_where_they_are() {
        let ids = topic_ids();
        let mut seen = HashSet::new();
        for w in WARNINGS {
            assert!(
                seen.insert((w.kind, w.id)),
                "duplicate warning mapping: {} {}",
                w.kind,
                w.id
            );
            assert!(
                ids.contains(w.topic),
                "warning {} maps to missing topic {}",
                w.id,
                w.topic
            );
            let t = topic_by_id(w.topic).unwrap();
            assert!(
                !t.cause.trim().is_empty(),
                "warning {} topic {} has no cause",
                w.id,
                w.topic
            );
            if let Some(a) = w.existing_action {
                assert!(
                    a.starts_with("On your ")
                        || a.starts_with("On the ")
                        || a.starts_with("At your "),
                    "warning {}: action does not say where: {a}",
                    w.id
                );
                assert!(
                    t.existing_action.is_some(),
                    "warning {} names an existing action but topic {} does not",
                    w.id,
                    w.topic
                );
            }
            assert_eq!(topic_for_warning(w.id), Some(w.topic));
        }
        let kinds: HashSet<&str> = WARNINGS.iter().map(|w| w.kind).collect();
        assert_eq!(
            kinds,
            HashSet::from(["home_check", "phone_alert", "phone_notice"])
        );
        // A warning id shared by different kinds must point at the same topic.
        for w in WARNINGS {
            for other in WARNINGS.iter().filter(|o| o.id == w.id) {
                assert_eq!(w.topic, other.topic, "shared warning id {}", w.id);
            }
        }
    }

    #[test]
    fn every_warning_emitted_by_health_checks_alerts_rules_and_notices_has_a_topic() {
        // Scan the non-test source so adding a new emitted warning without an
        // explanation fails this test instead of shipping an orphan warning.
        let checks = include_str!("health_checks.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let mut check_ids: Vec<String> = Vec::new();
        let mut rest = checks;
        while let Some(p) = rest.find("push(") {
            rest = &rest[p + 5..];
            let after = rest.trim_start();
            if let Some(body) = after.strip_prefix('"') {
                if let Some(end) = body.find('"') {
                    check_ids.push(body[..end].to_string());
                }
            }
        }
        let mut rest = checks;
        while let Some(p) = rest.find("id: \"") {
            rest = &rest[p + 5..];
            if let Some(end) = rest.find('"') {
                check_ids.push(rest[..end].to_string());
            }
        }
        check_ids.sort();
        check_ids.dedup();
        assert!(
            check_ids.len() >= 20,
            "source scan found too few check ids: {check_ids:?}"
        );
        for id in &check_ids {
            let w = warning_for("home_check", id)
                .unwrap_or_else(|| panic!("Home check id not mapped: {id}"));
            assert_eq!(w.kind, "home_check", "{id} mapped with wrong kind");
        }

        let alerts = include_str!("alerts.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        // Alert rules have `key: "..."` before the test module.
        let mut rule_keys: Vec<String> = Vec::new();
        let mut rest = alerts;
        while let Some(p) = rest.find("key: \"") {
            rest = &rest[p + 6..];
            if let Some(end) = rest.find('"') {
                let id = &rest[..end];
                // Observation/Decision struct fields use no string literal; every
                // quoted key literal here is a rule key.
                rule_keys.push(id.to_string());
            }
        }
        rule_keys.sort();
        rule_keys.dedup();
        for id in &rule_keys {
            let w = warning_for("phone_alert", id)
                .unwrap_or_else(|| panic!("alert rule key not mapped: {id}"));
            assert_eq!(w.kind, "phone_alert", "{id} mapped with wrong kind");
        }
        // Notice names inside notice_text().
        let notice_block = alerts
            .split("pub fn notice_text")
            .nth(1)
            .and_then(|x| x.split("pub fn notice_is_good_news").next())
            .expect("notice_text block");
        let mut notice_ids: Vec<String> = Vec::new();
        let mut rest = notice_block;
        while let Some(p) = rest.find("=> Some((") {
            let before = &rest[..p];
            // Find the quoted name immediately before the arrow.
            let q = before.rfind('"').expect("quoted notice name");
            let q0 = before[..q].rfind('"').expect("opening quote");
            notice_ids.push(before[q0 + 1..q].to_string());
            rest = &rest[p + 8..];
        }
        notice_ids.sort();
        notice_ids.dedup();
        assert!(
            notice_ids.len() >= 15,
            "source scan found too few notice ids: {notice_ids:?}"
        );
        for id in &notice_ids {
            let w = warning_for("phone_notice", id)
                .unwrap_or_else(|| panic!("phone notice not mapped: {id}"));
            assert_eq!(w.kind, "phone_notice", "{id} mapped with wrong kind");
        }
    }

    #[test]
    fn a_fixed_sheet_of_real_beginner_questions_finds_the_right_answer_unaided() {
        let sheet: &[(&str, &str)] = &[
            ("How do I update my server?", "update"),
            ("The update card says the signature check failed", "update"),
            ("Is my backup current?", "backup"),
            ("How do I check that my backup opens?", "backup"),
            ("How do I restore my shop on a new server?", "restore"),
            ("I forgot my admin password", "forgot-password-lost-phone"),
            (
                "I lost my phone and my authenticator app",
                "forgot-password-lost-phone",
            ),
            ("Someone saw my 12 recovery words", "recovery-words-seen"),
            ("My domain isn't working", "own-domain"),
            ("Where do I add the A record in Cloudflare?", "own-domain"),
            (
                "The page will not open. Is it a port or firewall problem?",
                "ports",
            ),
            ("The checkout shows a red banner", "checkout-banner"),
            (
                "My address is not secure or only works on this computer",
                "https-address",
            ),
            ("Change my payout address", "payout-address"),
            (
                "A payout address change is waiting and I did not do it",
                "payout-address",
            ),
            ("How do I cancel a pending payout change?", "payout-address"),
            ("My wallet is not answering", "wallet-not-answering"),
            ("Some coins are due for renewal", "coins-renewal"),
            ("Renewing your coins is not working", "coins-renewal"),
            ("The Bitcoin price is out of date", "bitcoin-price"),
            (
                "A customer paid, but the WooCommerce order is still On hold",
                "test-order-on-hold",
            ),
            ("Shop notification failed", "shop-not-connected"),
            ("Custom notification failed", "custom-webhooks"),
            (
                "Your WooCommerce plugin is older than your payment server",
                "woocommerce-plugin",
            ),
            (
                "My emergency withdrawal is ready to claim",
                "emergency-withdrawal",
            ),
            (
                "This server is set to real money, but its wallet is play money",
                "wrong-network-mode",
            ),
            (
                "A transfer may or may not have gone out",
                "transfer-unknown",
            ),
            ("A payment could not be saved yet", "payment-not-saved"),
            (
                "Your wallet software needs an update",
                "wallet-update-needed",
            ),
            (
                "A large balance is sitting in the shop wallet",
                "large-balance",
            ),
            (
                "The last automatic withdrawal did not complete",
                "withdrawal-failed",
            ),
            ("Local-testing switch is on", "local-testing-switch"),
            ("A payment needs your attention", "payments-needing-you"),
            (
                "My API key or signing secret may have leaked",
                "api-key-leaked",
            ),
            ("My WooCommerce site was hacked", "shop-hacked"),
            ("How do I turn on phone alerts?", "phone-alerts"),
            ("How do I turn on two-step sign-in?", "two-step-sign-in"),
            (
                "I think payments are being stolen or redirected",
                "stolen-payments",
            ),
            ("How do I pause new payments?", "pause-payments"),
            (
                "Emergency fee money is below what this server keeps",
                "emergency-fee-money",
            ),
            ("How do I make an invoice?", "invoices"),
            ("How do I add a Bitcoin button to Carrd?", "website-button"),
            (
                "How do I put a Pay with Bitcoin button on my website?",
                "website-button",
            ),
            (
                "How do I embed an HTML button on Squarespace?",
                "website-button",
            ),
            ("Which wallet app should I use?", "wallet-apps"),
            ("How do I change my shop name or logo?", "shop-brand"),
            ("What does till mean?", "glossary"),
            ("What is a sweep?", "glossary"),
            (
                "How do I export my payments for QuickBooks or Xero?",
                "bookkeeping",
            ),
            (
                "A Pay Page sold more than its stock limit",
                "rich-pay-pages",
            ),
            (
                "How do I restock or add a photo to a Pay Page?",
                "rich-pay-pages",
            ),
        ];
        for (q, expected) in sheet {
            let hits = search(q);
            assert!(
                !hits.is_empty(),
                "no answer found for real beginner question: {q}"
            );
            assert_eq!(
                hits[0].id,
                *expected,
                "query {q:?} found {:?} first, expected {expected}",
                hits.iter().take(3).map(|t| t.id).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn search_returns_everything_for_an_empty_query_and_nothing_for_unknown_words() {
        assert_eq!(search("").len(), TOPICS.len());
        assert_eq!(search("   ").len(), TOPICS.len());
        assert_eq!(search("the and of").len(), TOPICS.len());
        assert!(search("zzzzqqqq nothinglikethis").is_empty());
        // One unknown extra word is ignored when the rest identifies a topic.
        let hits = search("backup qqqqunknown");
        assert_eq!(hits[0].id, "backup");
        // A word that exists only in one topic filters out unrelated topics.
        let hits = search("cloudflare");
        assert!(!hits.is_empty());
        assert_eq!(hits[0].id, "own-domain");
    }

    #[test]
    fn existing_actions_point_to_controls_that_already_exist_and_never_new_ones() {
        for w in WARNINGS {
            if let Some(a) = w.existing_action {
                for forbidden in ["webhook", "API endpoint", "POST ", "/admin/"] {
                    assert!(
                        !a.contains(forbidden),
                        "warning {} must name an existing UI control, not {forbidden}: {a}",
                        w.id
                    );
                }
                assert!(
                    !a.contains("Shop notification log"),
                    "warning {} must use current heading 'Notification log': {a}",
                    w.id
                );
            }
        }
        for t in TOPICS {
            if let Some(a) = t.existing_action {
                assert!(
                    !a.contains("Shop notification log"),
                    "topic {} existing_action must use current heading 'Notification log': {a}",
                    t.id
                );
            }
            for s in t.steps {
                assert!(
                    !s.text.contains("Shop notification log"),
                    "topic {} step must use current heading 'Notification log': {}",
                    t.id,
                    s.text
                );
            }
        }
        let payout = topic_by_id("payout-address")
            .unwrap()
            .existing_action
            .unwrap();
        assert!(payout.contains("Cancel the pending change"));
        assert!(payout.contains("Where your money goes"));
        let transfer = topic_by_id("transfer-unknown")
            .unwrap()
            .existing_action
            .unwrap();
        assert!(transfer.contains("It arrived") && transfer.contains("It did not arrive"));
        let backup = topic_by_id("backup").unwrap().existing_action.unwrap();
        assert!(backup.contains("Download encrypted backup"));
        assert!(backup.contains("Check this backup"));
    }

    #[test]
    fn index_lists_every_topic_once_for_related_answer_labels() {
        let idx = index();
        assert_eq!(idx.len(), TOPICS.len());
        let ids: HashSet<&str> = idx.iter().map(|e| e.id).collect();
        assert_eq!(ids.len(), TOPICS.len());
    }

    #[test]
    fn every_ai_prompt_maps_to_a_real_topic_and_has_no_shell_commands() {
        let ids = topic_ids();
        let mut seen = HashSet::new();
        assert!(!AI_PROMPTS.is_empty());
        for (topic_id, prompts) in AI_PROMPTS {
            assert!(
                ids.contains(topic_id),
                "AI_PROMPTS references missing topic: {topic_id}"
            );
            assert!(
                seen.insert(*topic_id),
                "duplicate AI_PROMPTS entry for topic: {topic_id}"
            );
            assert!(!prompts.is_empty(), "{topic_id} has empty AI_PROMPTS");
            assert_eq!(ai_prompts_for(topic_id).len(), prompts.len());
            for p in *prompts {
                assert!(!p.label.trim().is_empty(), "{topic_id}: empty prompt label");
                assert!(!p.prompt.trim().is_empty(), "{topic_id}: empty prompt body");
                assert!(
                    !p.prompt.contains("Shop notification log"),
                    "{topic_id}: prompt must use current heading 'Notification log'"
                );
                for forbidden in [
                    "cd /opt",
                    "docker compose",
                    "sudo ",
                    "ebp admin",
                    "./scripts/",
                ] {
                    assert!(
                        !p.prompt.contains(forbidden),
                        "{topic_id}: AI prompt must not include terminal command {forbidden}"
                    );
                }
            }
        }
        assert!(ai_prompts_for("nonexistent-topic").is_empty());
    }
}
