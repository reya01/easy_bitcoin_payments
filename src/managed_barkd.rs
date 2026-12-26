//! Optional in-process supervisor for the barkd wallet daemon
//! (`EBP_MANAGED_BARKD=true`).
//!
//! Why: with a separate barkd container a beginner must copy a token out of
//! a container, paste it into a `.env` file, restart, and run a command to
//! see the recovery words. Here EBP owns barkd as a child process in the same
//! container, so the wizard can do those steps itself:
//!
//! * start barkd on loopback only (`127.0.0.1`), never exposed;
//! * read its bearer token with `barkd secret show` (on every boot, so the
//!   token is never stored by EBP);
//! * for the one-time recovery-words ceremony, restart barkd with
//!   `--expose-mnemonic`, read the words once, and restart it WITHOUT the
//!   flag right away;
//! * restart it if it dies (never with the mnemonic flag).
//!
//! Security notes: the child gets a CLEARED environment (it must not inherit
//! `EBP_KEY_ENCRYPTION_KEY`, `EBP_SETUP_TOKEN` or any other EBP secret), its
//! output is discarded (it may print sensitive material), and the token is
//! returned to the caller only, never logged.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

static INSTANCE: OnceLock<Arc<ManagedBarkd>> = OnceLock::new();

/// The process-wide managed barkd, if managed mode is on.
pub fn get() -> Option<Arc<ManagedBarkd>> {
    INSTANCE.get().cloned()
}

/// Register the managed barkd for this process.
pub fn install(m: ManagedBarkd) -> Arc<ManagedBarkd> {
    let a = Arc::new(m);
    let _ = INSTANCE.set(Arc::clone(&a));
    a
}

const WAIT_READY_TIMEOUT: Duration = Duration::from_secs(30);
const WAIT_READY_INITIAL_POLL: Duration = Duration::from_millis(15);
const WAIT_READY_MAX_POLL: Duration = Duration::from_millis(250);

pub struct ManagedBarkd {
    bin: String,
    datadir: PathBuf,
    port: u16,
    child: Mutex<Option<Child>>,
    ceremony_lock: tokio::sync::Mutex<()>,
    mnemonic_opened_at: std::sync::atomic::AtomicI64,
    ping_client: OnceLock<reqwest::Client>,
}

impl ManagedBarkd {
    /// barkd's data lives in a `barkd` folder beside the EBP database (so one
    /// volume holds everything). The binary is `barkd` on PATH, or
    /// `EBP_BARKD_BIN`.
    pub fn new(database_path: &str) -> Self {
        let datadir = Path::new(database_path)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("barkd");
        Self {
            bin: std::env::var("EBP_BARKD_BIN").unwrap_or_else(|_| "barkd".to_string()),
            datadir,
            port: 3000,
            child: Mutex::new(None),
            ceremony_lock: tokio::sync::Mutex::new(()),
            mnemonic_opened_at: std::sync::atomic::AtomicI64::new(0),
            ping_client: OnceLock::new(),
        }
    }

    /// Serialize mnemonic-exposure ceremonies so two concurrent requests cannot
    /// interleave `restart(true)` and `restart(false)`.
    pub async fn lock_ceremony(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.ceremony_lock.lock().await
    }

    /// Where barkd keeps its wallet files (for the encrypted backup).
    pub fn datadir(&self) -> &Path {
        &self.datadir
    }

    pub fn api_url(&self) -> String {
        format!("http://127.0.0.1:{}/api/v1", self.port)
    }

    fn base_command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env(
                "HOME",
                self.datadir.parent().unwrap_or_else(|| Path::new("/")),
            )
            .stdin(Stdio::null());
        cmd
    }

    /// The barkd start command: loopback only, and with barkd's built-in
    /// wallet web page turned off (`--no-ui`, barkd 0.8.0): EBP is the only
    /// interface, and a second page that can move money has no place here.
    fn start_command(&self, expose_mnemonic: bool) -> Command {
        let mut cmd = self.base_command();
        cmd.arg("--datadir")
            .arg(&self.datadir)
            .args(["--host", "127.0.0.1", "--port"])
            .arg(self.port.to_string())
            .arg("--no-ui");
        if expose_mnemonic {
            cmd.arg("--expose-mnemonic");
        }
        cmd
    }

    fn spawn(&self, expose_mnemonic: bool) -> std::io::Result<Child> {
        std::fs::create_dir_all(&self.datadir)?;
        self.start_command(expose_mnemonic)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    }

    fn restart_blocking(&self, expose_mnemonic: bool) -> Result<(), String> {
        use std::sync::atomic::Ordering;
        let mut guard = self
            .child
            .lock()
            .map_err(|_| "barkd supervisor lock poisoned".to_string())?;
        if let Some(mut old) = guard.take() {
            let _ = old.kill();
            let _ = old.wait();
        }
        let child = self
            .spawn(expose_mnemonic)
            .map_err(|e| format!("could not start barkd: {e}"))?;
        *guard = Some(child);
        let stamp = if expose_mnemonic {
            crate::util::now_unix().max(1)
        } else {
            0
        };
        self.mnemonic_opened_at.store(stamp, Ordering::SeqCst);
        Ok(())
    }

    /// (Re)start barkd and wait until it answers. `expose_mnemonic` is for
    /// the one-time recovery-words ceremony only.
    pub async fn restart(self: &Arc<Self>, expose_mnemonic: bool) -> Result<(), String> {
        let me = Arc::clone(self);
        tokio::task::spawn_blocking(move || me.restart_blocking(expose_mnemonic))
            .await
            .map_err(|e| format!("barkd restart task failed: {e}"))??;
        self.wait_ready().await
    }

    fn ping_client(&self) -> Result<&reqwest::Client, String> {
        if let Some(client) = self.ping_client.get() {
            return Ok(client);
        }
        let built = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| e.to_string())?;
        let _ = self.ping_client.set(built);
        Ok(self.ping_client.get().expect("ping_client initialized"))
    }

    async fn wait_ready(&self) -> Result<(), String> {
        self.wait_ready_within(WAIT_READY_TIMEOUT).await
    }

    async fn wait_ready_within(&self, timeout: Duration) -> Result<(), String> {
        let client = self.ping_client()?;
        let url = format!("http://127.0.0.1:{}/ping", self.port);
        let deadline = tokio::time::Instant::now() + timeout;
        let mut delay = WAIT_READY_INITIAL_POLL;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(format!("barkd did not become ready in {timeout:?}"));
            }
            let remaining = deadline.saturating_duration_since(now);
            let probe_timeout = remaining.min(Duration::from_secs(2));
            if let Ok(Ok(r)) =
                tokio::time::timeout_at(deadline, client.get(&url).timeout(probe_timeout).send())
                    .await
            {
                if r.status().is_success() {
                    return Ok(());
                }
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(format!("barkd did not become ready in {timeout:?}"));
            }
            let remaining = deadline.saturating_duration_since(now);
            tokio::time::sleep(delay.min(remaining)).await;
            delay = delay.saturating_mul(2).min(WAIT_READY_MAX_POLL);
        }
    }

    /// barkd's bearer token (`barkd secret show`). Never logged.
    pub async fn token(self: &Arc<Self>) -> Result<String, String> {
        let me = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let out = me
                .base_command()
                .arg("--datadir")
                .arg(&me.datadir)
                .args(["secret", "show"])
                .stderr(Stdio::null())
                .output()
                .map_err(|e| format!("could not run barkd: {e}"))?;
            let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if out.status.success() && !token.is_empty() {
                Ok(token)
            } else {
                Err("barkd has no token yet".to_string())
            }
        })
        .await
        .map_err(|e| format!("barkd token task failed: {e}"))?
    }

    /// Keep barkd alive: if it exits, start it again (never with the
    /// mnemonic flag). Also auto-close any `--expose-mnemonic` window that
    /// stayed open past its deadline (defense in depth if a ceremony crashed).
    pub async fn supervise(self: Arc<Self>) {
        use std::sync::atomic::Ordering;
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let opened_at = self.mnemonic_opened_at.load(Ordering::SeqCst);
            let mnemonic_overdue =
                opened_at > 0 && crate::util::now_unix().saturating_sub(opened_at) >= 120;
            if mnemonic_overdue {
                tracing::warn!(
                    "barkd --expose-mnemonic stayed open past deadline; restarting without it"
                );
                if let Err(err) = self.restart(false).await {
                    tracing::error!(error = %err, "could not close overdue mnemonic window");
                }
                continue;
            }
            let dead = match self.child.lock() {
                Ok(mut g) => match g.as_mut() {
                    Some(c) => matches!(c.try_wait(), Ok(Some(_))),
                    None => true,
                },
                Err(_) => false,
            };
            if dead {
                tracing::warn!("barkd exited; restarting it");
                if let Err(err) = self.restart(false).await {
                    tracing::error!(error = %err, "could not restart barkd");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datadir_sits_beside_the_database() {
        assert_eq!(
            ManagedBarkd::new("/data/ebp.sqlite3").datadir,
            PathBuf::from("/data/barkd")
        );
        assert_eq!(
            ManagedBarkd::new("ebp.sqlite3").datadir,
            PathBuf::from("./barkd")
        );
    }

    #[test]
    fn barkd_starts_on_loopback_without_its_own_wallet_page() {
        let m = ManagedBarkd::new("/data/ebp.sqlite3");
        let args = |expose| -> Vec<String> {
            m.start_command(expose)
                .get_args()
                .map(|a| a.to_string_lossy().to_string())
                .collect()
        };
        let plain = args(false);
        assert!(plain.contains(&"--no-ui".to_string()), "{plain:?}");
        assert!(
            plain.windows(2).any(|w| w == ["--host", "127.0.0.1"]),
            "{plain:?}"
        );
        assert!(!plain.contains(&"--expose-mnemonic".to_string()));
        let ceremony = args(true);
        assert!(ceremony.contains(&"--no-ui".to_string()));
        assert!(ceremony.contains(&"--expose-mnemonic".to_string()));
    }

    #[test]
    fn child_environment_is_cleared() {
        let m = ManagedBarkd::new("/data/ebp.sqlite3");
        let cmd = m.base_command();
        let envs: Vec<_> = cmd
            .get_envs()
            .map(|(k, _)| k.to_string_lossy().to_string())
            .collect();
        assert!(envs.iter().all(|k| k == "PATH" || k == "HOME"), "{envs:?}");
    }

    #[tokio::test]
    async fn wait_ready_detects_fast_startup_with_exponential_backoff_and_reuses_client() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let ready_at = std::time::Instant::now() + Duration::from_millis(40);
        let srv = std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                if std::time::Instant::now() >= ready_at {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    );
                    break;
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nwait",
                );
            }
        });

        let mut m = ManagedBarkd::new("/data/ebp.sqlite3");
        m.port = addr.port();
        let started = tokio::time::Instant::now();
        m.wait_ready_within(Duration::from_secs(5)).await.unwrap();
        let elapsed = started.elapsed();
        let _ = srv.join();

        assert!(
            elapsed < Duration::from_millis(400),
            "exponential backoff should detect a 40ms startup well under the old 500ms sleep (took {elapsed:?})"
        );
        let first_client = m.ping_client.get().expect("ping_client cached") as *const _;
        let second_client = m.ping_client().unwrap() as *const _;
        assert_eq!(first_client, second_client);

        // Timeout path fails cleanly when nothing answers.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = closed.local_addr().unwrap().port();
        drop(closed);
        m.port = closed_port;
        let err = m
            .wait_ready_within(Duration::from_millis(80))
            .await
            .unwrap_err();
        assert!(err.contains("did not become ready"), "{err}");
    }
}
