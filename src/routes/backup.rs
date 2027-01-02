//! `POST /admin/backup` — download an encrypted backup (see `crate::backup`).
//!
//! Needs a signed-in session + CSRF and the admin password again. The file
//! is locked with the admin password (never stored). Rate-limited like login
//! (it checks a password), one at a time.

use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use crate::admin_auth as aa;
use crate::error::AppError;
use crate::routes::admin_session::require_session;
use crate::routes::AppState;

static IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static CHECK_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

struct Busy;
impl Drop for Busy {
    fn drop(&mut self) {
        IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

struct CheckBusy;
impl Drop for CheckBusy {
    fn drop(&mut self) {
        CHECK_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

/// Serialize `/admin/backup/check` uploads BEFORE the up-to-51 MiB body is read
/// into RAM so concurrent backup checks cannot multiply memory pressure.
pub(crate) async fn limit_check_upload(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if CHECK_IN_PROGRESS.swap(true, Ordering::SeqCst) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "5")],
            "a backup check is already running; wait a moment",
        )
            .into_response();
    }
    let _busy = CheckBusy;
    next.run(request).await
}

#[derive(Deserialize)]
pub struct BackupRequest {
    pub admin_password: String,
    /// Authenticator code, needed only when two-step sign-in is on.
    #[serde(default)]
    pub code: Option<String>,
}

/// Biggest backup file the check accepts (the same ceiling as a backup).
pub const MAX_CHECK_BYTES: usize = crate::backup::MAX_TOTAL_BYTES + 1024 * 1024;

/// RAII guard that zeroizes an owned mutable byte buffer on drop (including
/// early error returns and unwinds).
pub(crate) struct ZeroizeBufOnDrop<T: std::ops::DerefMut<Target = [u8]>>(pub(crate) T);

impl<T: std::ops::DerefMut<Target = [u8]>> Drop for ZeroizeBufOnDrop<T> {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        std::ops::DerefMut::deref_mut(&mut self.0).zeroize();
    }
}

/// `POST /admin/backup/check` — open a backup file you downloaded earlier and
/// say what is inside (file names and sizes only), without a terminal.
///
/// Body: 4 bytes (big-endian) = length of the backup password, then the
/// password (UTF-8), then the backup file. It never changes anything and
/// never returns the contents. Needs a signed-in session + CSRF; shares the
/// password brake.
pub async fn check(
    _session: crate::routes::admin_session::AdminSession,
    body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    let (pw_preview, _) = split_check_body(&body)?; // a bad upload is refused before any slow work
    let file_offset = 4 + pw_preview.len();
    let password = zeroize::Zeroizing::new(pw_preview.to_string());
    // Decrypt in place when uniquely owned (zero extra copies of the upload)
    // and only return names and sizes.
    let entries = aa::run_slow(move || match body.try_into_mut() {
        Ok(mutable) => {
            use zeroize::Zeroize;
            let mut guarded = ZeroizeBufOnDrop(mutable);
            let slice: &mut [u8] = &mut guarded.0;
            slice[..file_offset].zeroize();
            crate::backup::inspect_in_place(&mut slice[file_offset..], password.as_str())
        }
        Err(shared) => crate::backup::inspect(&shared[file_offset..], password.as_str()),
    })
    .await??;
    let files: Vec<serde_json::Value> = entries
        .iter()
        .map(|(name, bytes)| serde_json::json!({ "name": name, "bytes": bytes }))
        .collect();
    Ok(Json(serde_json::json!({
        "ok": true,
        "file_count": entries.len(),
        "has_database": entries.iter().any(|(n, _)| n == "ebp.sqlite3"),
        "has_key": entries.iter().any(|(n, _)| n == "ebp.key"),
        "wallet_included": entries.iter().any(|(n, _)| n.starts_with("barkd/")),
        "files": files,
    })))
}

/// Split the check body into (backup password, backup file).
pub(crate) fn split_check_body(body: &[u8]) -> Result<(&str, &[u8]), AppError> {
    let bad = || AppError::BadRequest("that upload was not understood; try again".into());
    if body.len() < 4 {
        return Err(bad());
    }
    let n = u32::from_be_bytes(body[..4].try_into().map_err(|_| bad())?) as usize;
    if n == 0 || n > crate::backup::MAX_PASSWORD_LEN * 4 || body.len() < 4 + n {
        return Err(bad());
    }
    let password = std::str::from_utf8(&body[4..4 + n]).map_err(|_| bad())?;
    Ok((password, &body[4 + n..]))
}

pub async fn download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<BackupRequest>,
) -> Result<Response, AppError> {
    require_session(&state, &headers).await?;
    if IN_PROGRESS.swap(true, Ordering::SeqCst) {
        return Err(AppError::Conflict(
            "a backup is already being prepared; wait a moment".into(),
        ));
    }
    let _busy = Busy;

    // Re-check the admin password (slow hash, off the database thread).
    let BackupRequest {
        admin_password,
        code,
    } = req;
    let admin_password = zeroize::Zeroizing::new(admin_password);
    let stored = state.db.call(|c| aa::stored_hash(c)).await?;
    let ok = aa::verify_login_slow(stored, admin_password.to_string()).await?;
    if !ok {
        return Err(AppError::BadRequest(
            "that admin password isn't right".into(),
        ));
    }
    crate::routes::admin_session::check_second_step(&state, &headers, code).await?;

    // Consistent database snapshot, plus the wallet folder in managed mode.
    // On file-backed WAL databases the initial VACUUM INTO runs on a separate
    // read-only connection so live checkout and watcher DB calls never stall,
    // and large snapshots stay on disk until streamed straight into the single
    // in-place AEAD output buffer (~1x peak RAM instead of ~4–5x).
    let raw_db = crate::backup::snapshot_raw_database_for_db(&state.db).await?;
    let scrubbed_db =
        tokio::task::spawn_blocking(move || crate::backup::scrub_database_snapshot_to_file(raw_db))
            .await
            .map_err(|_| AppError::Internal("backup task failed".into()))??;
    let mut items = vec![crate::backup::BackupItem::from_scrubbed_db(scrubbed_db)?];
    // Include `ebp.key` only when the server manages its own key file; when the
    // operator supplied `EBP_KEY_ENCRYPTION_KEY` via the environment, keep that
    // master key out of downloadable backup archives.
    if !state.config.key_encryption_key_configured {
        items.push(crate::backup::BackupItem::from_entry(
            crate::backup::key_entry(),
        ));
    }
    let wallet_included = match crate::managed_barkd::get() {
        Some(m) => {
            let dir = m.datadir().to_path_buf();
            let wallet = tokio::task::spawn_blocking(move || crate::backup::wallet_items(&dir))
                .await
                .map_err(|_| AppError::Internal("backup task failed".into()))??;
            items.extend(wallet);
            true
        }
        None => false,
    };
    let count = items.len();

    let pw = admin_password;
    let sealed = tokio::task::spawn_blocking(move || crate::backup::seal_items(items, &pw))
        .await
        .map_err(|_| AppError::Internal("backup task failed".into()))??;

    let size = sealed.len();
    state
        .db
        .call(move |c| {
            if let Ok(Some(store)) = crate::store::first(c) {
                let _ = crate::audit::record(
                    c,
                    &store.id,
                    "admin.backup_downloaded",
                    Some(&format!(
                        "{count} files, {size} bytes, wallet files {}",
                        if wallet_included {
                            "included"
                        } else {
                            "not included"
                        }
                    )),
                );
            }
            Ok(())
        })
        .await?;

    let name = backup_file_name(crate::util::now_unix());
    let mut resp = (StatusCode::OK, sealed).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{name}\""))
            .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        "x-ebp-wallet-included",
        HeaderValue::from_static(if wallet_included { "true" } else { "false" }),
    );
    h.insert(
        "x-ebp-key-included",
        HeaderValue::from_static(if state.config.key_encryption_key_configured {
            "false"
        } else {
            "true"
        }),
    );
    Ok(resp)
}

/// The name of the downloaded backup: the day and minute (UTC) in words a
/// person can read, not a bare number. The admin page names the saved file by
/// the computer's own clock, like the spreadsheet downloads; this name is what
/// any other client gets. Only letters, digits and dashes, so it is safe in a header.
pub(crate) fn backup_file_name(unix: i64) -> String {
    let when = chrono::DateTime::from_timestamp(unix, 0)
        .map(|d| d.format("%Y-%m-%d-%H%M-UTC").to_string())
        .unwrap_or_else(|| unix.to_string());
    format!("ebp-backup-{when}.ebpbackup")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backup_is_named_by_the_day_and_minute() {
        assert_eq!(
            backup_file_name(1_795_921_755),
            "ebp-backup-2026-11-29-0309-UTC.ebpbackup"
        );
        assert_eq!(
            backup_file_name(0),
            "ebp-backup-1970-01-01-0000-UTC.ebpbackup"
        );
    }

    fn body(pw: &str, file: &[u8]) -> Vec<u8> {
        let mut v = (pw.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(pw.as_bytes());
        v.extend_from_slice(file);
        v
    }

    #[test]
    fn check_body_splits_password_and_file() {
        let b = body("pässword with spaces", b"FILEBYTES");
        let (pw, file) = split_check_body(&b).unwrap();
        assert_eq!(pw, "pässword with spaces");
        assert_eq!(file, b"FILEBYTES");
    }

    #[test]
    fn check_body_rejects_nonsense() {
        assert!(split_check_body(&[]).is_err());
        assert!(split_check_body(&[0, 0, 0]).is_err());
        assert!(
            split_check_body(&[0, 0, 0, 0, 1]).is_err(),
            "empty password"
        );
        assert!(
            split_check_body(&[0, 0, 0, 9, 1, 2]).is_err(),
            "length beyond body"
        );
        assert!(split_check_body(&[255, 255, 255, 255, 1]).is_err());
        let mut bad_utf8 = vec![0, 0, 0, 2, 0xff, 0xfe];
        bad_utf8.extend_from_slice(b"x");
        assert!(split_check_body(&bad_utf8).is_err());

        // Exact boundary: body.len() == 4 + n (valid password with empty trailing payload).
        let exact = [0, 0, 0, 2, b'o', b'k'];
        let (pw, rest) = split_check_body(&exact).unwrap();
        assert_eq!(pw, "ok");
        assert!(rest.is_empty());
    }
}
